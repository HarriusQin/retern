use super::*;
#[path = "pool.rs"]
pub(crate) mod pool;
#[path = "share/mod.rs"]
pub(crate) mod share;
use tokio::sync::Semaphore;

enum Output {
    Bytes(Vec<u8>),
    Frame(Box<flow::Flight>),
    End,
}
struct Active {
    conn: quinn::Connection,
    rx: mpsc::Receiver<Message>,
    tx: mpsc::Sender<Output>,
    writer: tokio::task::JoinHandle<Result<()>>,
    deferred: std::collections::VecDeque<Message>,
    anchor: u64,
    initial_input: u64,
    flow: Option<flow::Tx>,
    schedule: Option<schedule::Schedule>,
    timing: Option<timeline::Timeline>,
    history: bool,
    transcript: Option<pool::Transcript>,
    reader: tokio::task::JoinHandle<()>,
}

async fn read(mut rx: quinn::RecvStream, events: mpsc::Sender<Message>) -> Result<()> {
    loop {
        let mut tag = [0];
        rx.read_exact(&mut tag).await?;
        let action = match tag[0] {
            32..=126 => Message::Input(Zeroizing::new(tag.to_vec()), 1),
            2 => {
                let mut len = [0; 2];
                rx.read_exact(&mut len).await?;
                let n = u16::from_be_bytes(len) as usize;
                ensure!((1..=4096).contains(&n), "input length");
                let mut data = Zeroizing::new(vec![0; n]);
                rx.read_exact(&mut data).await?;
                Message::Input(data, n + 3)
            }
            3 => {
                let mut size = [0; 4];
                rx.read_exact(&mut size).await?;
                let w = u16::from_be_bytes(size[..2].try_into()?);
                let h = u16::from_be_bytes(size[2..].try_into()?);
                ensure!(
                    (1..=512).contains(&w) && (1..=256).contains(&h),
                    "invalid size"
                );
                Message::Resize(w, h)
            }
            _ => bail!("unknown session control"),
        };
        if events.send(action).await.is_err() {
            return Ok(());
        }
    }
}

// Wait only for an opportunity to put ordered input acknowledgements
// in the same QUIC packet as the display. Never hold a display frame.
#[derive(Default)]
struct InputAcks {
    count: usize,
    due: Option<Instant>,
}
impl InputAcks {
    fn add(&mut self, now: Instant) {
        self.due.get_or_insert(now + Duration::from_millis(8));
        self.count += 1;
    }
    // A literal terminal character and an independent count of one completed input.
    // No prediction or reference to pending input is needed to render this.
    fn pack_echo(&mut self, body: &mut Vec<u8>) -> bool {
        if body.len() > 1 {
            body.insert(0, 0x1c);
        } else if self.count > 0 && matches!(body.as_slice(), [32..=126]) {
            self.count -= 1;
            if self.count == 0 {
                self.due = None;
            }
            body[0] |= 0x80;
            return true;
        }
        false
    }
    fn take(&mut self) -> Vec<u8> {
        self.due = None;
        vec![1; std::mem::take(&mut self.count)]
    }
}

