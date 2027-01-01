//! Same-user, on-demand network service. PTY owners never move into this
//! process. Local displays bypass it, including on machines without keys.
use super::*;
use hub::Request;
use protocol::{Peer, Stream};
use std::sync::{Mutex, Weak};
use tokio::sync::Mutex as AsyncMutex;

type Routes = Arc<Mutex<BTreeMap<String, Token>>>;
#[derive(Default)]
struct Dial {
    current: AsyncMutex<Option<Arc<Connection>>>,
    windows: Mutex<BTreeMap<String, usize>>,
}
impl Dial {
    async fn status(&self, name: &str) -> String {
        let current = self.current.lock().await;
        let windows = self.windows.lock().unwrap();
        let Some(count) = windows.get(name) else {
            return String::new();
        };
        let total: usize = windows.values().sum();
        match current.as_ref() {
            Some(c) => format!(
                "protocol=retern/2 connections=1 attachments={total} session={name} windows={count} rtt_us={}",
                c.link.rtt().as_micros()
            ),
            None => format!(
                "protocol=retern-share/1 connections={total} attachments={total} session={name} windows={count}"
            ),
        }
    }
}
struct Port {
    routes: Routes,
    ep: quinn::Endpoint,
    _stop: oneshot::Sender<()>,
}
struct Connection {
    _endpoint: quinn::Endpoint,
    link: quinn::Connection,
    peer: Peer,
}
struct Agent {
    identity: Identity,
    ports: Mutex<BTreeMap<SocketAddr, Port>>,
    clients: Mutex<BTreeMap<String, Weak<Dial>>>,
    handshakes: Arc<Semaphore>,
    streams: Arc<Semaphore>,
}
pub(super) struct Registration {
    pub addr: SocketAddr,
    pub gate: Token,
    pub socket: UnixStream,
}

fn key(pin: Pin) -> String {
    format!("-rt2-{}", link::hex(&Sha256::digest(pin.to_string())[..16]))
}
async fn agent(start: bool) -> Result<(UnixStream, Pin)> {
    let pin = Store::load()?.identity()?.pin();
    let name = key(pin);
    if let Ok(sock) = socket(&name).await {
        return Ok((sock, pin));
    }
    ensure!(start, "no active connections");
    // Simultaneous starters race for a same-UID socket lock. A loser can
    // safely use the winning process only under the exact same identity.
    let started = launch("__broker", &[]).await;
    let sock = match socket(&name).await {
        Ok(s) => s,
        Err(e) => {
            started?;
            return Err(e);
        }
    };
    Ok((sock, pin))
}
async fn send(sock: &mut UnixStream, line: &str) -> Result<()> {
    ensure!(line.len() <= 256, "oversized agent request");
    let mut bytes = (line.len() as u16).to_be_bytes().to_vec();
    bytes.extend(line.as_bytes());
    sock.write_all(&bytes).await?;
    Ok(())
}
async fn receive(sock: &mut UnixStream) -> Result<String> {
    let len = sock.read_u16().await? as usize;
    ensure!(len <= 512, "oversized agent message");
    let mut bytes = vec![0; len];
    sock.read_exact(&mut bytes).await?;
    Ok(String::from_utf8(bytes)?)
}
pub(super) async fn register(name: &str, addr: SocketAddr) -> Result<(Registration, Pin)> {
    let (mut socket, pin) = agent(true).await?;
    let gate = random()?;
    send(&mut socket, &format!("listen {addr} {name}")).await?;
    socket.write_all(&gate).await?;
    let reply = receive(&mut socket).await?;
    let addr = reply
        .parse()
        .with_context(|| format!("cannot share: {reply}"))?;
    Ok((Registration { addr, gate, socket }, pin))
}

