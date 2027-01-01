use super::*;
use frontend::Pending;
use hub::Request;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use broker::Remote;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
struct Reader {
    socket: OwnedReadHalf,
    remote: bool,
    remaining: usize,
}
impl Reader {
    async fn bytes(&mut self, mut buf: &mut [u8]) -> Result<()> {
        if !self.remote {
            self.socket.read_exact(buf).await?;
            return Ok(());
        }
        while !buf.is_empty() {
            if self.remaining == 0 {
                self.remaining = self.socket.read_u16().await? as usize;
                ensure!(
                    self.remaining != u16::MAX as usize,
                    "attachment closed by host"
                );
                if self.remaining == 0 {
                    return Err(std::io::Error::from(std::io::ErrorKind::NetworkUnreachable).into());
                }
            }
            let count = buf.len().min(self.remaining);
            self.socket.read_exact(&mut buf[..count]).await?;
            self.remaining -= count;
            buf = &mut buf[count..];
        }
        Ok(())
    }
    async fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut buf = [0; N];
        self.bytes(&mut buf).await?;
        Ok(buf)
    }
}
struct Wire {
    rd: Reader,
    wr: OwnedWriteHalf,
    caps: u8,
}
async fn send_key(wr: &mut OwnedWriteHalf, caps: u8, record: &[u8]) -> Result<()> {
    if caps & protocol::LITERAL != 0
        && let [2, 0, 1, key @ 32..=126] = record
    {
        wr.write_u8(key | 0x80).await?;
    } else {
        wr.write_all(record).await?;
    }
    Ok(())
}
async fn open(remote: Option<&Remote>, name: &str, req: &mut Request) -> Result<(Wire, bool, u64)> {
    let (sock, caps) = match remote {
        Some(r) => r.connect(name, req).await?,
        None => (
            local_request(name, std::str::from_utf8(&[req.mode])?).await?,
            0,
        ),
    };
    let (socket, wr) = sock.into_split();
    let mut wire = Wire {
        rd: Reader {
            socket,
            remote: remote.is_some(),
            remaining: 0,
        },
        wr,
        caps,
    };
    let [role] = wire.rd.take().await?;
    ensure!(
        matches!(role, b'R' | b'W'),
        "workspace access denied or session changed"
    );
    let session = wire.rd.take().await?;
    let lease = wire.rd.take().await?;
    let committed = u64::from_be_bytes(wire.rd.take().await?);
    ensure!(
        req.mode != b'C' || session == req.session,
        "workspace replaced"
    );
    *req = Request {
        mode: b'C',
        session,
        lease,
    };
    Ok((wire, role == b'W', committed))
}

enum Record {
    Frame(Vec<u8>),
    Ack(u8),
    Role(bool),
    End,
}
async fn read(rd: &mut Reader) -> Result<Record> {
    let [tag] = rd.take().await?;
    Ok(match tag {
        b'E' => Record::End,
        k @ 0x81..=0xff => Record::Ack(k & 0x7f),
        b'R' => Record::Role(false),
        b'W' => Record::Role(true),
        b'F' => {
            let n = u32::from_be_bytes(rd.take().await?) as usize;
            ensure!(
                (1..=retern::LOCAL_LIMIT).contains(&n),
                "invalid frame length"
            );
            let mut data = vec![0; n];
            rd.bytes(&mut data).await?;
            Record::Frame(data)
        }
        _ => bail!("invalid workspace record"),
    })
}
fn role(writer: bool, tty: &mut Option<tty::Display>) -> Result<()> {
    if let Some(t) = tty {
        t.workspace_role(writer)?;
    } else {
        eprintln!("ROLE {}", if writer { "writer" } else { "readonly" });
    }
    Ok(())
}