async fn write(
    mut tx: quinn::SendStream,
    mut output: mpsc::Receiver<Output>,
    applied: u64,
    ttl: u32,
    c: &quinn::Connection,
) -> Result<()> {
    let modern = !auth::pooled(c)? && auth::modern(c)?;
    let fused = auth::echo(c)?;
    let allow_inline = fused && !crate::config::var("NO_INLINE").is_ok_and(|v| v == "1");
    let mut inline_count = 0usize;
    let mut combined = 0usize;
    let mut stats = Stats {
        adaptive: true,
        guarded: true,
        v4: true,
        ..Default::default()
    };
    let mut welcome = vec![b'Y'];
    welcome.extend(applied.to_be_bytes());
    if !auth::pooled(c)? && auth::retention(c)? {
        welcome.extend(ttl.to_be_bytes());
    }
    tx.write_all(&welcome).await?;
    let mut acks = InputAcks::default();
    loop {
        let data = if let Some(due) = acks.due {
            if Instant::now() >= due || acks.count >= 64 {
                tx.write_all(&acks.take()).await?;
                continue;
            }
            match tokio::time::timeout_at(due, output.recv()).await {
                Ok(msg) => msg,
                Err(_) => continue,
            }
        } else {
            output.recv().await
        };
        let Some(mut data) = data else { break };
        if modern && matches!(&data,Output::Bytes(b) if b==&[1]) {
            acks.add(Instant::now());
            continue;
        }
        if fused
            && let Output::Frame(f) = &mut data
            && f.plan.echo
            && f.plan.delivery == sender::Delivery::Reliable
        {
            combined += usize::from(acks.pack_echo(&mut f.plan.body));
        }
        let inline = match &data {
            Output::Frame(f) if allow_inline => {
                let n = f.plan.body.len() + 5 * usize::from(f.plan.strong());
                cost::inline_tag(n, f.inline, acks.count)
            }
            _ => None,
        };
        if inline.is_some() {
            acks.count = 0;
            acks.due = None;
            inline_count += 1;
        } else if acks.count > 0 {
            tx.write_all(&acks.take()).await?;
        }
        match data {
            Output::Bytes(buf) => {
                if !modern && buf != [1] {
                    stats.bytes += buf.len();
                    stats.streams += 1;
                }
                tx.write_all(&buf).await?;
            }
            Output::Frame(f) => {
                if stats.lane.is_none() {
                    stats.lane = Some(c.open_uni().await?);
                }
                stats
                    .send(c, f.plan, &f.digest, inline.map(|tag| (&mut tx, tag)))
                    .await?;
            }
            Output::End => {
                if trace() {
                    if fused {
                        println!("inline_frames={inline_count} combined={combined}");
                    }
                    println!(
                        "session state_bytes={} datagrams={} reliable={} repairs={} snapshots={} unchecked={} guard1={} guard2={} guard4={}",
                        stats.bytes + stats.prefix_bytes,
                        stats.datagrams,
                        stats.streams,
                        stats.repairs,
                        stats.snapshots,
                        stats.width_counts[0],
                        stats.width_counts[1],
                        stats.width_counts[2],
                        stats.width_counts[4]
                    );
                }
                tx.write_all(&[31]).await?;
                tx.finish()?;
                let _ = tx.stopped().await?;
                break;
            }
        }
    }
    Ok(())
}
fn trace() -> bool {
    crate::config::var("SESSION_STATS").is_ok_and(|s| s == "1")
}
impl Active {
    fn start(link: Channel, base: u64, applied: u64, ttl: u32) -> Result<Self> {
        let Channel { c, tx, rx } = link;
        let pooled = auth::pooled(&c)?;
        let modern = !pooled && auth::modern(&c)?;
        let mut flow = modern.then(|| flow::Tx::new(base));
        if auth::echo(&c)?
            && let Some(f) = &mut flow
        {
            f.enable_cost();
        }
        let history = auth::history(&c)?;
        if history && let Some(f) = &mut flow {
            f.enable_history();
        }
        let schedule = (history && !crate::config::var("NO_PACING").is_ok_and(|s| s == "1"))
            .then(schedule::Schedule::default);
        let timing = (modern && crate::config::var("TIMELINE").is_ok_and(|v| v == "1"))
            .then(|| timeline::Timeline::new(base));
        let (events, control) = mpsc::channel(32);
        let (output, frames) = mpsc::channel(32);
        let reader = tokio::spawn(async move {
            if modern || pooled {
                let _ = read_control(rx, events, V7, Some(base)).await;
            } else {
                let _ = read(rx, events).await;
            }
        });
        let close = c.clone();
        let writer = tokio::spawn(async move {
            let result = write(tx, frames, applied, ttl, &close).await;
            if result.is_err() && !pooled {
                close.close(1u32.into(), b"output interrupted");
            }
            result
        });
        Ok(Self {
            flow,
            history,
            schedule,
            timing,
            transcript: pooled.then(pool::Transcript::default),
            reader,
            conn: c,
            rx: control,
            tx: output,
            writer,
            deferred: Default::default(),
            anchor: base,
            initial_input: applied,
        })
    }
    fn send(&self, buf: Vec<u8>) {
        self.enqueue(Output::Bytes(buf));
    }
    fn enqueue(&self, msg: Output) {
        if self.tx.try_send(msg).is_err() {
            if self.transcript.is_some() {
                self.reader.abort();
                self.writer.abort();
            } else {
                self.conn.close(2u32.into(), b"slow receiver");
            }
        }
    }
    fn publish(&mut self, enc: &Encoder, prev: Option<&Screen>) -> Result<()> {
        let n = enc.screen().n;
        if let Some(flow) = &mut self.flow {
            if n > flow.latest() {
                let mut flight =
                    flow.publish(enc, prev, self.conn.max_datagram_size().unwrap_or(0))?;
                if let Some(s) = &mut self.schedule {
                    flight.inline = flight.inline && s.inline(Instant::now());
                }
                if let Some(t) = &mut self.timing {
                    t.frame(
                        enc,
                        flight.plan.body.len(),
                        flight.plan.strong() || prev.is_none_or(|old| old.alt != enc.screen().alt),
                    );
                }
                self.enqueue(Output::Frame(Box::new(flight)));
            }
            return Ok(());
        }
        if n == 0 || n == self.anchor {
            return Ok(());
        }
        if self.anchor > n {
            self.anchor = 0;
        }
        let plan = sender::plan(enc, prev, V7, self.anchor, self.anchor, 0)?;
        let mut buf = plan.body;
        // One self-delimiting ASCII echo or a big-endian length whose high byte is zero.
        if buf.len() != 1 {
            ensure!(buf.len() <= retern::LIMIT, "session frame too large");
            let mut framed = Vec::with_capacity(buf.len() + 4);
            framed.extend((buf.len() as u32).to_be_bytes());
            framed.append(&mut buf);
            buf = framed;
        }
        if let Some(log) = &mut self.transcript {
            log.record(enc.screen());
        }
        self.send(buf);
        self.anchor = n;
        Ok(())
    }
    fn wake(&self) -> Option<Instant> {
        self.flow.as_ref()?.wake(self.conn.rtt())
    }
    fn tick(&mut self, enc: &Encoder) -> Result<()> {
        if let Some(flow) = &mut self.flow {
            flow.expire();
            if flow
                .repair_deadline(self.conn.rtt())
                .is_some_and(|t| t <= Instant::now())
            {
                let f = flow.repair(enc, false)?;
                if let Some(s) = &mut self.schedule {
                    s.repair(Instant::now());
                }
                if let Some(t) = &mut self.timing {
                    t.event("repair", f.plan.target);
                }
                self.enqueue(Output::Frame(Box::new(f)));
            }
        }
        Ok(())
    }
    fn feedback(&mut self, msg: Message, enc: &Encoder) -> Result<()> {
        let flow = self.flow.as_mut().context("unexpected feedback")?;
        match msg {
            Message::Ack(k) => {
                flow.ack(k, self.conn.rtt())?;
                if let Some(s) = &mut self.schedule {
                    s.confirm(flow.settled());
                }
                if let Some(t) = &mut self.timing {
                    t.event("ack", k);
                }
            }
            Message::Reject(k) => {
                if let Some(f) = flow.reject(k, enc)? {
                    if let Some(s) = &mut self.schedule {
                        s.repair(Instant::now());
                    }
                    if let Some(t) = &mut self.timing {
                        t.event("reject", k);
                    }
                    self.enqueue(Output::Frame(Box::new(f)));
                }
            }
            _ => bail!("unexpected session control"),
        }
        Ok(())
    }
    async fn drain(&mut self, enc: &Encoder) -> Result<()> {
        // The control stream can overtake both display lanes. Flush queued ACKs
        // first, then request the transcript only once the last state is known.
        if let Some(flow) = &mut self.flow {
            if flow.repair_deadline(self.conn.rtt()).is_some() {
                let f = flow.repair(enc, false)?;
                if let Some(s) = &mut self.schedule {
                    s.repair(Instant::now());
                }
                if let Some(t) = &mut self.timing {
                    t.event("repair", f.plan.target);
                }
                self.enqueue(Output::Frame(Box::new(f)));
            }
            self.send(vec![b'F']);
            let mut verifying = false;
            loop {
                if !verifying && self.flow.as_ref().unwrap().settled() {
                    self.send(vec![b'V']);
                    verifying = true;
                }
                match self.rx.recv().await.context("missing receipt")? {
                    Message::Input(..) | Message::Resize(..) => continue,
                    Message::Verify(hash) if verifying => {
                        let flow = self.flow.as_ref().unwrap();
                        ensure!(hash == flow.receipt(), "session transcript mismatch");
                        if trace() {
                            if self.history {
                                println!("temporal_v4=1");
                            }
                            if let Some(s) = &self.schedule {
                                s.report();
                            }
                            flow.report();
                        }
                        if let Some(t) = &self.timing {
                            t.report();
                        }
                        break;
                    }
                    msg => self.feedback(msg, enc)?,
                }
            }
        }
        if let Some(log) = &self.transcript {
            self.send(vec![30]);
            loop {
                match self.rx.recv().await.context("missing pool receipt")? {
                    Message::Input(..) | Message::Resize(..) => continue,
                    Message::Verify(hash) => {
                        ensure!(hash == log.receipt(), "pool transcript mismatch");
                        break;
                    }
                    _ => bail!("unexpected pool control"),
                }
            }
        }
        self.tx
            .send(Output::End)
            .await
            .map_err(|_| anyhow::anyhow!("writer stopped"))?;
        (&mut self.writer).await??;
        Ok(())
    }
    async fn finish(mut self, enc: &Encoder) -> Result<()> {
        let result = timeout(Duration::from_secs(4), self.drain(enc))
            .await
            .context("session verification timed out")
            .and_then(|r| r);
        if self.transcript.is_some() {
            return result;
        }
        if result.is_ok() {
            self.conn.close(0u32.into(), b"done");
        } else {
            self.conn.close(5u32.into(), b"session not verified");
        }
        result
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        if self.transcript.is_none() {
            self.conn.close(3u32.into(), b"detached");
        }
        self.reader.abort();
        self.writer.abort();
    }
}
// The non-Send VT stays on the owner task. Only its blocking PTY writer
// moves to a thread. At most one user event is committed but not yet written.
// Session-owned terminal replies share that writer so bytes never interleave.
struct Job {
    seq: Option<u64>,
    bytes: Zeroizing<Vec<u8>>,
}
struct Sink {
    jobs: mpsc::Sender<Job>,
    done: mpsc::Receiver<std::io::Result<u64>>,
    writing: bool,
    committed: u64,
}
impl Sink {
    fn new(p: &mut pty::Pty) -> Self {
        let mut input = std::mem::replace(&mut p.input, Box::new(std::io::sink()));
        let (jobs, mut queue) = mpsc::channel::<Job>(16);
        let (report, done) = mpsc::channel(1);
        std::thread::spawn(move || {
            while let Some(job) = queue.blocking_recv() {
                if let Err(e) = input.write_all(&job.bytes) {
                    let _ = report.blocking_send(Err(e));
                    break;
                }
                if let Some(seq) = job.seq
                    && report.blocking_send(Ok(seq)).is_err()
                {
                    break;
                }
            }
        });
        Self {
            jobs,
            done,
            writing: false,
            committed: 0,
        }
    }
    fn enqueue(&mut self, bytes: Zeroizing<Vec<u8>>, user: bool) -> Result<()> {
        let seq = if user {
            Some(self.committed.checked_add(1).context("input exhausted")?)
        } else {
            None
        };
        self.jobs
            .try_send(Job { seq, bytes })
            .map_err(|_| anyhow::anyhow!("PTY reply queue full"))?;
        if let Some(n) = seq {
            self.committed = n;
            self.writing = true;
        }
        Ok(())
    }
}
struct Session {
    process: pty::Pty,
    vt: Vt,
    enc: Encoder,
    sink: Sink,
    dirty: bool,
    pacer: pacing::Pacer,
    hold: Option<Instant>,
}
impl Session {
    fn create(command: &[String]) -> Result<Self> {
        let mut process = pty::Pty::new(command)?;
        let sink = Sink::new(&mut process);
        Ok(Self {
            process,
            vt: Vt::new(96, 24)?,
            enc: Encoder::default(),
            sink,
            dirty: true,
            pacer: pacing::Pacer::new(),
            hold: None,
        })
    }
    fn update(&mut self, final_frame: bool, active: &mut Option<Active>) -> Result<()> {
        if self.vt.held()? {
            if !final_frame
                && self.hold.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(1)
            {
                if let Some(s) = active.as_mut().and_then(|a| a.schedule.as_mut()) {
                    s.hold(Instant::now());
                }
                return Ok(());
            }
            self.vt.release()?;
        }
        self.hold = None;
        self.dirty = false;
        let started = active
            .as_ref()
            .and_then(|a| a.timing.as_ref())
            .map(|_| Instant::now());
        let old = self.enc.screen();
        let mut frame = self.vt.feed(old.n + 1, &[])?;
        self.vt.motion(&mut frame, old);
        let changed = old.rows != frame.rows || old.cursor != frame.cursor || old.alt != frame.alt;
        if let Some(a) = active.as_mut() {
            if let Some(s) = &mut a.schedule {
                s.take(Instant::now(), changed);
            }
            if let (Some(t), Some(started)) = (&mut a.timing, started) {
                t.event("grid", started.elapsed().as_micros() as u64);
            }
        }
        if !changed {
            return Ok(());
        }
        let prev = self.enc.replace(frame)?;
        if let Some(a) = active {
            a.publish(&self.enc, Some(&prev))?;
        }
        Ok(())
    }
    // All transports submit to this owner. At most one user write is in
    // flight, and transport changes never replace the PTY or its watermark.
    fn key(&mut self, bytes: Zeroizing<Vec<u8>>) -> Result<Instant> {
        self.sink.enqueue(bytes, true)?;
        let now = Instant::now();
        self.pacer.input(now);
        Ok(now)
    }
    fn resize(&mut self, w: u16, h: u16) -> Result<()> {
        ensure!(
            (1..=512).contains(&w) && (1..=256).contains(&h),
            "invalid size"
        );
        self.vt.resize(w, h)?;
        self.process.master.resize(pty::size(w, h))?;
        self.dirty = true;
        Ok(())
    }
    fn output(
        &mut self,
        data: &[u8],
        active: Option<&mut Active>,
        outstanding: usize,
    ) -> Result<()> {
        let answer = self.vt.write(data);
        if !answer.is_empty() {
            self.sink.enqueue(Zeroizing::new(answer), false)?;
        }
        self.dirty = true;
        if let Some(a) = active {
            if let Some(t) = &mut a.timing {
                t.event("pty", data.len() as u64);
            }
            if let Some(s) = &mut a.schedule {
                s.output(Instant::now(), data.len(), outstanding, a.conn.rtt());
                return Ok(());
            }
        }
        self.pacer.output(Instant::now(), data.len(), outstanding);
        Ok(())
    }
    fn input(&mut self, event: Message, active: &mut Active, queued: bool) -> Result<()> {
        // Display feedback must progress even when the child stops reading.
        // The new owner never inherits these uncommitted keys or resizes.
        if self.sink.writing && matches!(event, Message::Input(..) | Message::Resize(..)) {
            if matches!(event, Message::Resize(..))
                && matches!(active.deferred.back(), Some(Message::Resize(..)))
            {
                active.deferred.pop_back();
            }
            ensure!(active.deferred.len() < 129, "too many deferred inputs");
            if let Some(flow) = &mut active.flow {
                flow.forget_input();
            }
            active.deferred.push_back(event);
            return Ok(());
        }
        match event {
            Message::Input(data, _) => {
                if !queued && let Some(flow) = &mut active.flow {
                    flow.input(&data);
                }
                let now = self.key(data)?;
                if let Some(t) = &mut active.timing {
                    t.event("key", 1);
                }
                if let Some(s) = &mut active.schedule {
                    s.key(now);
                }
            }
            Message::Resize(w, h) => {
                self.resize(w, h)?;
                if let Some(flow) = &mut active.flow {
                    flow.reset();
                }
                if let Some(t) = &mut active.timing {
                    t.event("resize", 1);
                }
                if let Some(s) = &mut active.schedule {
                    s.due = Some(Instant::now());
                }
            }
            other => active.feedback(other, &self.enc)?,
        }
        Ok(())
    }
}