pub(super) struct Remote {
    addr: SocketAddr,
    server: Pin,
    local: Pin,
}
impl Remote {
    pub fn load(alias: &str) -> Result<Self> {
        valid_name(alias)?;
        let store = Store::load()?;
        let data = store
            .read(&store.alias(alias)?)?
            .context("unknown host, use retern peer add")?;
        let (addr, pin) = std::str::from_utf8(&data)?
            .split_once(' ')
            .context("bad host record")?;
        Ok(Self {
            addr: address(addr)?,
            server: pin.parse()?,
            local: store.identity()?.pin(),
        })
    }
    async fn request(&self, op: &str) -> Result<UnixStream> {
        let (mut sock, pin) = agent(op == "open").await?;
        ensure!(pin == self.local, "local identity changed");
        send(&mut sock, &format!("{op} {} {}", self.addr, self.server)).await?;
        Ok(sock)
    }
    pub async fn connect(&self, name: &str, req: &Request) -> Result<(UnixStream, u8)> {
        let mut sock = self.request("open").await?;
        sock.write_all(&req.encode(name, true)).await?;
        let caps = sock.read_u8().await?;
        match caps {
            0xff => bail!("server identity or attachment refused"),
            0xfe => return Err(std::io::Error::from(std::io::ErrorKind::NetworkUnreachable).into()),
            _ => ensure!(caps & !protocol::LITERAL == 0, "invalid capabilities"),
        }
        Ok((sock, caps))
    }
    pub async fn status(&self, name: &str) -> Result<()> {
        let mut s = self.request("status").await?;
        send(&mut s, name).await?;
        let info = receive(&mut s).await?;
        ensure!(
            !info.is_empty(),
            "no local attachment for this remote session"
        );
        println!("{info}");
        Ok(())
    }
}

pub(crate) async fn run() -> Result<()> {
    let identity = Store::load()?.identity()?;
    let name = key(identity.pin());
    let (_guard, listener) = relay::bind(&name)?;
    let agent = Arc::new(Agent {
        identity,
        ports: Default::default(),
        clients: Default::default(),
        handshakes: Arc::new(Semaphore::new(40)),
        streams: Arc::new(Semaphore::new(256)),
    });
    println!("READY network");
    std::io::stdout().flush()?;
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            request=listener.accept()=>{
                let (socket,_)=request?;
                if !same_user(&socket) || tasks.len()>=512 {continue;}
                let agent=agent.clone();
                tasks.spawn(async move{let _=agent.handle(socket).await;});
            }
            _=tasks.join_next(),if !tasks.is_empty()=>{}
            _=tokio::time::sleep(Duration::from_secs(2)),if tasks.is_empty()=>return Ok(()),
        }
    }
}