// The canonical grid remains intact for decoding the next delta. Only the
// renderer sees a cursor-following crop, padded to erase obsolete content.
#[derive(Default)]
struct Viewport {
    crop: (u16, u16),
    cache: Vec<CroppedRow>,
    blank: Option<Arc<[retern::Cell]>>,
}
struct CroppedRow {
    original: Arc<[retern::Cell]>,
    visible: Arc<[retern::Cell]>,
}
impl Viewport {
    fn fit<'a>(&mut self, screen: &'a Screen, (w, h): (u16, u16)) -> std::borrow::Cow<'a, Screen> {
        use retern::{Cell, Row};
        use std::borrow::Cow;
        let width = usize::from(w);
        let height = usize::from(h);
        let cols = screen.rows[0].cells.len();
        if cols == width && screen.rows.len() == height {
            self.cache.clear();
            self.blank = None;
            return Cow::Borrowed(screen);
        }
        let (x, y, visible) = screen.cursor;
        let left = (x + 1).saturating_sub(w);
        let top = (y + 1).saturating_sub(h);
        if self.crop != (left, w) || cols == width {
            self.cache.clear();
            self.blank = None;
            self.crop = (left, w);
        }
        let mut rows = Vec::with_capacity(height);
        for (i, row) in screen
            .rows
            .iter()
            .skip(usize::from(top))
            .take(height)
            .enumerate()
        {
            if cols == width {
                rows.push(row.clone());
                continue;
            }
            // A cursor-only update must not copy the entire visible grid.
            let cells = if let Some(previous) = self.cache.get(i)
                && Arc::ptr_eq(&previous.original, &row.cells)
            {
                previous.visible.clone()
            } else {
                let mut cells = row.cells[usize::from(left)..][..width.min(cols)].to_vec();
                if cells[0].width == 0 {
                    cells[0] = Cell::default();
                }
                if cells.last().unwrap().width == 2 {
                    *cells.last_mut().unwrap() = Cell::default();
                }
                cells.resize_with(width, Cell::default);
                let next = CroppedRow {
                    original: row.cells.clone(),
                    visible: cells.into(),
                };
                let visible = next.visible.clone();
                if i == self.cache.len() {
                    self.cache.push(next);
                } else {
                    self.cache[i] = next;
                }
                visible
            };
            rows.push(Row { id: row.id, cells });
        }
        self.cache.truncate(rows.len());
        if rows.len() < height {
            let blank = self
                .blank
                .get_or_insert_with(|| vec![Cell::default(); width].into());
            rows.resize(
                height,
                Row {
                    id: 0,
                    cells: blank.clone(),
                },
            );
            // Padded rows have no source ID. Keep the projected IDs unique.
            for (i, row) in rows.iter_mut().enumerate() {
                row.id = i as u64 + 1;
            }
        }
        Cow::Owned(Screen {
            n: screen.n,
            alt: screen.alt,
            cursor: (x - left, y - top, visible),
            rows,
        })
    }
    fn draw(&mut self, t: &mut tty::Display, screen: &Screen, full: bool) -> Result<()> {
        t.draw(&self.fit(screen, t.dimensions()), full)
    }
}

async fn show(
    wire: &mut Wire,
    mut writer: bool,
    pending: &mut Pending,
    keys: &mut mpsc::Receiver<Vec<u8>>,
    tty: &mut Option<tty::Display>,
) -> Result<()> {
    role(writer, tty)?;
    let mut screen = Screen::default();
    let mut viewport = Viewport::default();
    if writer && let Some(t) = tty {
        wire.wr.write_all(&t.resize()).await?;
    }
    for bytes in &pending.queue {
        send_key(&mut wire.wr, wire.caps, bytes).await?;
    }
    let remote = wire.rd.remote;
    let mut tick = interval(Duration::from_millis(200));
    loop {
        // Keep a partially read frame alive across keyboard and resize events.
        let record = read(&mut wire.rd);
        tokio::pin!(record);
        loop {
            tokio::select! {
                incoming=&mut record=>{
                    match incoming? {
                        Record::End=>return Ok(()),
                        Record::Ack(count)=>if writer {
                            for _ in 0..count{pending.ack()?;}
                        },
                        Record::Role(write)=>{
                            writer=write;
                            if !writer{*pending=Pending::default();}
                            role(writer,tty)?;
                            if writer && let Some(t)=tty {wire.wr.write_all(&t.resize()).await?;}
                        }
                        Record::Frame(packet)=>{
                            ensure!(screen.apply_local(&packet)?,"stale workspace frame");
                            if let Some(t)=tty {viewport.draw(t,&screen,packet[0]==0x31)?;}else{client::report(&screen);}
                        }
                    }
                    break;
                }
                _=tick.tick(),if tty.is_some()=>{
                    if let Some(t)=tty && t.changed()?{
                        if writer{wire.wr.write_all(&t.resize()).await?;}
                        if screen.n>0{viewport.draw(t,&screen,true)?;}
                    }
                }
                key=keys.recv(),if pending.queue.len()<64=>{
                    let key=Zeroizing::new(key.unwrap_or_default());
                    let end=tty.is_some().then(||key.iter().position(|&b|b==0x1d)).flatten();
                    let bytes=&key[..end.unwrap_or(key.len())];
                    if writer && !bytes.is_empty(){
                        let mut buf=Vec::with_capacity(3+bytes.len());
                        buf.push(2);
                        buf.extend((bytes.len() as u16).to_be_bytes());
                        buf.extend(bytes);
                        if remote{
                            pending.add(buf);
                            send_key(&mut wire.wr,wire.caps,pending.queue.back().unwrap()).await?;
                        }else{
                            wire.wr.write_all(&Zeroizing::new(buf)).await?;
                        }
                    }
                    if key.is_empty() || end.is_some(){
                        wire.wr.write_u8(b'D').await?;
                        wire.wr.shutdown().await?;
                        if remote{let _=timeout(Duration::from_secs(1),&mut record).await;}
                        return Ok(());
                    }
                }
            }
        }
    }
}