fn admissions(
    ep: &quinn::Endpoint,
    id: Arc<Identity>,
    allowed: Pin,
) -> (Arc<std::sync::Mutex<Gate>>, mpsc::Receiver<Candidate>) {
    let gate = Arc::new(std::sync::Mutex::new(Gate::default()));
    let current = gate.clone();
    let (propose, accepted) = mpsc::channel(8);
    let slots = Arc::new(Semaphore::new(8));
    let listener = ep.clone();
    // Unauthenticated and half-open clients cannot occupy the PTY owner loop.
    tokio::spawn(async move {
        let mut sequence = 0u64;
        while let Some(incoming) = listener.accept().await {
            let Some(admission) = sequence.checked_add(1) else {
                break;
            };
            sequence = admission;
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                incoming.refuse();
                continue;
            };
            let (id, current, propose) = (id.clone(), current.clone(), propose.clone());
            tokio::spawn(async move {
                let _slot = slot;
                if let Ok(Ok(candidate)) =
                    timeout(HANDSHAKE, offer(incoming, admission, &id, allowed, current)).await
                {
                    let _ = propose.try_send(candidate);
                }
            });
        }
    });
    (gate, accepted)
}

pub async fn serve(args: &[String]) -> Result<()> {
    let (addr, pin, ttl, command) = match args {
        [addr, pin, sep, cmd @ ..] if sep == "--" => (addr, pin, 86400u64, cmd),
        [addr, pin, flag, ttl, sep, cmd @ ..] if flag == "--ttl" && sep == "--" => {
            (addr, pin, ttl.parse()?, cmd)
        }
        _ => bail!("serve-session IP:PORT CLIENT_PIN [--ttl SECONDS] -- COMMAND ..."),
    };
    ensure!(
        !command.is_empty() && ttl <= 31_536_000,
        "expected a command and TTL in 0..31536000"
    );
    let allowed: Pin = pin.parse()?;
    let id = Arc::new(Store::load()?.identity()?);
    let ep = id.listen(addr.parse()?)?;
    println!("SERVING {} {}", ep.local_addr()?, id.pin());
    std::io::stdout().flush()?;
    let (gate, mut accepted) = admissions(&ep, id, allowed);
    let first = loop {
        let candidate = accepted.recv().await.context("listener stopped")?;
        if gate.lock().unwrap().commit(candidate.next) {
            break candidate.link;
        }
        candidate.link.c.close(4u32.into(), b"stale epoch");
    };
    let result = drive(
        command,
        ttl,
        first,
        Admissions::Single(&gate, &mut accepted),
    )
    .await;
    ep.close(0u32.into(), b"session closed");
    ep.wait_idle().await;
    result
}

