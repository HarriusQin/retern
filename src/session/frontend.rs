use super::*;
use relay::{Event, Relay};
use std::{collections::VecDeque, fs, path::PathBuf};

pub(super) struct Profile {
    store: Store,
    pub(super) path: PathBuf,
    id: Identity,
    pub(super) peer: Pin,
    pub(super) addr: SocketAddr,
    grant: Grant,
    previous: Option<Grant>,
    pub(super) ttl: Option<u32>,
    pub(super) wake: Arc<tokio::sync::Notify>,
}
impl Profile {
    pub(super) fn load(name: &str, open: Option<(SocketAddr, Pin)>) -> Result<Self> {
        let store = Store::load()?;
        let path = store.record(name)?;
        let id = store.identity()?;
        let data = store.read(&path)?;
        let (addr, peer, grant, previous) = if let Some((addr, pin)) = open {
            ensure!(
                data.is_none(),
                "session exists, use resume or explicitly forget it"
            );
            (addr, pin, OPEN, None)
        } else {
            let b = data.context("missing session record")?;
            ensure!(
                b.starts_with(b"TS01") && b.len() >= 5,
                "invalid session record"
            );
            let start = 5 + b[4] as usize;
            let end = start + 258;
            ensure!(
                b.len() == end + 56 || b.len() == end + 112,
                "invalid session length"
            );
            let addr = std::str::from_utf8(&b[5..start])?.parse()?;
            let peer = std::str::from_utf8(&b[start..start + 129])?.parse()?;
            ensure!(
                b[start + 129..end] == *id.pin().to_string().as_bytes(),
                "local identity changed"
            );
            let grant = Grant::parse(&b[end..end + 56])?;
            ensure!(grant.epoch > 0, "invalid session epoch");
            let previous = (b.len() == end + 112)
                .then(|| Grant::parse(&b[end + 56..]))
                .transpose()?;
            if let Some(p) = &previous {
                ensure!(
                    p.epoch > 0 && p.id == grant.id && p.epoch.checked_add(1) == Some(grant.epoch),
                    "invalid rotation"
                );
            }
            (addr, peer, grant, previous)
        };
        Ok(Self {
            store,
            path,
            id,
            peer,
            addr,
            grant,
            previous,
            ttl: None,
            wake: Arc::new(tokio::sync::Notify::new()),
        })
    }
    fn save(&self, new: &Grant, old: Option<&Grant>, replace: bool) -> Result<()> {
        let addr = self.addr.to_string();
        let mut b = Zeroizing::new(Vec::with_capacity(512));
        b.extend(b"TS01");
        b.push(addr.len() as u8);
        b.extend(addr.as_bytes());
        b.extend(self.peer.to_string().as_bytes());
        b.extend(self.id.pin().to_string().as_bytes());
        new.put(&mut b);
        if let Some(old) = old {
            old.put(&mut b);
        }
        self.store.write(&self.path, &b, replace)
    }
    async fn fast(
        &mut self,
        mut channel: Channel,
        binder: &[u8; 32],
        base: u64,
        public: &[u8],
    ) -> Result<(Channel, u64)> {
        let mut req = self.grant.request(base, binder)?;
        req.extend(self.id.signature(b"resume-client", binder, &req)?);
        let candidate = self
            .grant
            .rotate(auth::rotation(&channel.c, &self.grant.id)?)?;
        // A timed-out request may already have committed. After any interruption
        // the two-slot journal must go through authenticated two-phase recovery.
        self.save(&candidate, Some(&self.grant), true)?;
        self.previous = Some(std::mem::replace(&mut self.grant, candidate));
        channel.tx.write_all(&[1]).await?;
        channel.tx.write_all(&req).await?;
        let mut reply = vec![0; 1 + auth::SIGNATURE];
        channel.rx.read_exact(&mut reply).await?;
        let signed = [Sha256::digest(&req).as_slice(), &reply[..1]].concat();
        self.peer
            .verify_cached(b"resume-server", binder, &signed, public, &reply[1..])?;
        if reply[0] == 0 {
            self.grant = self.previous.take().unwrap();
            self.save(&self.grant, None, true)?;
            bail!("session denied or expired");
        }
        ensure!(reply[0] == 1, "invalid resume result");
        self.finish(channel).await
    }
    async fn finish(&mut self, mut channel: Channel) -> Result<(Channel, u64)> {
        let mut ok = [0; 9];
        channel.rx.read_exact(&mut ok).await?;
        ensure!(ok[0] == b'Y', "session commit failed");
        self.ttl = if auth::retention(&channel.c)? {
            let mut hint = [0; 4];
            channel.rx.read_exact(&mut hint).await?;
            let ttl = u32::from_be_bytes(hint);
            ensure!(ttl <= 31_536_000, "invalid session retention");
            Some(ttl)
        } else {
            None
        };
        if self.previous.is_some() {
            self.save(&self.grant, None, true)?;
            self.previous = None;
        }
        Ok((channel, u64::from_be_bytes(ok[1..].try_into()?)))
    }
    pub(super) async fn establish(
        &mut self,
        ep: &quinn::Endpoint,
        base: u64,
        mut retry: Option<&mut recovery::Recovery>,
    ) -> Result<(Channel, u64)> {
        let mut grant = self.grant.clone();
        let mut retried = false;
        loop {
            let c = match retry.as_deref_mut() {
                Some(retry) => retry.dial(ep, self.addr).await?,
                None => ep.connect(self.addr, "tern.invalid")?.await?,
            };
            let binder = auth::binder(&c)?;
            let (mut tx, mut rx) = c.open_bi().await?;
            let modern = auth::modern(&c)?;
            if modern {
                if grant.epoch > 0
                    && self.previous.is_none()
                    && !crate::config::var("SESSION_FULL").is_ok_and(|v| v == "1")
                    && let Some(public) = self.store.cached(self.peer)
                {
                    return self
                        .fast(Channel { c, tx, rx }, &binder, base, &public)
                        .await;
                }
                tx.write_all(&[0]).await?;
            }
            let mut req = grant.request(base, &binder)?;
            req.extend(self.id.sign(b"client", &binder, &req)?);
            tx.write_all(&req).await?;
            let mut reply = Zeroizing::new(vec![0; SERVER + auth::PROOF]);
            rx.read_exact(&mut reply).await?;
            let signed =
                Zeroizing::new([Sha256::digest(&req).as_slice(), &reply[..SERVER]].concat());
            self.peer
                .verify(b"server", &binder, &signed, &reply[SERVER..])?;
            if reply[32] == 0 {
                c.close(0u32.into(), b"denied");
                // A previously delayed request can commit between our two
                // attempts. Recheck the journal head once in this case.
                if grant.epoch != self.grant.epoch && !retried {
                    grant = self.grant.clone();
                    retried = true;
                    continue;
                }
                if grant.epoch == self.grant.epoch
                    && !retried
                    && let Some(prev) = &self.previous
                {
                    grant = prev.clone();
                    continue;
                }
                bail!("session denied or expired");
            }
            ensure!(reply[32] == 1, "unexpected session result");
            if modern {
                // The public cache is an optimization. Only credentials are
                // mandatory durable state; a cache miss can always resend keys.
                let _ = self
                    .store
                    .remember(self.peer, &reply[SERVER..SERVER + auth::PUBLIC]);
            }
            let next = Grant::parse(&reply[33..SERVER])?;
            ensure!(
                grant.epoch.checked_add(1) == Some(next.epoch)
                    && (grant.epoch == 0 || next.id == grant.id),
                "unexpected session identity"
            );
            // Persist both possible outcomes before allowing the server to commit.
            let previous = (grant.epoch > 0).then_some(grant);
            self.save(&next, previous.as_ref(), self.grant.epoch > 0)?;
            self.grant = next;
            self.previous = previous;
            tx.write_all(b"C").await?;
            return self.finish(Channel { c, tx, rx }).await;
        }
    }
}