fn disconnected(error: &anyhow::Error) -> bool {
    frontend::interrupted(error)
        || error.downcast_ref::<std::io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::UnexpectedEof
            )
        })
}

pub(super) async fn attach(target: &str, mode: u8, watch: bool) -> Result<()> {
    let (remote, name) = if let Some((alias, name)) = target.split_once(':') {
        (Some(Remote::load(alias)?), name)
    } else {
        (None, target)
    };
    valid_name(name)?;
    // A failed interactive takeover must not evict the working client.
    ensure!(
        watch
            || (std::io::stdin().is_terminal()
                && std::fs::File::options()
                    .read(true)
                    .write(true)
                    .open("/dev/tty")
                    .is_ok()),
        "interactive terminal required (or --watch)"
    );
    let mut request = Request::first(mode);
    let mut opened = timeout(HANDSHAKE, open(remote.as_ref(), name, &mut request)).await??;
    let mut tty = if watch {
        None
    } else {
        Some(tty::Display::new(None)?)
    };
    let mut keys = client::stdin_events(!watch);
    let mut pending = Pending::default();
    loop {
        let (mut wire, writer, committed) = opened;
        // A takeover fences every old pending key, even if the previous
        // controller missed the demotion while it was disconnected.
        if writer {
            pending.reconcile(committed)?;
        } else {
            pending = Pending::default();
        }
        let result = show(&mut wire, writer, &mut pending, &mut keys, &mut tty).await;
        let Some(host) = remote.as_ref() else {
            return result;
        };
        if !result.as_ref().is_err_and(disconnected) {
            return result;
        }
        drop(wire);
        eprintln!("ReTern: reconnecting, input paused (Ctrl+] to detach)");
        let mut retry = recovery::Recovery::new(None, Default::default());
        let reconnect = async {
            loop {
                match timeout(HANDSHAKE, open(Some(host), name, &mut request)).await {
                    Ok(Ok(pair)) => return Ok::<_, anyhow::Error>(pair),
                    Ok(Err(e)) if !disconnected(&e) => return Err(e),
                    _ => retry.wait().await?,
                }
            }
        };
        tokio::pin!(reconnect);
        opened = loop {
            tokio::select! {
                result=&mut reconnect=>break result?,
                key=keys.recv()=>if key.is_none_or(|k|!watch && k.contains(&0x1d)){return Ok(());}
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crop_clears_both_wide_character_edges_and_pads_after_resize() {
        let mut vt = retern::Vt::new(10, 3).unwrap();
        let mut screen = vt.feed(1, "甲ABC乙".as_bytes()).unwrap();
        screen.cursor = (5, 0, true);
        let mut viewport = Viewport::default();
        let clipped = viewport.fit(&screen, (5, 1));
        assert_eq!(clipped.cursor, (4, 0, true));
        assert_eq!(
            clipped.rows[0]
                .cells
                .iter()
                .map(|c| c.text.as_str())
                .collect::<String>(),
            " ABC "
        );
        let large = viewport.fit(&screen, (12, 4));
        assert!(large.rows.iter().all(|r| r.cells.len() == 12));
        assert!(
            large.rows[3]
                .cells
                .iter()
                .all(retern::Cell::is_default_blank)
        );
        let again = viewport.fit(&screen, (12, 4));
        assert!(
            large
                .rows
                .iter()
                .zip(&again.rows)
                .all(|(a, b)| Arc::ptr_eq(&a.cells, &b.cells))
        );
        large.snapshot().unwrap();
        screen.cursor.0 = 8;
        let shifted = viewport.fit(&screen, (5, 1));
        assert_eq!(shifted.rows[0].cells[0].text, "C");
        assert!(matches!(
            viewport.fit(&screen, (10, 3)),
            std::borrow::Cow::Borrowed(_)
        ));
    }
}
