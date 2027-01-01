mod audit;
mod client;
mod config;
mod guard;
mod link;
mod pacing;
mod predict;
mod pty;
mod relay;
mod sender;
mod session;
mod shared;
mod tty;
use anyhow::{Context, Result, bail, ensure};
use link::Version::{self, *};
use retern::{Encoder, Screen, Vt};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Write, time::Duration};
use tokio::{
    sync::mpsc,
    time::{Instant, interval},
};

/// V3 reuses a row digest only while its immutable cell allocation is shared.
#[derive(Default)]
struct GridDigest {
    rows: Vec<(std::sync::Arc<[retern::Cell]>, [u8; 32])>,
}
fn hash_cells(h: &mut Sha256, row: &retern::Row) {
    h.update((row.cells.len() as u16).to_be_bytes());
    for c in row.cells.iter() {
        h.update(c.wire_style().to_be_bytes());
        if let Some(rgb) = c.line_color {
            h.update(rgb);
        }
        h.update([c.width, c.text.len() as u8]);
        h.update(c.text.as_bytes())
    }
}
impl GridDigest {
    fn digest(&mut self, s: &Screen, v3: bool) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(s.n.to_be_bytes());
        h.update(s.cursor.0.to_be_bytes());
        h.update(s.cursor.1.to_be_bytes());
        h.update([s.cursor.2 as u8, s.alt as u8]);
        h.update((s.rows.len() as u16).to_be_bytes());
        self.rows.truncate(s.rows.len());
        for (i, row) in s.rows.iter().enumerate() {
            h.update(row.id.to_be_bytes());
            if !v3 {
                hash_cells(&mut h, row);
                continue;
            }
            if !self
                .rows
                .get(i)
                .is_some_and(|r| std::sync::Arc::ptr_eq(&row.cells, &r.0))
            {
                let mut cells = Sha256::new();
                hash_cells(&mut cells, row);
                let entry = (row.cells.clone(), cells.finalize().into());
                if i < self.rows.len() {
                    self.rows[i] = entry;
                } else {
                    self.rows.push(entry);
                }
            }
            h.update(self.rows[i].1);
        }
        h.finalize().into()
    }
}
// Exact byte strings, not key interpretations. Unmatched chunks round-trip verbatim.
const KEYS: [&[u8]; 12] = [
    b"\r", b"\n", b"\x7f", b"\x08", b"\x1b", b"\t", b"\x03", b"\x04", b"\x1b[A", b"\x1b[B",
    b"\x1b[C", b"\x1b[D",
];
enum Message {
    Ack(u64),
    Reject(u64),
    Verify([u8; 32]),
    Input(zeroize::Zeroizing<Vec<u8>>, usize),
    Resize(u16, u16),
}
async fn read_control(
    mut rx: quinn::RecvStream,
    tx: mpsc::Sender<Message>,
    version: Version,
    session_base: Option<u64>,
) -> Result<()> {
    let v3 = version.modern();
    let mut acknowledged = session_base.unwrap_or(0);
    loop {
        let mut tag = [0];
        rx.read_exact(&mut tag).await?;
        let msg = match tag[0] {
            0xa0..=0xfe if v3 => {
                acknowledged = acknowledged.checked_add(1).context("ack overflow")?;
                if tx.send(Message::Ack(acknowledged)).await.is_err() {
                    return Ok(());
                }
                Message::Input(zeroize::Zeroizing::new(vec![tag[0] & 0x7f]), 1)
            }
            32..=126 if v3 => Message::Input(zeroize::Zeroizing::new(tag.to_vec()), 1),
            0x05..=0x10 if version.conditional() => Message::Input(
                zeroize::Zeroizing::new(KEYS[usize::from(tag[0] - 5)].to_vec()),
                1,
            ),
            0x11..=0x1f if version.conditional() => {
                let len = usize::from(tag[0] - 0x10);
                let mut data = zeroize::Zeroizing::new(vec![0; len]);
                rx.read_exact(&mut data).await?;
                Message::Input(data, 1 + len)
            }
            0x80..=0xff if !v3 || tag[0] < 0xa0 => {
                acknowledged = acknowledged
                    .checked_add(u64::from(tag[0] - 127))
                    .context("ack overflow")?;
                Message::Ack(acknowledged)
            }
            0 if version.guarded() => {
                let mut n = [0; 8];
                rx.read_exact(&mut n).await?;
                Message::Reject(u64::from_be_bytes(n))
            }
            1 => {
                let mut n = [0; 8];
                rx.read_exact(&mut n).await?;
                acknowledged = u64::from_be_bytes(n);
                Message::Ack(acknowledged)
            }
            4 => {
                let mut hash = [0; 32];
                rx.read_exact(&mut hash).await?;
                Message::Verify(hash)
            }
            2 => {
                let mut sz = [0; 2];
                rx.read_exact(&mut sz).await?;
                let len = u16::from_be_bytes(sz) as usize;
                ensure!(
                    session_base.is_none() || (1..=4096).contains(&len),
                    "input length"
                );
                let mut data = zeroize::Zeroizing::new(vec![0; len]);
                rx.read_exact(&mut data).await?;
                Message::Input(data, 3 + usize::from(u16::from_be_bytes(sz)))
            }
            3 => {
                let mut b = [0; 4];
                rx.read_exact(&mut b).await?;
                Message::Resize(
                    u16::from_be_bytes([b[0], b[1]]),
                    u16::from_be_bytes([b[2], b[3]]),
                )
            }
            _ => bail!("unknown control"),
        };
        if tx.send(msg).await.is_err() {
            return Ok(());
        }
    }
}
#[derive(Default)]
struct Stats {
    lane: Option<quinn::SendStream>,
    bytes: usize,
    v4: bool,
    guarded: bool,
    adaptive: bool,
    width_counts: [usize; 5],
    fixed_cost: usize,
    checkpoint_bytes: usize,
    v3_reference: usize,
    blank_maps: usize,
    residuals: usize,
    implicit: usize,
    input_wire: usize,
    input_reference: usize,
    datagrams: usize,
    streams: usize,
    anchor: u64,
    snapshots: usize,
    repairs: usize,
    moved: usize,
    prefix_bytes: usize,
    last_echo: bool,
    flushed: bool,
    verified: usize,
    pty_bytes: usize,
    encode_us: Vec<u128>,
    ack_ms: Vec<u128>,
    input: usize,
}
/// Bounded samples for arbitrarily long interactive sessions.
fn sample(values: &mut Vec<u128>, index: usize, value: u128) {
    const CAP: usize = 8192;
    if values.len() < CAP {
        values.push(value)
    } else {
        values[index % CAP] = value
    }
}
impl Stats {
    async fn send(
        &mut self,
        c: &quinn::Connection,
        plan: sender::Plan,
        digest: &[u8; 32],
        inline: Option<(&mut quinn::SendStream, u8)>,
    ) -> Result<()> {
        let reference = plan.reference();
        let strong = plan.strong();
        let sender::Plan {
            body: mut packet,
            delivery,
            target,
            snapshot,
            echo,
            repair,
            reference_bytes,
            residual,
            blank_map,
            ..
        } = plan;
        self.last_echo = echo;
        self.v3_reference += reference_bytes;
        self.blank_maps += usize::from(blank_map);
        self.implicit += usize::from(echo && packet.len() == 1);
        self.residuals += usize::from(residual);
        let fixed = snapshot || target.is_multiple_of(16);
        let checkpoint = if self.adaptive {
            strong
        } else {
            self.guarded && fixed && !reference
        };
        if self.adaptive {
            let width = if strong {
                4
            } else if reference {
                guard::width(packet[0])
            } else {
                0
            };
            self.width_counts[width] += 1;
            self.fixed_cost += if reference {
                shared::guard_len(packet[0], target)
            } else if fixed {
                4 + usize::from(delivery == sender::Delivery::Datagram)
            } else {
                0
            };
        }
        if checkpoint && delivery == sender::Delivery::Datagram {
            let mut tagged = vec![0x5d];
            tagged.extend_from_slice(&digest[..4]);
            tagged.extend_from_slice(&packet);
            packet = tagged;
            self.checkpoint_bytes += 5;
        }
        self.bytes += packet.len();
        self.snapshots += snapshot as usize;
        if delivery == sender::Delivery::Datagram {
            if let Some((stream, tag)) = inline {
                ensure!(
                    packet.len() == usize::from(tag & 0x7f),
                    "inline size changed"
                );
                let mut buf = [0u8; 64];
                buf[0] = tag;
                buf[1..=packet.len()].copy_from_slice(&packet);
                stream.write_all(&buf[..=packet.len()]).await?;
                self.prefix_bytes += 1;
            } else {
                c.send_datagram(packet.into())?;
                self.datagrams += 1;
            }
        } else {
            if let Some(stream) = &mut self.lane {
                // One ordered anchor stream. Compact echoes are self-delimiting.
                let mark = self.adaptive && checkpoint && !snapshot;
                if mark {
                    self.checkpoint_bytes += 1;
                    self.bytes += 1;
                }
                if !echo {
                    self.prefix_bytes += 4;
                    let mut head = [0x1d; 5];
                    head[1..].copy_from_slice(&(packet.len() as u32).to_be_bytes());
                    stream.write_all(&head[usize::from(!mark)..]).await?;
                } else if mark {
                    packet.insert(0, 0x1d);
                }
                if checkpoint {
                    packet.extend_from_slice(&digest[..4]);
                    self.checkpoint_bytes += 4;
                    self.bytes += 4;
                }
                stream.write_all(&packet).await?;
            } else {
                let mut stream = c.open_uni().await?;
                stream.write_all(&packet).await?;
                stream.finish()?;
            }
            self.anchor = target;
            self.streams += 1;
            self.repairs += repair as usize;
        }
        Ok(())
    }
}
async fn serve(addr: &str, command: &[String], version: Version) -> Result<()> {
    let v3 = version.modern();
    let (ep, c, mut tx, rx) = link::listen(addr.parse()?, version).await?;
    let (ctrl, mut events) = mpsc::channel(64);
    let reader = tokio::spawn(read_control(rx, ctrl, version, None));
    let fixture = command.is_empty();
    let mut process = pty::Pty::new(command)?;
    let mut vt = Vt::new(96, 24)?;
    let mut enc = Encoder::default();
    let mut pacer = pacing::Pacer::new();
    let mut transcript = Sha256::new();
    let mut grid = GridDigest::default();
    let mut ack = 0;
    let mut peak_pending = 0;
    let mut pending: BTreeMap<u64, ([u8; 32], Instant, bool)> = BTreeMap::new();
    let mut policy = (version == V7).then(guard::Policy::default);
    let mut stats = Stats {
        v4: version.conditional(),
        guarded: version.guarded(),
        adaptive: version == V7,
        ..Stats::default()
    };
    if v3 {
        stats.lane = Some(c.open_uni().await?);
    }
    let mut dirty = !fixture;
    let mut eof = false;
    let mut last_progress = Instant::now();
    let mut timer =
        (version == V7 && !fixture && crate::config::var("EARLY_REPAIR").is_ok_and(|v| v == "1"))
            .then(pacing::RepairTimer::default);
    let mut shortened = 0u64;
    let mut repair_us = 0u128;
    let mut hold = None;
    let mut first = None;
    let mut key_at = None;
    let mut pty_at = None;
    let trace = crate::config::var_os("TRACE").is_some();
    let mut templates = version.templates().then(sender::Templates::default);
    let mut context = version.guarded().then(|| shared::Shared::new(true));
    let mut last_reset = 0;
    let mut audit =
        (version == V4 && crate::config::var_os("AUDIT").is_some()).then(audit::Audit::default);
    let mut reads = Vec::new();
    loop {
        let n = enc.screen().n;
        if eof && !dirty && ack == n {
            break;
        }
        // The final reliable echo may intentionally have no standalone app ACK.
        // Request settlement only at EOF. F and the anchor can arrive in either order.
        if eof && !dirty && stats.last_echo && !stats.flushed {
            tx.write_all(b"F").await?;
            stats.flushed = true;
        }
        // A lost terminal datagram needs application repair. Reliable anchors
        // already have QUIC loss recovery and never need a duplicate snapshot.
        let usual = if v3 && !fixture {
            c.rtt() * 2 + Duration::from_millis(50)
        } else {
            (c.rtt() * 3).max(Duration::from_millis(300))
        };
        let isolated = n == ack + 1 && n > stats.anchor;
        let repair_after = if isolated && let Some(t) = &timer {
            t.delay(Instant::now(), c.rtt())
        } else {
            usual
        };
        let wake = context.as_ref().and_then(shared::Shared::deadline);
        tokio::select! {
            _ = async {tokio::time::sleep_until(wake.unwrap()).await}, if wake.is_some()=> {
                if context.as_mut().unwrap().expire(Instant::now()){
                    templates.as_mut().unwrap().cache=Default::default();
                }
            }
            message = events.recv() => match message.context("peer disconnected")? {
                Message::Ack(k) => {
                    ensure!(k > ack, "non-monotone ACK");
                    let &(expected, when, strong) = pending.get(&k).context("unsent state")?;
                    transcript.update(expected);
                    sample(&mut stats.ack_ms,stats.verified,when.elapsed().as_millis());
                    if let Some(p)=&mut policy {p.ack(k,strong,when);}
                    if isolated && k==n && let Some(t)=&mut timer {
                        t.sample(Instant::now(),c.rtt(),when.elapsed());
                    }
                    ack = k;
                    if let Some(a)=&mut audit {a.ack(k);}
                    if let Some(c)=&mut templates {c.cache.ack(k);}
                    stats.verified += 1;
                    pending.retain(|&j, _| j > k);
                    last_progress = Instant::now();
                }
                Message::Reject(k) => {
                    ensure!(version.guarded() && k>0 && k<=n,"invalid rejected state");
                    if k>ack && k>last_reset {
                        if let Some(t)=&mut timer {t.reset();}
                        if let Some(p)=&mut policy {p.reset(n);}
                        let cxt=context.as_mut().unwrap();
                        cxt.reset();
                        let t=templates.as_mut().unwrap();
                        t.cache=Default::default();
                        t.resets+=1;
                        // Only one reset per unresolved interval. Its full snapshot
                        // must not assume the rejected predecessor or its encoding.
                        let snapshot=sender::plan(&enc,None,version,0,0,0)?;
                        ensure!(snapshot.snapshot,"reset is not self-contained");
                        stats.send(&c,snapshot,&pending[&n].0,None).await?;
                        last_reset=n;
                        last_progress=Instant::now();
                    }
                }
                Message::Input(bytes,wire) => {
                    stats.input_wire+=wire;
                    stats.input_reference+=if matches!(bytes.as_slice(),[32..=126]){1}else{bytes.len()+3};
                    ensure!(!fixture, "fixture input");
                    if !eof {
                        if trace {key_at = Some(Instant::now()); pty_at = None;}
                        if let Some(a)=&mut audit {a.input(&bytes);}
                        if let Some(ctx)=&mut context {
                            if ack==n {ctx.input(ack,&bytes,Instant::now());}
                            else {ctx.forget_input();}
                        }
                        process.input.write_all(&bytes)?;
                        stats.input += bytes.len();
                        pacer.input(Instant::now());
                    }
                }
                Message::Resize(w,h) => {
                    if let Some(t)=&mut timer {t.reset();}
                    ensure!(!fixture, "fixture size");
                    if let Some(ctx)=&mut context {ctx.reset();templates.as_mut().unwrap().cache=Default::default();}
                    if let Some(p)=&mut policy {p.reset(n);}
                    vt.resize(w,h)?;
                    process.master.resize(pty::size(w,h))?;
                    dirty = true;
                }
                Message::Verify(_) => bail!("premature verification"),
            },
            data = process.output.recv(), if !fixture && !eof => {
                if let Some(data) = data {
                    let data = data?;
                    stats.pty_bytes += data.len();
                    if trace {
                        pty_at.get_or_insert_with(Instant::now);
                        if reads.len()<32 { reads.push(data.len()); }
                    }
                    let answer = vt.write(&data);
                    // The sampling branch is suspended at the window limit.
                    // Time spent in synchronized output still counts toward
                    // its watchdog, even while feedback is unavailable.
                    if pending.len()==pacing::WINDOW || hold.is_some() {
                        if vt.held()? {
                            hold.get_or_insert_with(Instant::now);
                        } else {
                            hold=None;
                        }
                    }
                    if !answer.is_empty() { process.input.write_all(&answer)?; }
                    dirty = true;
                    pacer.output(Instant::now(),data.len(),pending.len());
                } else {
                    eof = true;
                }
            }
            // A busy PTY can repeatedly produce the same frame or hold a
            // synchronized write. Neither should starve the repair deadline.
            _ = tokio::time::sleep_until(last_progress + repair_after), if n > ack.max(stats.anchor) => {
                if let Some(p)=&mut policy {p.reset(n);}
                if let Some(t)=&mut timer {
                    shortened+=u64::from(repair_after<usual);
                    repair_us=last_progress.elapsed().as_micros();
                    t.reset();
                }
                let repair=sender::plan(&enc,None,version,ack,stats.anchor,0)?;
                if let Some(a)=&mut audit {a.repair(n);}
                if let Some(ctx)=&mut context {ctx.reset();templates.as_mut().unwrap().cache=Default::default();}
                if let Some(c)=&mut templates {c.cache.invalidate(n);}
                stats.send(&c,repair,&pending[&n].0,None).await?;
                last_progress = Instant::now();
            }
            // While the receiver is behind, update the live VT without
            // issuing obsolete states. ACK and repair branches stay enabled.
            _ = pacer.wait(), if pending.len()<pacing::WINDOW && (dirty || (fixture && !eof)) => {
                if fixture && !eof && (n == 0 || ack > 0) {
                    match process.output.try_recv() {
                        Ok(buf) => {
                            let buf = buf?;
                            stats.pty_bytes += buf.len();
                            vt.write(&buf);
                            dirty = true;
                        }
                        Err(mpsc::error::TryRecvError::Disconnected) => eof = true,
                        Err(mpsc::error::TryRecvError::Empty) => (),
                    }
                }
                if dirty && vt.held()? {
                    if !eof && hold.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(1) {
                        continue;
                    }
                    vt.release()?;
                }
                hold = None;
                if dirty {
                    let mut s = vt.feed(n+1, &[])?;
                    if v3 {stats.moved+=vt.motion(&mut s,enc.screen());}
                    dirty = false;
                    let prev = enc.screen();
                    if !fixture && s.rows == prev.rows && s.alt == prev.alt && s.cursor == prev.cursor {
                        continue;
                    }
                    let hash = grid.digest(&s,v3);
                    let t = Instant::now();
                    let previous=enc.replace(s)?;
                    let mut mtu=c.max_datagram_size().unwrap_or(0);
                    let mode=policy.as_mut().map_or(guard::Mode::Fixed,|p|p.next(n+1,t));
                    if mode==guard::Mode::Due || (version==V6 && (n+1).is_multiple_of(16)) {mtu=mtu.saturating_sub(5);}
                    let mut delta=sender::plan(&enc,Some(&previous),version,ack,stats.anchor,mtu)?;
                    delta.mode=mode;
                    if let Some(a)=&mut audit {a.frame(&previous,enc.screen(),&grid,&delta)?;}
                    if let Some(c)=&mut templates {c.select(&mut delta,context.as_mut(),&hash,&previous,enc.screen())?;}
                    if let Some(ctx)=&mut context {ctx.forget_input();}
                    sample(&mut stats.encode_us,n as usize,t.elapsed().as_micros());
                    first.get_or_insert(t);
                    if n == ack { last_progress = t; }
                    pending.insert(n+1, (hash, t, delta.strong()));
                    peak_pending=peak_pending.max(pending.len());
                    stats.send(&c, delta,&hash,None).await?;
                    if let (Some(key), Some(out))=(key_at.take(),pty_at.take()) {
                        eprintln!("server state={} pty_us={} submit_us={}",n+1,out.saturating_duration_since(key).as_micros(),key.elapsed().as_micros());
                    }
                    if trace {
                        eprintln!("frame={} chunk_lengths={:?}",n+1,reads);
                        reads.clear();
                    }
                }
            }
        }
    }
    ensure!(!fixture || ack == pty::COUNT, "incomplete fixture");
    let status = process.child.wait()?;
    ensure!(status.success(), "PTY exit {status:?}");
    stats.encode_us.sort_unstable();
    stats.ack_ms.sort_unstable();
    ensure!(stats.verified > 0, "no frames");
    let elapsed = first.unwrap().elapsed().as_millis();
    // One receipt covers every displayed state, without a 32-byte hash on every keystroke.
    tx.write_all(b"V").await?;
    let expected: [u8; 32] = transcript.finalize().into();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Verify(got) = events.recv().await.context("no receipt")? {
                ensure!(got == expected, "state transcript mismatch");
                return Ok::<(), anyhow::Error>(());
            }
        }
    })
    .await??;
    let q = c.stats();
    if let Some(a) = audit {
        a.report();
    }
    if let Some(c) = templates {
        c.report();
        if let Some(ctx) = &context {
            c.report_shared(ctx);
        }
    }
    if link::quick_ack(version) {
        println!("quick_ack=1");
    }
    if timer.is_some() {
        println!("early_repairs={shortened} last_repair_us={repair_us}");
    }
    if let Some(p) = policy {
        println!("max_weak={} ack_gaps={}", p.max_weak, p.gaps);
        let w = stats.width_counts;
        println!(
            "check0={} check1={} check2={} check4={} fixed_cost={}",
            w[0], w[1], w[2], w[4], stats.fixed_cost
        );
    }
    if stats.guarded {
        println!("checkpoint_bytes={}", stats.checkpoint_bytes);
    }
    if stats.v4 {
        println!(
            "v3_reference={} blank_maps={} residuals={} implicit={} input_wire={} input_reference={}",
            stats.v3_reference,
            stats.blank_maps,
            stats.residuals,
            stats.implicit,
            stats.input_wire,
            stats.input_reference
        );
    }
    println!(
        "udp_tx={} udp_rx={} packets_tx={} packets_rx={}",
        q.udp_tx.bytes, q.udp_rx.bytes, q.udp_tx.datagrams, q.udp_rx.datagrams
    );
    println!(
        "server frames={ack} verified={} input={} pty={} state_bytes={} datagrams={} reliable_frames={} streams={} moved_rows={} prefix_bytes={} flushes={} snapshots={} repairs={} encode_p50_us={} encode_p95_us={} ack_p95_ms={} elapsed_ms={elapsed} rtt_us={} peak_pending={peak_pending} final=ok",
        stats.verified,
        stats.input,
        stats.pty_bytes,
        stats.bytes,
        stats.datagrams,
        stats.streams,
        if v3 { 1 } else { stats.streams },
        stats.moved,
        stats.prefix_bytes,
        stats.flushed as u8,
        stats.snapshots,
        stats.repairs,
        stats.encode_us[stats.encode_us.len() / 2],
        stats.encode_us[stats.encode_us.len() * 95 / 100],
        stats.ack_ms[stats.ack_ms.len() * 95 / 100],
        c.rtt().as_micros()
    );
    tx.write_all(b"OK").await?;
    tx.finish()?;
    tokio::time::timeout(Duration::from_secs(5), tx.stopped()).await??;
    if let Some(stream) = &mut stats.lane {
        stream.finish()?;
    }
    reader.abort();
    c.close(0u32.into(), b"done");
    ep.wait_idle().await;
    Ok(())
}
const CLIENT_HELP: &str = "ReTern (归燕) — A Resumable Remote Terminal Protocol