impl Agent {
    async fn handle(self: Arc<Self>, mut socket: UnixStream) -> Result<()> {
        let line = timeout(HANDSHAKE, receive(&mut socket)).await??;
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        match fields.as_slice() {
            ["listen", addr, name] => {
                valid_name(name)?;
                let mut gate = [0; 16];
                timeout(HANDSHAKE, socket.read_exact(&mut gate)).await??;
                let addr = match self.publish(addr.parse()?, name, gate) {
                    Ok(a) => a,
                    Err(e) => return send(&mut socket, &e.to_string()).await,
                };
                if send(&mut socket, &addr.to_string()).await.is_ok() {
                    let _ = socket.read_u8().await;
                }
                let retired = {
                    let ports = self.ports.lock().unwrap();
                    let Some(port) = ports.get(&addr) else {
                        return Ok(());
                    };
                    let mut routes = port.routes.lock().unwrap();
                    if routes.get(*name) == Some(&gate) {
                        routes.remove(*name);
                    }
                    if !routes.is_empty() {
                        return Ok(());
                    }
                    port.routes.clone()
                };
                // Refuse new admissions while final frames drain. A fresh
                // registration may reuse this socket but never this table.
                tokio::time::sleep(Duration::from_secs(1)).await;
                let mut ports = self.ports.lock().unwrap();
                if ports
                    .get(&addr)
                    .is_some_and(|p| Arc::ptr_eq(&p.routes, &retired))
                {
                    ports.remove(&addr);
                }
            }
            [op @ ("open" | "status"), addr, pin] => {
                let addr = addr.parse::<SocketAddr>()?;
                let pin = pin.parse::<Pin>()?;
                let state = {
                    let mut peers = self.clients.lock().unwrap();
                    peers.retain(|_, weak| weak.strong_count() > 0);
                    let key = format!("{addr} {pin}");
                    peers.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| {
                        let dial = Arc::new(Dial::default());
                        peers.insert(key, Arc::downgrade(&dial));
                        dial
                    })
                };
                if *op == "status" {
                    let name = timeout(HANDSHAKE, receive(&mut socket)).await??;
                    let info = state.status(&name).await;
                    return send(&mut socket, &info).await;
                }
                let (req, name) = timeout(HANDSHAKE, Request::read(&mut socket, true)).await??;
                let ready = timeout(HANDSHAKE, self.dial(&state, addr, pin, &req, &name)).await;
                let (conn, stream, role) = match ready {
                    Ok(Ok(pair)) => pair,
                    err => {
                        let retry = match err {
                            Ok(Err(e)) => frontend::interrupted(&e),
                            _ => true,
                        };
                        socket.write_u8(if retry { 0xfe } else { 0xff }).await?;
                        return Ok(());
                    }
                };
                *state
                    .windows
                    .lock()
                    .unwrap()
                    .entry(name.clone())
                    .or_default() += 1;
                let result = async {
                    socket.write_all(&[conn.peer.caps, 0, 1, role]).await?;
                    tunnel(socket, stream, Some(&conn.link)).await
                }
                .await;
                let mut windows = state.windows.lock().unwrap();
                if let Some(n) = windows.get_mut(&name) {
                    *n -= 1;
                    if *n == 0 {
                        windows.remove(&name);
                    }
                }
                result?;
            }
            _ => bail!("unknown agent request"),
        }
        Ok(())
    }
    async fn dial(
        &self,
        state: &Dial,
        addr: SocketAddr,
        pin: Pin,
        req: &Request,
        name: &str,
    ) -> Result<(Arc<Connection>, Stream, u8)> {
        let mut current = state.current.lock().await;
        if let Some(c) = current
            .as_ref()
            .filter(|c| c.link.close_reason().is_none())
            .cloned()
        {
            drop(current);
            let mut stream = Stream::open(&c.link, req, name).await?;
            let role = stream.role().await?;
            return Ok((c, stream, role));
        }
        let ep = auth::dial_with(addr, pin, false, protocol::offers())?;
        let link = ep.connect(addr, "tern.invalid")?.await?;
        let (peer, mut stream) = protocol::initiate(&link, &self.identity, pin, req, name).await?;
        // Never publish a provisional or refused connection to other windows.
        let role = stream.role().await?;
        let conn = Arc::new(Connection {
            link,
            peer,
            _endpoint: ep,
        });
        if conn.peer.v2 {
            *current = Some(conn.clone());
        }
        Ok((conn, stream, role))
    }

    fn publish(self: &Arc<Self>, addr: SocketAddr, name: &str, gate: Token) -> Result<SocketAddr> {
        let mut ports = self.ports.lock().unwrap();
        let addr = if ports
            .get(&addr)
            .is_some_and(|p| !p.routes.lock().unwrap().is_empty())
        {
            addr
        } else {
            let ep = match ports.get(&addr) {
                Some(p) => p.ep.clone(),
                None => self.identity.listen_with(addr, false, protocol::offers())?,
            };
            let addr = ep.local_addr()?;
            let routes = Routes::default();
            let (stop, stopped) = oneshot::channel();
            tokio::spawn(self.clone().listen(ep.clone(), routes.clone(), stopped));
            ports.insert(
                addr,
                Port {
                    routes,
                    ep,
                    _stop: stop,
                },
            );
            addr
        };
        let mut routes = ports[&addr].routes.lock().unwrap();
        ensure!(!routes.contains_key(name), "session already shared");
        routes.insert(name.to_owned(), gate);
        Ok(addr)
    }
    async fn listen(
        self: Arc<Self>,
        ep: quinn::Endpoint,
        routes: Routes,
        mut stop: oneshot::Receiver<()>,
    ) {
        let mut clients = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _=&mut stop=>break,
                _=clients.join_next(),if !clients.is_empty()=>continue,
                next=ep.accept()=>{
                    let Some(incoming)=next else {break;};
                    if routes.lock().unwrap().is_empty(){incoming.refuse();continue;}
                    let Ok(permit)=self.handshakes.clone().try_acquire_owned() else {incoming.refuse();continue;};
                    clients.spawn(self.clone().incoming(incoming,routes.clone(),permit));
                }
            }
        }
        // Dropping the JoinSet cancels unfinished admissions and all old
        // streams, including a peer which keeps trying to open more.
        let _ = timeout(Duration::from_secs(1), async {
            while clients.join_next().await.is_some() {}
        })
        .await;
    }
    async fn incoming(
        self: Arc<Self>,
        incoming: quinn::Incoming,
        routes: Routes,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<()> {
        let (link, peer, mut stream, req, name) = timeout(HANDSHAKE, async {
            let c = incoming.await?;
            let (peer, stream, req, name) = protocol::accept(&c, &self.identity).await?;
            Ok::<_, anyhow::Error>((c, peer, stream, req, name))
        })
        .await??;
        drop(permit);
        let slot = self.streams.clone().try_acquire_owned()?;
        let Some(socket) = admit(&routes, &peer, &mut stream, req, name).await? else {
            return finish(stream.tx).await;
        };
        if !peer.v2 {
            return tunnel(socket, stream, None).await;
        }
        link.set_max_concurrent_bi_streams(32u32.into());
        let peer = Arc::new(peer);
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(async move {
            let _permit = slot;
            tunnel(socket, stream, None).await
        });
        loop {
            tokio::select! {
                _=tasks.join_next(),if !tasks.is_empty()=>continue,
                pair=link.accept_bi()=>{
                    let (mut tx,mut rx)=pair?;
                    let Ok(permit)=self.streams.clone().try_acquire_owned() else {
                        let _=tx.reset(3u32.into());
                        continue;
                    };
                    let (routes,peer)=(routes.clone(),peer.clone());
                    tasks.spawn(async move{
                        let _permit=permit;
                        let (req,name)=timeout(HANDSHAKE,Request::read(&mut rx,true)).await??;
                        let mut stream=Stream{tx,rx};
                        match admit(&routes,&peer,&mut stream,req,name).await?{
                            Some(socket)=>tunnel(socket,stream,None).await,
                            None=>finish(stream.tx).await,
                        }
                    });
                }
                _=tokio::time::sleep(HANDSHAKE),if tasks.is_empty()=>return Ok(()),
            }
        }
    }
}

