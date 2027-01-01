//! Local, single-writer front end. No credentials, input history or screen files.
use super::*;
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{Semaphore, watch},
    time::timeout,
};

const IDLE: Duration = Duration::from_secs(300);
mod idle;
fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}
pub(crate) fn path(name: &str) -> Result<PathBuf> {
    ensure!(
        (1..=40).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
        "invalid session name"
    );
    // One lock namespace prevents duplicate writers across the rename.
    let root = PathBuf::from(format!("/tmp/tern-{}", uid()));
    match fs::DirBuilder::new().mode(0o700).create(&root) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {}
    }
    let m = fs::symlink_metadata(&root)?;
    ensure!(
        m.is_dir() && m.uid() == uid() && m.mode() & 0o077 == 0,
        "unsafe relay directory"
    );
    Ok(root.join(format!("{name}.sock")))
}
pub struct Bound {
    path: PathBuf,
    _lock: File,
}
impl Drop for Bound {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(self.path.with_extension("lock"));
    }
}
pub fn bind(name: &str) -> Result<(Bound, UnixListener)> {
    let path = path(name)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("lock"))?;
    lock.try_lock().context("session already running")?;
    // A rival might have opened an old lock inode just before cleanup.
    ensure!(
        lock.metadata()?.ino() == fs::symlink_metadata(path.with_extension("lock"))?.ino(),
        "stale lock"
    );
    if let Ok(m) = fs::symlink_metadata(&path) {
        ensure!(
            m.file_type().is_socket() && m.uid() == uid(),
            "unsafe socket"
        );
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    let bound = Bound { path, _lock: lock };
    fs::set_permissions(&bound.path, fs::Permissions::from_mode(0o600))?;
    Ok((bound, listener))
}
pub enum Event {
    Input(Vec<u8>),
    Resize([u8; 5]),
    Expired,
}
struct Frame {
    screen: Screen,
    base: u64,
    data: Vec<u8>,
}
type Cache = watch::Receiver<Option<Arc<Frame>>>;
pub struct Relay {
    _bound: Bound,
    connection: watch::Sender<quinn::Connection>,
    updates: watch::Sender<Option<Arc<Frame>>>,
    pub events: mpsc::Receiver<Event>,
    listener: tokio::task::JoinHandle<()>,
    writer: Arc<Semaphore>,
    pending: Option<Arc<std::sync::atomic::AtomicBool>>,
}
impl Relay {
    pub fn start(
        (bound, socket): (Bound, UnixListener),
        ep: quinn::Endpoint,
        c: quinn::Connection,
    ) -> Result<Self> {
        Self::with_idle(
            (bound, socket),
            ep,
            c,
            false,
            Arc::new(tokio::sync::Notify::new()),
        )
    }
    pub fn with_idle(
        (bound, socket): (Bound, UnixListener),
        ep: quinn::Endpoint,
        c: quinn::Connection,
        adapt: bool,
        wake: Arc<tokio::sync::Notify>,
    ) -> Result<Self> {
        let pending = adapt.then(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let unacked = pending.clone();
        let (tx, events) = mpsc::channel(16);
        let (updates, cache) = watch::channel(None);
        let (connection, current) = watch::channel(c);
        let writer = Arc::new(Semaphore::new(1));
        let active = writer.clone();
        let listener = tokio::spawn(async move {
            let slots = Arc::new(Semaphore::new(8));
            let (activity, mut changes) = watch::channel((false, Instant::now()));
            let mut returns = idle::Returns::default();
            let mut deadline = Instant::now() + IDLE;
            loop {
                tokio::select! {
                    _=changes.changed()=>{
                        let (attached, now) = *changes.borrow_and_update();
                        if adapt { returns.transition(attached, now); }
                        deadline = now + returns.limit();
                    }
                    _=tokio::time::sleep_until(deadline), if !changes.borrow().0=>{
                        // Do not race a writer acquiring the one local slot.
                        let Ok(permit) = active.clone().try_acquire_owned() else { continue };
                        if changes.has_changed().unwrap_or(true) || changes.borrow().0 {continue;}
                        let cap = changes.borrow().1 + IDLE;
                        if deadline < cap && (tx.capacity() < tx.max_capacity()
                            || unacked.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))) {
                            deadline = cap;
                            continue;
                        }
                        active.close();
                        drop(permit);
                        break;
                    }
                    incoming=socket.accept()=>{
                        let Ok((mut sock,_))=incoming else {break};
                        if !sock.peer_cred().is_ok_and(|cred|cred.uid()==uid()) {continue}
                        let Ok(slot)=slots.clone().try_acquire_owned() else {continue};
                        let wake=wake.clone();
                        let (ep,c,cache,tx,active,activity)=(ep.clone(),current.borrow().clone(),cache.clone(),tx.clone(),active.clone(),activity.clone());
                        tokio::spawn(async move {
                            let _slot=slot;
                            let Ok(Ok(op))=timeout(Duration::from_secs(2),sock.read_u8()).await else {return};
                            match op {
                                b'J'=> {
                                    let Ok(permit)=active.try_acquire_owned() else {
                                        let _=sock.write_u8(b'B').await;
                                        return
                                    };
                                    activity.send_replace((true,Instant::now()));
                                    let permit=Arc::new(permit);
                                    let _=session(&mut sock,cache,tx,&permit).await;
                                    activity.send_replace((false,Instant::now()));
                                    drop(permit);
                                }
                                b'S'|b'M'=> {
                                  let offline=c.close_reason().is_some();
                                  if status(&mut sock,op,&ep,&c,cache).await.is_ok() && op==b'M' && offline {wake.notify_one();}
                                }
                                _=>{}
                            }
                        });
                    }
                }
            }
            wake.notify_one();
            let _ = tx.send(Event::Expired).await;
        });
        println!("LISTENING");
        std::io::stdout().flush()?;
        Ok(Self {
            _bound: bound,
            connection,
            updates,
            events,
            listener,
            writer,
            pending,
        })
    }
    pub fn expired(&self) -> bool {
        self.writer.is_closed() || self.listener.is_finished()
    }
    pub fn input_pending(&self, waiting: bool) {
        if let Some(flag) = &self.pending {
            flag.store(waiting, std::sync::atomic::Ordering::Release);
        }
    }
    pub fn reconnected(&self, c: quinn::Connection) {
        self.connection.send_replace(c);
    }
    pub fn publish(&self, screen: &Screen, base: u64, data: Vec<u8>) {
        self.updates.send_replace(Some(Arc::new(Frame {
            screen: screen.clone(),
            base,
            data,
        })));
    }
    pub async fn finish(self) {
        self.listener.abort();
        drop(self.updates);
        let _ = timeout(Duration::from_secs(2), self.writer.acquire()).await;
    }
}
async fn status(
    sock: &mut UnixStream,
    op: u8,
    ep: &quinn::Endpoint,
    c: &quinn::Connection,
    cache: Cache,
) -> Result<()> {
    if op == b'M' {
        let mut addr = ep.local_addr()?;
        addr.set_port(0);
        ep.rebind(std::net::UdpSocket::bind(addr)?)?;
    }
    let q = c.stats();
    let n = cache.borrow().as_ref().map_or(0, |s| s.screen.n);
    let line = format!(
        "state={n} port={} tx={} rx={} sent={} received={} rtt_us={} retrying={}\n",
        ep.local_addr()?.port(),
        q.udp_tx.bytes,
        q.udp_rx.bytes,
        q.udp_tx.datagrams,
        q.udp_rx.datagrams,
        c.rtt().as_micros(),
        u8::from(c.close_reason().is_some())
    );
    sock.write_all(line.as_bytes()).await?;
    Ok(())
}
async fn session(
    sock: &mut UnixStream,
    mut cache: Cache,
    tx: mpsc::Sender<Event>,
    permit: &Arc<tokio::sync::OwnedSemaphorePermit>,
) -> Result<()> {
    sock.write_u8(b'Y').await?;
    let (mut rd, mut wr) = sock.split();
    // Only cancel entire directions. Cancelling one partial read would lose framing.
    let input = async {
        loop {
            let event = match rd.read_u8().await? {
                2 => {
                    let len = rd.read_u16().await? as usize;
                    ensure!((1..=4096).contains(&len), "input length");
                    let mut buf = vec![0; len];
                    rd.read_exact(&mut buf).await?;
                    Event::Input(buf)
                }
                3 => {
                    let mut b = [3; 5];
                    rd.read_exact(&mut b[1..]).await?;
                    let w = u16::from_be_bytes([b[1], b[2]]);
                    let h = u16::from_be_bytes([b[3], b[4]]);
                    ensure!((1..=512).contains(&w) && (1..=256).contains(&h), "size");
                    Event::Resize(b)
                }
                _ => return Err(anyhow::anyhow!("local control")),
            };
            tx.send(event)
                .await
                .map_err(|_| anyhow::anyhow!("relay closed"))?;
        }
    };
    let output = async {
        let mut n = 0;
        loop {
            let frame = cache.borrow_and_update().clone();
            if let Some(f) = frame {
                // A slow viewer may skip arbitrarily many states. Never queue a history.
                let snapshot;
                let packet = if f.base <= n {
                    &f.data
                } else {
                    snapshot = if f.screen.rows.len() * f.screen.rows[0].cells.len() > 8192 {
                        let f = f.clone();
                        // A cancelled writer must not leave an unbounded queue of large snapshots.
                        let worker = permit.clone();
                        tokio::task::spawn_blocking(move || {
                            let _permit = worker;
                            f.screen.snapshot()
                        })
                        .await??
                    } else {
                        f.screen.snapshot()?
                    };
                    &snapshot
                };
                wr.write_u32(packet.len() as u32).await?;
                wr.write_all(packet).await?;
                n = f.screen.n;
            }
            if cache.changed().await.is_err() {
                wr.write_u32(0).await?;
                return Ok(());
            }
        }
    };
    tokio::select! {r=input=>r,r=output=>r}
}
// A final keystroke or resize can race the relay's zero-length End.
// Stop writing on EPIPE, but still require a complete, orderly read side.
fn drain_deadline(error: anyhow::Error) -> Result<Instant> {
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe)
    {
        Ok(Instant::now() + Duration::from_secs(1))
    } else {
        Err(error)
    }
}
async fn local_socket(name: &str) -> Result<UnixStream> {
    let sock = UnixStream::connect(path(name)?)
        .await
        .context("no local session")?;
    ensure!(sock.peer_cred()?.uid() == uid(), "relay owner");
    Ok(sock)
}
pub(crate) async fn inspect(name: &str, migrate: bool) -> Result<String> {
    let mut sock = local_socket(name).await?;
    sock.write_u8(if migrate { b'M' } else { b'S' }).await?;
    let mut s = String::new();
    sock.take(512).read_to_string(&mut s).await?;
    ensure!(s.starts_with("state="), "relay unavailable");
    Ok(s)
}
pub async fn frontend(mode: &str, name: &str, predict: Option<crate::predict::Mode>) -> Result<()> {
    if matches!(mode, "status" | "migrate") {
        print!("{}", inspect(name, mode == "migrate").await?);
        return Ok(());
    }
    let mut sock = local_socket(name).await?;
    sock.write_u8(b'J').await?;
    ensure!(sock.read_u8().await? == b'Y', "session already attached");
    let live = mode == "join";
    let mut tty = if live {
        Some(tty::Display::new(predict)?)
    } else {
        None
    };
    let mut keys = client::stdin_events(live);
    if let Some(d) = &tty {
        sock.write_all(&d.resize()).await?;
    }
    let (mut rd, mut wr) = sock.into_split();
    let (tx, mut frames) = mpsc::channel(2);
    let mut reader = tokio::spawn(async move {
        loop {
            let len = rd.read_u32().await? as usize;
            ensure!(len <= retern::LOCAL_LIMIT, "local frame size");
            if len == 0 {
                return Ok::<_, anyhow::Error>(());
            }
            let mut buf = vec![0; len];
            rd.read_exact(&mut buf).await?;
            if tx.send(buf).await.is_err() {
                return Ok(());
            }
        }
    });
    let mut view = Screen::default();
    let mut clock = interval(Duration::from_millis(200));
    let mut draining = None;
    loop {
        let expiry = tty.as_ref().and_then(|d| d.deadline());
        tokio::select! {
            _=async {tokio::time::sleep_until(draining.unwrap()).await}, if draining.is_some()=>{
                reader.abort();
                bail!("missing relay end after broken pipe");
            }
            _=async {tokio::time::sleep_until(expiry.unwrap()).await}, if expiry.is_some()=>{
                tty.as_mut().unwrap().expire()?;
            }
            packet=frames.recv()=> {
                let Some(packet)=packet else {return reader.await?};
                if view.apply_local(&packet)? {
                    if let Some(d)=&mut tty {d.draw(&view,packet[0]==0x31)?;} else {client::report(&view);}
                }
            }
            _=clock.tick(), if live && draining.is_none()=> {
                if let Some(d)=&mut tty && d.changed()? {
                    if view.n>0 {d.draw(&view,true)?;}
                    if let Err(e) = wr.write_all(&d.resize()).await {
                        draining = Some(drain_deadline(e.into())?);
                    }
                }
            }
            key=keys.recv(), if draining.is_none()=> {
                let key=key.unwrap_or_default();
                let detach=live.then(||key.iter().position(|&b|b==0x1d)).flatten();
                let prefix=&key[..detach.unwrap_or(key.len())];
                if !prefix.is_empty(){
                    if let Some(d)=&mut tty {d.input(prefix)?;}
                    let mut data=vec![2];
                    data.extend_from_slice(&(prefix.len() as u16).to_be_bytes());
                    data.extend_from_slice(prefix);
                    if let Err(e) = tty::send(&mut tty,wr.write_all(&data)).await {
                        draining = Some(drain_deadline(e)?);
                        continue;
                    }
                }
                if key.is_empty() || detach.is_some() {
                    if let Some(d)=&mut tty {d.cancel()?;}
                    wr.shutdown().await?;
                    drop(frames);
                    let _=timeout(Duration::from_secs(1),&mut reader).await;
                    return Ok(())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn exclusive_and_private() {
        assert!(path("../bad").is_err());
        let name = format!("test-{}", std::process::id());
        let (guard, _socket) = bind(&name).unwrap();
        assert_eq!(
            fs::metadata(&guard.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(bind(&name).is_err());
        drop(guard);
        assert!(!path(&name).unwrap().exists());
    }
}