Usage:
  retern new NAME [-d] [--listen IP:PORT] [-- COMMAND ...]
  retern ls | status [HOST:]NAME | stop NAME
  retern [attach] [HOST:]NAME [--readonly] [--watch]
  retern takeover NAME|HOST:NAME [--watch]
  retern share NAME IP:PORT | unshare NAME
  retern grant NAME CLIENT_PIN read|control
  retern revoke NAME CLIENT_PIN | devices NAME
  retern peer add HOST ADDRESS:PORT SERVER_PIN | peer remove HOST
  retern identity
  Ctrl+] detaches. Share multiple sessions on the same UDP address to reuse a connection.

Compatibility:
  retern open NAME IP:PORT SERVER_PIN
  retern open-pool NAME IP:PORT SERVER_PIN
  retern resume|resume-pool NAME
  retern join NAME [--predict|--predict-fast]
  retern status|watch|migrate|forget NAME

Use reternd on the server. The serve-session and serve-pool subcommands
remain available for existing scripts. Set RETERN_HOME to an absolute
directory to override the private identity and session store.

Lab:
  retern serve|host|host4|host5|host6|host7 IP:0 [-- COMMAND ...]
  retern attach [--predict|--predict-fast]
  retern relay NAME
  retern check [clean|loss|burst] [vim]";

