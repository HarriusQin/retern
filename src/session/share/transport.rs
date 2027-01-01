//! A local, same-uid control socket and a strictly separate QUIC display channel.
use super::*;
use hub::{Action, Bus, Control, Device, Request, View};
use std::os::fd::{AsRawFd, RawFd};
use tokio::sync::OwnedSemaphorePermit;

async fn disconnected(fd: RawFd) {
    loop {
        // Only reached while input dispatch is stalled. POLLHUP
        // detects a full close even with unread bytes in the socket.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut event = libc::pollfd {
            fd,
            events: 0,
            revents: 0,
        };
        // SAFETY: the caller holds both socket halves until serve
        // returns. The array contains one initialized pollfd.
        if unsafe { libc::poll(&mut event, 1, 0) } > 0
            && event.revents & (libc::POLLHUP | libc::POLLERR) != 0
        {
            return;
        }
    }
}

enum Operation {
    Admin(bool, String),
    Join(Request, Option<(Pin, Token)>, u8),
}

pub fn local(mut stream: UnixStream, bus: Bus, permit: OwnedSemaphorePermit) {
    tokio::spawn(async move {
        let _permit = permit;
        let request = timeout(HANDSHAKE, async {
            let cmd = stream.read_u8().await?;
            if cmd == b'S' {
                return Ok::<_, anyhow::Error>(Operation::Admin(true, "info".to_owned()));
            }
            if cmd == b'%' {
                let caps = stream.read_u8().await?;
                ensure!(caps & !protocol::LITERAL == 0, "unsupported capabilities");
                let mut gate = [0; 16];
                let mut pin = [0; 129];
                stream.read_exact(&mut gate).await?;
                stream.read_exact(&mut pin).await?;
                let pin = std::str::from_utf8(&pin)?.parse()?;
                let (request, _) = Request::read(&mut stream, true).await?;
                return Ok(Operation::Join(request, Some((pin, gate)), caps));
            }
            ensure!(cmd == LOCAL, "unknown local operation");
            let len = usize::from(stream.read_u16().await?);
            ensure!((1..=256).contains(&len), "command length");
            let mut bytes = vec![0; len];
            stream.read_exact(&mut bytes).await?;
            Ok(match bytes.as_slice() {
                [mode @ (b'A' | b'R' | b'T')] => Operation::Join(Request::first(*mode), None, 0),
                _ => Operation::Admin(false, String::from_utf8(bytes)?),
            })
        })
        .await;
        let Ok(Ok(operation)) = request else {
            return;
        };
        match operation {
            Operation::Join(req, remote, caps) => {
                let _ = serve(stream, req, remote, caps, bus).await;
            }
            Operation::Admin(status, msg) => {
                let (tx, rx) = oneshot::channel();
                if bus.commands.send(Control::Admin(msg, tx)).await.is_err() {
                    return;
                }
                if let Ok(reply) = rx.await {
                    let line = match reply {
                        Ok(s) if status => format!("{s}\n"),
                        Ok(s) => format!("Y{s}"),
                        Err(e) => format!("N{e:#}"),
                    };
                    let _ = stream.write_all(line.as_bytes()).await;
                }
            }
        }
    });
}