pub fn forget(name: &str) -> Result<()> {
    let _exclusive = relay::bind(name)?;
    let store = Store::load()?;
    fs::remove_file(store.record(name)?)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Pending {
    acknowledged: Option<u64>,
    pub(super) queue: VecDeque<Zeroizing<Vec<u8>>>,
}
impl Pending {
    pub(super) fn reconcile(&mut self, n: u64) -> Result<()> {
        if let Some(old) = self.acknowledged {
            ensure!(
                n >= old && n - old <= self.queue.len() as u64,
                "invalid input watermark"
            );
            self.queue.drain(..(n - old) as usize);
        }
        self.acknowledged = Some(n);
        Ok(())
    }
    pub(super) fn add(&mut self, bytes: Vec<u8>) {
        self.queue.push_back(Zeroizing::new(bytes));
    }
    pub(super) fn ack(&mut self) -> Result<()> {
        let n = self
            .acknowledged
            .context("no watermark")?
            .checked_add(1)
            .context("input overflow")?;
        self.reconcile(n)
    }
}
async fn input(tx: &mut quinn::SendStream, bytes: &[u8]) -> Result<()> {
    if !matches!(bytes, [32..=126]) {
        let len = u16::try_from(bytes.len())?.to_be_bytes();
        tx.write_all(&[2, len[0], len[1]]).await?;
    }
    tx.write_all(bytes).await?;
    Ok(())
}
enum Update {
    Ack,
    Frame(Vec<u8>),
    Flush,
    Verify,
    End,
}
async fn receive(
    mut rx: quinn::RecvStream,
    updates: mpsc::Sender<Update>,
    modern: bool,
    pooled: bool,
    inline: Option<mpsc::Sender<Vec<u8>>>,
) -> Result<()> {
    loop {
        let mut head = [0; 4];
        rx.read_exact(&mut head[..1]).await?;
        let u = match head[0] {
            30 if pooled => Update::Verify,
            b'F' if modern => Update::Flush,
            b'V' if modern => Update::Verify,
            0 if !modern => {
                rx.read_exact(&mut head[1..]).await?;
                let n = u32::from_be_bytes(head) as usize;
                ensure!(
                    (1..=retern::LIMIT).contains(&n),
                    "invalid session frame length"
                );
                let mut data = vec![0; n];
                rx.read_exact(&mut data).await?;
                Update::Frame(data)
            }
            tag if cost::inline_len(tag).is_some() => {
                let dest = inline.as_ref().context("unexpected inline update")?;
                let n = cost::inline_len(tag).context("bad inline size")?;
                let mut body = vec![0; n];
                rx.read_exact(&mut body).await?;
                // The ordinary datagram decoder verifies the complete state.
                // The one completed PTY write is independent of its display.
                if dest.send(body).await.is_err() {
                    return Ok(());
                }
                Update::Ack
            }
            1 => Update::Ack,
            31 => {
                let _ = updates.send(Update::End).await;
                return Ok(());
            }
            ch @ 32..=126 if !modern => Update::Frame(vec![ch]),
            _ => bail!("invalid session update"),
        };
        if updates.send(u).await.is_err() {
            return Ok(());
        }
    }
}
pub(super) struct Local {
    pub(super) relay: Relay,
    view: Screen,
    pending: Pending,
    size: Option<[u8; 5]>,
}
impl Local {
    pub(super) fn new(relay: Relay) -> Self {
        Self {
            relay,
            view: Screen::default(),
            pending: Pending::default(),
            size: None,
        }
    }
    pub(super) async fn online(&mut self, link: Channel, applied: u64) -> Result<bool> {
        let Channel { c, mut tx, rx } = link;
        self.relay.reconnected(c.clone());
        self.pending.reconcile(applied)?;
        let (out, mut events) = mpsc::channel(8);
        let pooled = auth::pooled(&c)?;
        let modern = !pooled && auth::modern(&c)?;
        let mut transcript = pooled.then(pool::Transcript::default);
        if pooled {
            // A reattached slot always starts with a full, independent baseline.
            self.view = Screen::default();
        }
        let mut flow = flow::Rx::default();
        if auth::history(&c)? {
            flow.enable_history();
        }
        let mut delayed = Vec::new();
        let mut due = None;
        let mut settling = false;
        let mut verified = false;
        let (frames, mut incoming) = mpsc::channel(32);
        let base = self.view.n;
        let (ack_tx, mut combined) = mpsc::channel(32);
        let fused = auth::echo(&c)?;
        let reader = tokio::spawn(receive(
            rx,
            out,
            modern,
            pooled,
            fused.then(|| frames.clone()),
        ));
        // These futures are owned by this epoch, including partial reads.
        // Cancelling the connection drops them and all queued publications.
        let lanes = async {
            tokio::select! {
                result=client::reliable(c.clone(),frames.clone(),V7,base,fused.then_some(ack_tx))=>result,
                _=client::datagrams(c.clone(),frames,"clean".into())=>Ok(()),
            }
        };
        tokio::pin!(lanes);
        let mut reading = modern;
        if let Some(size) = self.size {
            tx.write_all(&size).await?;
        }
        for bytes in &self.pending.queue {
            if modern {
                flow.input(base, bytes);
            }
            input(&mut tx, bytes).await?;
        }
        loop {
            self.relay.input_pending(!self.pending.queue.is_empty());
            let expiry = flow.deadline();
            tokio::select! {
             _=async{tokio::time::sleep_until(expiry.unwrap()).await},if expiry.is_some()=>flow.expire(),
             _=async{tokio::time::sleep_until(due.unwrap()).await},if due.is_some()=>{
                tx.write_all(&delayed).await?;
                delayed.clear();
                due=None;
             }
             Some(())=combined.recv(),if fused=>self.pending.ack()?,
             result=&mut lanes,if reading && !verified=>{
                reading=false;
                // On connection close, consume the ordered End or error from
                // the control reader, even if the other lane observed EOF first.
                if c.close_reason().is_none(){result?;bail!("display lane stopped");}
             }
             Some(packet)=async{
                 if let Some(p)=flow.ready(self.view.n){Some(p)}else{incoming.recv().await}
             },if modern && !verified=>{
                let old=self.view.n;
                match flow.apply(&mut self.view,packet)?{
                    flow::Action::Skip=>continue,
                    flow::Action::Reject(k)=>{
                        delayed.push(0);
                        delayed.extend(k.to_be_bytes());
                        tx.write_all(&delayed).await?;
                        delayed.clear();due=None;
                    }
                    flow::Action::Display(base,data)=>{
                        let echo=matches!(data[0],0xa0..=0xfe);
                        self.relay.publish(&self.view,base,data);
                        let flush=settling||base==0||!delayed.is_empty();
                        let gap=self.view.n-old;
                        if gap<=32{delayed.push(127+gap as u8);}
                        else{delayed.push(1);delayed.extend(self.view.n.to_be_bytes());}
                        if flush{tx.write_all(&delayed).await?;delayed.clear();due=None;}
                        else{due=(!echo).then(||Instant::now()+Duration::from_millis(34));}
                    }
                }
             }
             update=events.recv()=>match update {
              Some(Update::Flush)=>{
                settling=true;
                if !delayed.is_empty(){tx.write_all(&delayed).await?;delayed.clear();due=None;}
              }
              Some(Update::Verify)=>{
                ensure!((pooled || settling) && !verified && delayed.is_empty(),"unexpected verification");
                settling=true;
                let mut receipt=vec![4];receipt.extend(transcript.as_ref().map_or_else(||flow.receipt(),pool::Transcript::receipt));
                tx.write_all(&receipt).await?;
                verified=true;
              }
              Some(Update::End)=>{
                ensure!(!(modern||pooled)||verified,"missing final verification");
                if !pooled { let _=timeout(Duration::from_secs(3),c.closed()).await; }
                return Ok(true);
              }
              None=>{reader.await??;bail!("session stream lost");}
              Some(Update::Ack)=>self.pending.ack()?,
              Some(Update::Frame(mut packet))=>{
                if let [ch @ 32..=126]=packet[..]{packet=retern::expand_echo(self.view.n,ch)?;}
                let (target,base)=retern::header(&retern::unpack(&packet)?)?;
                ensure!(base==0||base==self.view.n,"wrong session baseline");
                ensure!(self.view.apply(&packet)?&&self.view.n==target,"invalid session update");
                ensure!(!verified,"frame after verification");
                if let Some(log)=&mut transcript {log.record(&self.view);}
                self.relay.publish(&self.view,base,packet);
              }
             },
             event=self.relay.events.recv(),if self.pending.queue.len()<64 && !settling=>match event{
              Some(Event::Input(bytes))=>{
               self.relay.input_pending(true);
               self.pending.add(bytes);
               let bytes=self.pending.queue.back().unwrap();
               if modern{
                  flow.input(self.view.n,bytes);
                  let packet=Zeroizing::new(client::control(bytes,V7,std::mem::take(&mut delayed)));
                  due=None;
                  tx.write_all(&packet).await?;
               }else{input(&mut tx,bytes).await?;}
              }
              Some(Event::Resize(size))=>{
               if self.size!=Some(size){
                    self.size=Some(size);
                    flow.reset();
                    delayed.extend(size);
                    tx.write_all(&delayed).await?;
                    delayed.clear();due=None;
               }
              }
              Some(Event::Expired)|None=>{
                if pooled {tx.finish()?;} else {c.close(0u32.into(),b"detached");}
                return Ok(false);
              }
             }
            }
        }
    }
}

pub(super) fn interrupted(e: &anyhow::Error) -> bool {
    if let Some(c) = e
        .chain()
        .find_map(|cause| cause.downcast_ref::<quinn::ConnectionError>())
    {
        return matches!(
            c,
            quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset
        );
    }
    if let Some(io) = e.downcast_ref::<std::io::Error>() {
        return matches!(
            io.kind(),
            std::io::ErrorKind::NetworkUnreachable
                | std::io::ErrorKind::HostUnreachable
                | std::io::ErrorKind::AddrNotAvailable
                | std::io::ErrorKind::NetworkDown
        );
    }
    e.is::<quinn::ReadExactError>()
        || e.is::<quinn::WriteError>()
        || e.is::<tokio::time::error::Elapsed>()
}
pub async fn run(name: &str, open: Option<(SocketAddr, Pin)>) -> Result<()> {
    let bound = relay::bind(name)?;
    let mut profile = Profile::load(name, open)?;
    let ep = auth::dial(profile.addr, profile.peer)?;
    let mut link = timeout(HANDSHAKE, profile.establish(&ep, 0, None)).await??;
    let adaptive = crate::config::var("ADAPT_IDLE").is_ok_and(|v| v == "1");
    let relay = Relay::with_idle(
        bound,
        ep.clone(),
        link.0.c.clone(),
        adaptive,
        profile.wake.clone(),
    )?;
    let mut local = Local::new(relay);
    loop {
        match local.online(link.0, link.1).await {
            Ok(end) => {
                if end {
                    fs::remove_file(&profile.path)?;
                }
                local.relay.finish().await;
                return Ok(());
            }
            Err(e) if interrupted(&e) => {}
            Err(e) => return Err(e),
        }
        let mut retry = recovery::Recovery::new(profile.ttl, profile.wake.clone());
        loop {
            let result = match timeout(
                HANDSHAKE,
                profile.establish(&ep, local.view.n, Some(&mut retry)),
            )
            .await
            {
                Ok(res) => res,
                Err(e) => Err(e.into()),
            };
            match result {
                Ok(next) => {
                    link = next;
                    break;
                }
                Err(e) if interrupted(&e) => {
                    if local.relay.expired() {
                        return Ok(());
                    }
                    retry.wait().await?;
                    if local.relay.expired() {
                        return Ok(());
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_connection_failures_keep_their_retry_policy() {
        use quinn::{ConnectionError, ReadError, ReadExactError, WriteError};
        for (e, expected) in [
            (ConnectionError::TimedOut, true),
            (ConnectionError::LocallyClosed, false),
        ] {
            let read = ReadExactError::ReadError(ReadError::ConnectionLost(e.clone()));
            assert_eq!(interrupted(&read.into()), expected);
            assert_eq!(interrupted(&WriteError::ConnectionLost(e).into()), expected);
        }
    }
    #[test]
    fn replay_starts_after_the_exact_committed_prefix() {
        let mut q = Pending::default();
        q.reconcile(8).unwrap();
        q.add(b"a".to_vec());
        q.add(b"b".to_vec());
        q.reconcile(9).unwrap();
        assert_eq!(q.queue.len(), 1);
        assert_eq!(&**q.queue.front().unwrap(), b"b");
        assert!(q.reconcile(8).is_err());
        assert!(q.reconcile(11).is_err());
        q.reconcile(10).unwrap();
        assert!(q.queue.is_empty());
    }
}