// The first grant gates multiplexing. Later streams must independently
// pass the same check at their PTY owner, even on an authenticated link.
async fn admit(
    routes: &Routes,
    peer: &Peer,
    stream: &mut Stream,
    req: Request,
    name: String,
) -> Result<Option<UnixStream>> {
    let gate = routes.lock().unwrap().get(&name).copied();
    if let Some(gate) = gate {
        let mut socket = socket(&name).await?;
        let mut data = vec![b'%', peer.caps];
        data.extend(gate);
        data.extend(peer.pin.to_string().as_bytes());
        data.extend(req.encode(&name, true));
        socket.write_all(&data).await?;
        let role = timeout(HANDSHAKE, socket.read_u8()).await??;
        if matches!(role, b'W' | b'R') {
            stream.tx.write_all(&[role]).await?;
            return Ok(Some(socket));
        }
    }
    stream.tx.write_all(b"N").await?;
    Ok(None)
}

async fn finish(mut tx: quinn::SendStream) -> Result<()> {
    tx.finish()?;
    let _ = timeout(Duration::from_secs(1), tx.stopped()).await;
    Ok(())
}

// The local client leg carries chunk lengths so a transport outage is
// distinguishable from a revoked stream even halfway through a large frame.
// No chunk lengths are added to QUIC or to a local PTY display.
async fn tunnel(
    socket: UnixStream,
    stream: Stream,
    client: Option<&quinn::Connection>,
) -> Result<()> {
    let (mut rd, mut wr) = socket.into_split();
    let Stream { mut tx, mut rx } = stream;
    let upload = async {
        tokio::io::copy(&mut rd, &mut tx).await?;
        finish(tx).await
    };
    let download = async {
        loop {
            match rx.read_chunk(16384, true).await {
                Ok(Some(chunk)) => {
                    if chunk.bytes.is_empty() {
                        continue;
                    }
                    if client.is_some() {
                        wr.write_u16(chunk.bytes.len() as u16).await?;
                    }
                    wr.write_all(&chunk.bytes).await?;
                }
                Ok(None) => {
                    if client.is_some() {
                        wr.write_u16(u16::MAX).await?;
                    }
                    wr.shutdown().await?;
                    return Ok::<_, anyhow::Error>(());
                }
                Err(e) => {
                    if let Some(c) = client {
                        let retry = matches!(
                            c.close_reason(),
                            Some(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset)
                        );
                        let _ = wr.write_u16(if retry { 0 } else { u16::MAX }).await;
                    }
                    return Err(e.into());
                }
            }
        }
    };
    tokio::pin!(upload, download);
    if client.is_some() {
        tokio::select! {
            result=&mut download=>result,
            _=&mut upload=>download.await,
        }
    } else {
        tokio::select! {
            result=&mut upload=>result,
            result=&mut download=>{result?;timeout(Duration::from_secs(2),upload).await?}
        }
    }
}