// A pool changes ownership for all slots together. A single-terminal
// connection rotates its own credentials. Both feed the same session loop.
enum Admissions<'a> {
    Single(
        &'a std::sync::Mutex<Gate>,
        &'a mut mpsc::Receiver<Candidate>,
    ),
    Slot(&'a mut tokio::sync::watch::Receiver<pool::Lease>),
}
impl Admissions<'_> {
    fn replaced(&self) -> Result<bool> {
        Ok(match self {
            Self::Single(..) => false,
            Self::Slot(rx) => rx.has_changed()?,
        })
    }
    async fn next(&mut self, latest: u64, expires: Option<Instant>) -> Result<(Channel, u64)> {
        match self {
            Self::Slot(rx) => {
                rx.changed().await?;
                Ok((rx.borrow_and_update().take().context("missing slot")?, 0))
            }
            Self::Single(gate, rx) => loop {
                let next = rx.recv().await.context("listener stopped")?;
                if next.base <= latest
                    && expires.is_none_or(|t| Instant::now() < t)
                    && gate.lock().unwrap().commit(next.next)
                {
                    return Ok((next.link, next.base));
                }
                next.link.c.close(4u32.into(), b"stale epoch");
            },
        }
    }
}

async fn drive(
    command: &[String],
    ttl: u64,
    first: Channel,
    mut source: Admissions<'_>,
) -> Result<()> {
    let mut session = Session::create(command)?;
    let mut active = Some(Active::start(first, 0, 0, ttl as u32)?);
    let pooled = matches!(source, Admissions::Slot(_));
    let mut retain_final = pooled || active.as_ref().is_some_and(|a| a.history);
    let mut expires = None;
    let mut eof = false;
    let mut result = Ok(());
    loop {
        if expires.is_some_and(|t| Instant::now() >= t) {
            break;
        }
        let closing = active
            .as_ref()
            .filter(|_| session.sink.writing)
            .map(|a| a.conn.clone());
        let wake = active.as_ref().and_then(Active::wake);
        let outstanding = active
            .as_ref()
            .and_then(|a| a.flow.as_ref())
            .map_or(0, flow::Tx::outstanding);
        let full = outstanding >= pacing::WINDOW;
        let release = active
            .as_ref()
            .and_then(|a| a.schedule.as_ref())
            .map(|s| s.release().unwrap_or_else(Instant::now));
        if eof && (!session.dirty || !full) {
            if session.dirty {
                session.update(true, &mut active)?;
            }
            if let Some(a) = active.take() {
                if !retain_final {
                    result = a.finish(&session.enc).await;
                    break;
                }
                // EOF can coincide with an outage. A replacement writer must
                // be able to verify the final grid even after the child exits.
                let c = a.conn.clone();
                tokio::select! {
                    biased;
                    _ = c.closed() => {}
                    outcome = a.finish(&session.enc) => match outcome {
                        Err(e) if e.is::<tokio::time::error::Elapsed>() => {}
                        outcome => { result = outcome; break; }
                    }
                }
                expires = (ttl != 0).then(|| Instant::now() + Duration::from_secs(ttl));
                continue;
            }
            if !retain_final {
                break;
            }
        }
        tokio::select! {
         _=async{tokio::time::sleep_until(wake.unwrap()).await},if wake.is_some()=>active.as_mut().unwrap().tick(&session.enc)?,
         _=async{tokio::time::sleep_until(expires.unwrap()).await},if expires.is_some()=>break,
         next=source.next(session.enc.screen().n,expires)=>{
          let (link,base)=next?;
          // No await between retirement and the new input watermark.
          drop(active.take());
          let mut a=Active::start(link,base,session.sink.committed,ttl as u32)?;
          retain_final = pooled || a.history;
          a.publish(&session.enc,None)?;
          active=Some(a);
          expires=None;
         }
         result=session.sink.done.recv(),if !eof=>{
          let n=result.context("PTY writer closed")??;
          session.sink.writing=false;
          if source.replaced()? {continue;}
          if let Some(a)=&mut active{
             if n>a.initial_input{
                if let Some(t)=&mut a.timing {t.event("write",n);}
                a.send(vec![1]);
             }
             while !session.sink.writing && let Some(msg)=a.deferred.pop_front(){
                session.input(msg,a,true)?;
             }
          }
         }
         _=async{closing.as_ref().unwrap().closed().await},if closing.is_some()=>{
          active=None;
          expires=(ttl!=0).then(||Instant::now()+Duration::from_secs(ttl));
         }
         action=async{active.as_mut().unwrap().rx.recv().await},if active.is_some()=>{
          if source.replaced()? {continue;}
          if let Some(action)=action && session.input(action,active.as_mut().unwrap(),false).is_ok(){
             continue;
          }else{
             active=None;
             expires=(ttl!=0).then(||Instant::now()+Duration::from_secs(ttl));
          }
         }
         data=session.process.output.recv(),if !eof=>{
          let Some(data)=data else{eof=true;continue;};
          session.output(&data?,active.as_mut(),outstanding)?;
         }
         _=async{
             if let Some(when)=release {
                 if when>Instant::now(){tokio::time::sleep_until(when).await;}
             }else{session.pacer.wait().await;}
         },if session.dirty && !full=>session.update(false,&mut active)?,
        }
    }
    if expires.is_some() {
        expire_group(&session.process).await;
    }
    result
}

