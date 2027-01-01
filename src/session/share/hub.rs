use super::*;
use tokio::net::UnixListener;

pub(super) struct Update {
    pub screen: Screen,
    pub delta: Vec<u8>,
    pub snapshot: tokio::sync::OnceCell<Vec<u8>>,
}
pub(super) struct Device {
    pub pin: Pin,
    pub gate: Token,
    pub cancel: oneshot::Sender<()>,
}
pub(super) struct Request {
    pub mode: u8,
    pub session: Token,
    pub lease: Token,
}
impl Request {
    pub fn first(mode: u8) -> Self {
        Self {
            mode,
            session: [0; 16],
            lease: [0; 16],
        }
    }
}
pub(super) struct View {
    pub id: u64,
    pub session: Token,
    pub lease: Token,
    pub role: watch::Receiver<bool>,
    pub written: watch::Receiver<u64>,
    pub frames: watch::Receiver<Option<Arc<Update>>>,
}
pub(super) enum Control {
    Join(Request, Option<Device>, oneshot::Sender<Option<View>>),
    Left(u64),
    Admin(String, oneshot::Sender<Result<String>>),
}
pub(super) enum Action {
    Key(Zeroizing<Vec<u8>>),
    Size(u16, u16),
}
#[derive(Clone)]
pub(super) struct Bus {
    pub commands: mpsc::Sender<Control>,
    pub keys: mpsc::Sender<(u64, Action, oneshot::Sender<()>)>,
}
struct Attachment {
    device: Option<Device>,
    write: watch::Sender<bool>,
    progress: watch::Sender<u64>,
}
pub(super) struct Hub {
    pub name: String,
    session: Token,
    network: Option<broker::Registration>,
    grants: BTreeMap<String, bool>,
    members: BTreeMap<u64, Attachment>,
    next_id: u64,
    writer: Option<u64>,
    // A resume can reclaim only the last lease issued to this device.
    // A new writer, downgrade or revoke invalidates it immediately.
    last: Option<(Pin, Token)>,
    frames: watch::Sender<Option<Arc<Update>>>,
}
impl Hub {
    pub fn new(name: &str) -> Result<Self> {
        Ok(Self {
            name: name.to_owned(),
            session: random()?,
            network: None,
            grants: BTreeMap::new(),
            members: BTreeMap::new(),
            next_id: 0,
            writer: None,
            last: None,
            frames: watch::channel(None).0,
        })
    }
    pub async fn listen(&mut self, addr: SocketAddr) -> Result<String> {
        ensure!(self.network.is_none(), "already shared");
        let (reg, pin) = timeout(HANDSHAKE, broker::register(&self.name, addr)).await??;
        let info = format!("SHARING {} {pin}", reg.addr);
        self.network = Some(reg);
        Ok(info)
    }
    pub fn info(&self) -> String {
        let addr = self
            .network
            .as_ref()
            .map_or_else(|| "local".to_string(), |n| n.addr.to_string());
        let writer = self
            .writer
            .and_then(|i| self.members.get(&i))
            .map_or("none", |m| {
                if m.device.is_none() {
                    "local"
                } else {
                    "remote"
                }
            });
        let n = self.frames.borrow().as_ref().map_or(0, |f| f.screen.n);
        format!(
            "state={n} listen={addr} viewers={} writer={writer} devices={}",
            self.members.len(),
            self.grants.len()
        )
    }
    fn demote(&mut self) {
        if let Some(id) = self.writer.take()
            && let Some(old) = self.members.get(&id)
        {
            old.write.send_replace(false);
        }
    }
    fn remove(&mut self, id: u64) {
        if self.writer == Some(id) {
            self.writer = None;
        }
        self.members.remove(&id);
    }
    fn join(&mut self, req: Request, device: Option<Device>, base: u64) -> Option<View> {
        let pin = device.as_ref().map(|d| d.pin);
        let control = match &device {
            None => true,
            Some(d) => {
                if self.network.as_ref()?.gate != d.gate || d.cancel.is_closed() {
                    return None;
                }
                *self.grants.get(&d.pin.to_string())?
            }
        };
        let mut lease = [0; 16];
        let writable = match req.mode {
            b'A' => control && self.writer.is_none(),
            b'R' => false,
            b'T' if control => true,
            b'C' if req.session == self.session && device.is_some() => {
                control && self.last == Some((pin?, req.lease))
            }
            _ => return None,
        };
        // Keep slots for local recovery. A writer resuming the same lease
        // can replace its old connection even while that link is timing out.
        let renewing = writable && req.mode == b'C';
        if let Some(pin) = pin
            && !renewing
        {
            let mut remote = 0;
            let mut device = 0;
            for d in self.members.values().filter_map(|m| m.device.as_ref()) {
                remote += 1;
                device += usize::from(d.pin == pin);
            }
            if remote >= 24 || device >= 8 {
                return None;
            }
        }
        if renewing && let Some(old) = self.writer.take() {
            self.members.remove(&old);
        }
        if self.members.len() >= MAX_VIEWS {
            return None;
        }
        self.next_id = self.next_id.checked_add(1)?;
        let id = self.next_id;
        if writable {
            lease = if req.mode == b'C' {
                req.lease
            } else {
                random().ok()?
            };
            self.demote();
            self.writer = Some(id);
            self.last = pin.map(|p| (p, lease));
        }
        let (write, role) = watch::channel(writable);
        let (progress, written) = watch::channel(base);
        self.members.insert(
            id,
            Attachment {
                device,
                write,
                progress,
            },
        );
        Some(View {
            id,
            session: self.session,
            lease,
            role,
            written,
            frames: self.frames.subscribe(),
        })
    }
    fn restrict(&mut self, pin: Pin, revoke: bool) {
        if self.last.is_some_and(|(p, _)| p == pin) {
            self.last = None;
        }
        let ids: Vec<_> = self
            .members
            .iter()
            .filter_map(|(&id, m)| m.device.as_ref().filter(|d| d.pin == pin).map(|_| id))
            .collect();
        for id in ids {
            if self.writer == Some(id) {
                self.demote();
            }
            if revoke {
                self.members.remove(&id);
            }
        }
    }
    async fn admin(&mut self, msg: &str) -> Result<String> {
        let args: Vec<_> = msg.split_ascii_whitespace().collect();
        match args.as_slice() {
            ["info"] => return Ok(self.info()),
            ["devices"] => {
                return Ok(self
                    .grants
                    .iter()
                    .map(|(p, w)| format!("{p} {}", if *w { "control" } else { "read" }))
                    .collect::<Vec<_>>()
                    .join("\n"));
            }
            ["share", addr] => return self.listen(address(addr)?).await,
            ["grant", p, mode @ ("control" | "read")] => {
                let pin: Pin = p.parse()?;
                let control = *mode == "control";
                ensure!(
                    self.grants.len() < 64 || self.grants.contains_key(&pin.to_string()),
                    "device limit"
                );
                self.grants.insert(pin.to_string(), control);
                if !control {
                    self.restrict(pin, false);
                }
            }
            ["revoke", p] => {
                let pin: Pin = p.parse()?;
                ensure!(
                    self.grants.remove(&pin.to_string()).is_some(),
                    "unknown device"
                );
                self.restrict(pin, true);
            }
            ["unshare"] => {
                self.network = None;
                let ids: Vec<_> = self
                    .members
                    .iter()
                    .filter_map(|(&i, m)| m.device.is_some().then_some(i))
                    .collect();
                for i in ids {
                    self.remove(i);
                }
                self.last = None;
                self.grants.clear();
            }
            _ => bail!(
                "expected share, unshare, devices, grant PIN read|control, revoke PIN or stop"
            ),
        }
        Ok("OK".into())
    }
    fn publish(&self, s: &mut Session, eof: bool) -> Result<()> {
        let base = s.enc.screen().n;
        s.update(eof, &mut None)?;
        let grid = s.enc.screen();
        if grid.n != base {
            let mut delta = Vec::new();
            if base != 0 && self.frames.receiver_count() > 0 {
                let raw = s.enc.compact(base);
                if raw.len() <= retern::LIMIT {
                    delta = if raw.first() == Some(&0x30) && raw.len() >= 96 {
                        retern::pack(&raw)?
                    } else {
                        raw
                    };
                }
            }
            self.frames.send_replace(Some(Arc::new(Update {
                screen: grid.clone(),
                delta,
                snapshot: Default::default(),
            })));
        }
        Ok(())
    }
    pub async fn run(mut self, listener: UnixListener, mut s: Session) -> Result<()> {
        let (ct, mut cmds) = mpsc::channel(64);
        let (keys, mut key_rx) = mpsc::channel(32);
        let bus = Bus { commands: ct, keys };
        let local = Arc::new(Semaphore::new(48));
        let mut stopping = None;
        loop {
            tokio::select! {
                conn=listener.accept()=>{
                    let (stream,_)=conn?;
                    if same_user(&stream) && let Ok(permit)=local.clone().try_acquire_owned(){
                        transport::local(stream,bus.clone(),permit);
                    }
                }
                _=async{ self.network.as_mut().unwrap().socket.read_u8().await },if self.network.is_some()=>{
                    let addr=self.network.take().unwrap().addr;
                    // The owner survives a router crash. Only a fresh local
                    // registration can restore access to this exact address.
                    if self.listen(addr).await.is_err(){let _=self.admin("unshare").await;}
                }
                Some(cmd)=cmds.recv()=>match cmd {
                    Control::Admin(msg,reply) if msg=="stop"=>{ stopping=Some(reply);break; }
                    Control::Admin(msg,reply)=>{let _=reply.send(self.admin(&msg).await);}
                    Control::Join(req,device,reply)=>{
                        if reply.is_closed(){continue;}
                        let view=self.join(req,device,s.sink.committed);
                        if let Err(Some(view))=reply.send(view){self.remove(view.id);}
                    }
                    Control::Left(id)=>self.remove(id),
                },
                Some((id,action,committed))=key_rx.recv(),if !s.sink.writing=>{
                    // Re-check at dispatch, including events queued before a takeover.
                    if self.writer!=Some(id) || committed.is_closed(){continue;}
                    match action{
                        Action::Key(data)=>{s.key(data)?;}
                        Action::Size(w,h)=>s.resize(w,h)?,
                    }
                    let _=committed.send(());
                }
                done=s.sink.done.recv(),if s.sink.writing=>{
                    let n=done.context("PTY writer closed")??;
                    if let Some(m)=self.writer.and_then(|i|self.members.get(&i)) && m.device.is_some() && n>*m.progress.borrow(){
                        m.progress.send_replace(n);
                    }
                    s.sink.writing=false;
                }
                output=s.process.output.recv()=>{
                    let Some(data)=output else {break};
                    s.output(&data?,None,0)?;
                }
                _=s.pacer.wait(),if s.dirty=>self.publish(&mut s,false)?,
            }
        }
        if stopping.is_some() {
            expire_group(&s.process).await;
        }
        if s.dirty {
            self.publish(&mut s, true)?;
        }
        drop(self.frames);
        // Flush terminal updates before retiring the endpoint. Slow readers
        // have a bounded drain window, and cannot delay the PTY loop.
        let _ = timeout(Duration::from_secs(2), async {
            while !self.members.is_empty() {
                if let Some(Control::Left(id)) = cmds.recv().await {
                    self.members.remove(&id);
                }
            }
        })
        .await;
        if let Some(reply) = stopping {
            let _ = reply.send(Ok("OK".into()));
            drop(bus);
            let _ = timeout(Duration::from_secs(1), local.acquire_many(48)).await;
        }
        Ok(())
    }
}