async fn serve(
    stream: UnixStream,
    request: Request,
    remote: Option<(Pin, Token)>,
    caps: u8,
    bus: Bus,
) -> Result<()> {
    let fd = stream.as_raw_fd();
    let (mut rd, mut wr) = stream.into_split();
    let (cancel, revoked) = oneshot::channel();
    let device = remote.map(|(pin, gate)| Device { pin, gate, cancel });
    let (send, ready) = oneshot::channel();
    bus.commands
        .send(Control::Join(request, device, send))
        .await
        .map_err(|_| anyhow::anyhow!("workspace closed"))?;
    let Some(mut view) = ready.await? else {
        wr.write_u8(b'N').await?;
        return Ok(());
    };
    let id = view.id;
    let role = view.role.clone();
    let result = tokio::select! {
        r=output(&mut wr,&mut view)=>r,
        r=input(&mut rd,id,role,&bus,fd,caps)=>r,
        _=revoked,if remote.is_some()=>Ok(()),
    };
    let _ = bus.commands.send(Control::Left(id)).await;
    result
}
async fn input<R: AsyncRead + Unpin>(
    rd: &mut R,
    id: u64,
    role: watch::Receiver<bool>,
    bus: &Bus,
    fd: RawFd,
    caps: u8,
) -> Result<()> {
    loop {
        let action = match rd.read_u8().await? {
            literal @ 0xa0..=0xfe if caps & protocol::LITERAL != 0 => {
                Action::Key(Zeroizing::new(vec![literal & 0x7f]))
            }
            2 => {
                let n = rd.read_u16().await? as usize;
                ensure!((1..=4096).contains(&n), "invalid key length");
                let mut data = Zeroizing::new(vec![0; n]);
                rd.read_exact(&mut data).await?;
                Action::Key(data)
            }
            3 => {
                let w = rd.read_u16().await?;
                let h = rd.read_u16().await?;
                ensure!(
                    (1..=512).contains(&w) && (1..=256).contains(&h),
                    "invalid dimensions"
                );
                Action::Size(w, h)
            }
            b'D' => return Ok(()),
            _ => bail!("invalid input record"),
        };
        if *role.borrow() {
            // Drain inputs in order, including a key immediately before detach.
            let (sent, done) = oneshot::channel();
            let dispatch = async {
                if bus.keys.send((id, action, sent)).await.is_ok() {
                    let _ = done.await;
                }
            };
            tokio::select! {
                biased;
                _=dispatch=>(),
                _=disconnected(fd)=>return Ok(()),
            }
        }
    }
}
async fn output<W: AsyncWrite + Unpin>(wr: &mut W, v: &mut View) -> Result<()> {
    let mut welcome = vec![if *v.role.borrow_and_update() {
        b'W'
    } else {
        b'R'
    }];
    welcome.extend(v.session);
    welcome.extend(v.lease);
    let mut ack = *v.written.borrow_and_update();
    welcome.extend(ack.to_be_bytes());
    wr.write_all(&welcome).await?;
    let mut n = 0;
    loop {
        let latest = v.frames.borrow_and_update().clone();
        if let Some(f) = latest
            && f.screen.n > n
        {
            let packet = if n != 0 && n + 1 == f.screen.n && !f.delta.is_empty() {
                &f.delta
            } else {
                f.snapshot
                    .get_or_try_init(|| async {
                        let grid = f.screen.clone();
                        tokio::task::spawn_blocking(move || {
                            let snapshot = grid.snapshot()?;
                            if snapshot.len() <= retern::LIMIT {
                                retern::pack(&snapshot)
                            } else {
                                Ok(snapshot)
                            }
                        })
                        .await?
                    })
                    .await?
            };
            let mut header = vec![b'F'];
            header.extend((packet.len() as u32).to_be_bytes());
            wr.write_all(&header).await?;
            wr.write_all(packet).await?;
            n = f.screen.n;
        }
        tokio::select! {
            sent=v.written.changed()=>{
                sent.context("workspace closed")?;
                let n=*v.written.borrow_and_update();
                while ack<n {
                    let count=(n-ack).min(127) as u8;
                    wr.write_u8(0x80|count).await?;
                    ack+=u64::from(count);
                }
            }
            role=v.role.changed()=>{
                role.context("workspace access revoked")?;
                let write=*v.role.borrow_and_update();
                wr.write_u8(if write{b'W'}else{b'R'}).await?;
            }
            change=v.frames.changed()=>if change.is_err(){
                wr.write_u8(b'E').await?;
                return Ok(());
            }
        }
    }
}