const DAEMON_HELP: &str = "ReTern (归燕) — Remote terminal server

Usage:
  reternd identity
  reternd workspace NAME [--listen IP:PORT] [-- COMMAND ...]
  reternd IP:PORT CLIENT_PIN [--ttl SECONDS] -- COMMAND ...
  reternd pool IP:PORT CLIENT_PIN COUNT [--ttl SECONDS] -- COMMAND ...

Verify the client fingerprint before granting access.
Named sessions last until stopped. Legacy sessions default to 86400 seconds. Use --ttl 0 to disable expiry.";

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let a: Vec<_> = std::env::args().skip(1).collect();
    let daemon = env!("CARGO_BIN_NAME") == "reternd";
    let usage = if daemon { DAEMON_HELP } else { CLIENT_HELP };
    let command = a.first().map(String::as_str);
    match command {
        Some("-V" | "--version") if a.len() == 1 => {
            println!(
                "ReTern {} ({})",
                env!("CARGO_PKG_VERSION"),
                env!("CARGO_BIN_NAME")
            );
            return Ok(());
        }
        Some("-h" | "--help" | "help") if a.len() == 1 => {
            println!("{usage}");
            return Ok(());
        }
        Some("identity") if a.len() == 1 => return session::identity(),
        _ => {}
    }
    if command == Some("__broker") && a.len() == 1 {
        return session::share::network().await;
    }
    if daemon {
        return match command {
            Some("workspace") => session::share::host(&a[1..], false).await,
            Some("pool" | "serve-pool") => session::pool::serve(&a[1..]).await,
            Some("serve-session") => session::serve(&a[1..]).await,
            Some(addr) if addr.parse::<std::net::SocketAddr>().is_ok() => session::serve(&a).await,
            _ => bail!("{DAEMON_HELP}"),
        };
    }
    match command {
        Some("status") if a.get(1).is_some_and(|s| s.contains(':')) => {
            session::share::command(&a[0], &a[1..]).await
        }
        Some("__workspace") => session::share::host(&a[1..], true).await,
        Some(
            "new" | "ls" | "stop" | "share" | "unshare" | "grant" | "revoke" | "devices" | "peer"
            | "takeover",
        ) => session::share::command(&a[0], &a[1..]).await,
        Some("attach") if a.get(1).is_some_and(|name| !name.starts_with('-')) => {
            session::share::command(&a[0], &a[1..]).await
        }
        Some("serve-pool") => session::pool::serve(&a[1..]).await,
        Some("open-pool") if a.len() == 4 => {
            session::pool::run(&a[1], Some((a[2].parse()?, a[3].parse()?))).await
        }
        Some("resume-pool") if a.len() == 2 => session::pool::run(&a[1], None).await,
        Some("serve-session") => session::serve(&a[1..]).await,
        Some("open") if a.len() == 4 => {
            session::run(&a[1], Some((a[2].parse()?, a[3].parse()?))).await
        }
        Some("resume") if a.len() == 2 => session::run(&a[1], None).await,
        Some("forget") if a.len() == 2 => session::forget(&a[1]),
        Some("fixture") => pty::fixture(),
        Some("serve" | "host" | "host4" | "host5" | "host6" | "host7")
            if a.len() == 2 || (a.len() >= 4 && a[2] == "--") =>
        {
            serve(
                &a[1],
                a.get(3..).unwrap_or_default(),
                match a[0].as_str() {
                    "host6" => V6,
                    "host7" => V7,
                    "host5" => V5,
                    "host4" => V4,
                    "host" => V3,
                    _ => V2,
                },
            )
            .await
        }
        Some("observe") if a.len() == 1 => client::observe(96, 24),
        Some("observe") if a.len() == 3 => client::observe(a[1].parse()?, a[2].parse()?),
        Some("raw") if a.len() > 1 => pty::raw(&a[1..]).await,
        Some("join" | "watch" | "migrate" | "status") if a.len() == 2 => {
            relay::frontend(&a[0], &a[1], None).await
        }
        Some("join") if a.len() == 3 => {
            relay::frontend("join", &a[1], predict::Mode::parse(a.get(2))?).await
        }
        Some("relay") if a.len() == 2 => {
            let mut ticket = String::new();
            std::io::stdin().read_line(&mut ticket)?;
            client::run(&ticket, "clean", false, "relay", Some(&a[1]), None).await
        }
        Some("attach") if a.len() <= 2 => {
            let mode = predict::Mode::parse(a.get(1))?;
            let mut ticket = String::new();
            std::io::stdin().read_line(&mut ticket)?;
            client::run(&ticket, "clean", false, "attach", None, mode).await
        }
        Some("check" | "probe") => {
            let mut ticket = String::new();
            std::io::stdin().read_line(&mut ticket)?;
            client::run(
                &ticket,
                a.get(1).map_or("clean", String::as_str),
                a.get(2).is_some_and(|x| x == "vim"),
                &a[0],
                None,
                None,
            )
            .await
        }
        Some(name)
            if !name.starts_with('-')
                && a[1..]
                    .iter()
                    .all(|x| matches!(x.as_str(), "--readonly" | "--watch")) =>
        {
            session::share::command("attach", &a).await
        }
        _ => bail!("{CLIENT_HELP}"),
    }
}