// portable-pty starts the child as a session leader. Never target the
// caller's group. Keep the child unreaped during the TERM grace period.
async fn expire_group(p: &pty::Pty) {
    let Some(pid) = p
        .child
        .process_id()
        .and_then(|n| libc::pid_t::try_from(n).ok())
        .filter(|&n| n > 1)
    else {
        return;
    };
    let fg = p
        .master
        .process_group_leader()
        .filter(|&n| n > 1 && n != pid);
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        // SAFETY: the child is an owned, unreaped session leader. Revalidate
        // membership before signalling either its own or the foreground group.
        unsafe {
            if libc::getsid(pid) != pid || libc::getpgid(pid) != pid || libc::getpgrp() == pid {
                return;
            }
            if let Some(group) = fg
                && libc::getsid(group) == pid
                && libc::getpgid(group) == group
            {
                libc::killpg(group, signal);
            }
            libc::killpg(pid, signal);
        }
        if signal == libc::SIGTERM {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_ack_batch_does_not_extend_the_first_deadline() {
        let mut batch = InputAcks::default();
        let now = Instant::now();
        batch.add(now);
        let deadline = batch.due.unwrap();
        assert!(deadline <= now + Duration::from_millis(8));
        batch.add(now + Duration::from_millis(3));
        assert_eq!(batch.due, Some(deadline));
        assert_eq!(batch.take(), [1, 1]);
        assert_eq!(batch.due, None);
        assert!(batch.take().is_empty());
    }
    #[tokio::test]
    async fn fused_stream_distinguishes_markers_and_counts_only_complete_echoes() -> Result<()> {
        let id = Identity::load(&[17; 64])?;
        let ep = id.listen("127.0.0.1:0".parse()?)?;
        let addr = ep.local_addr()?;
        let dialer = auth::dial(addr, id.pin())?;
        timeout(Duration::from_secs(5), async {
            let (peer, host) = tokio::try_join!(
                async { Ok::<_, anyhow::Error>(dialer.connect(addr, "tern.invalid")?.await?) },
                async { Ok::<_, anyhow::Error>(ep.accept().await.unwrap().await?) }
            )?;
            let (frames, mut incoming) = mpsc::channel(8);
            let (acks, mut written) = mpsc::channel(8);
            let reader = tokio::spawn(client::reliable(peer, frames, V7, 1, Some(acks)));
            let mut stream = host.open_uni().await?;
            let mut data = vec![0x1d, b'X' | 0x80, 1, 2, 3, 4, 0x1c];
            let explicit = retern::expand_echo(130, b'Y')?;
            data.extend_from_slice(&explicit);
            data.extend_from_slice(&[b'z', 0x1c, 1]);
            stream.write_all(&data).await?;
            let mut marked = vec![0x5d, 1, 2, 3, 4];
            marked.extend(retern::expand_echo(1, b'X')?);
            assert_eq!(incoming.recv().await, Some(marked));
            assert_eq!(incoming.recv().await, Some(explicit));
            assert_eq!(incoming.recv().await, Some(retern::expand_echo(131, b'z')?));
            assert!(
                reader
                    .await?
                    .unwrap_err()
                    .to_string()
                    .contains("expected explicit echo")
            );
            assert_eq!(written.recv().await, Some(()));
            assert_eq!(written.recv().await, None);
            assert!(incoming.recv().await.is_none());
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }
    #[tokio::test]
    async fn mismatched_receipt_fails_the_owner_and_closes_the_peer() -> Result<()> {
        let id = Identity::load(&[17; 64])?;
        let ep = id.listen("127.0.0.1:0".parse()?)?;
        let addr = ep.local_addr()?;
        let client = auth::dial(addr, id.pin())?;
        let peer = async {
            let c = client.connect(addr, "tern.invalid")?.await?;
            let (mut tx, mut rx) = c.open_bi().await?;
            tx.write_all(&[42]).await?;
            let mut bytes = [0; 15];
            rx.read_exact(&mut bytes).await?;
            ensure!(
                bytes[9..13] == 86400u32.to_be_bytes() && &bytes[13..] == b"FV",
                "incorrect drain sequence"
            );
            tx.write_all(&[4; 33]).await?;
            let err = c.closed().await;
            ensure!(
                matches!(err,quinn::ConnectionError::ApplicationClosed(ref e) if e.error_code.into_inner()==5),
                "expected verification failure"
            );
            Ok::<_, anyhow::Error>(())
        };
        let host = async {
            let c = ep.accept().await.unwrap().await?;
            let (tx, mut rx) = c.accept_bi().await?;
            rx.read_exact(&mut [0]).await?;
            let active = Active::start(Channel { c, tx, rx }, 0, 0, 86400)?;
            let err = active.finish(&Encoder::default()).await.unwrap_err();
            ensure!(err.to_string().contains("transcript"), "wrong error");
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(6), async {
            tokio::try_join!(host, peer)
        })
        .await??;
        Ok(())
    }
}
#[test]
fn echo_ack_is_a_count_not_an_input_reference() {
    let mut acks = InputAcks::default();
    for ch in 32..=126 {
        let mut ordinary = vec![ch];
        acks.pack_echo(&mut ordinary);
        assert_eq!(ordinary, [ch]);
        acks.add(Instant::now());
        let mut fused = vec![ch];
        acks.pack_echo(&mut fused);
        assert_eq!(fused, [ch | 0x80]);
        assert_eq!(acks.count, 0);
        assert!(acks.due.is_none());
    }
    let mut long = retern::expand_echo(131, b'q').unwrap();
    let orig = long.clone();
    acks.add(Instant::now());
    acks.pack_echo(&mut long);
    assert_eq!(long[0], 0x1c);
    assert_eq!(&long[1..], orig);
    assert_eq!(acks.take(), [1]);
    for _ in 0..3 {
        acks.add(Instant::now());
    }
    acks.pack_echo(&mut vec![b'Z']);
    assert_eq!(acks.take(), [1, 1]);
}
