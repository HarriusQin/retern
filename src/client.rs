use super::*;
use quinn::Connection;
use std::io::{IsTerminal, Read};
use tokio::time::sleep;

fn frame_text(view: &Screen) -> String {
    let mut text =
        String::with_capacity(view.rows.len() * view.rows.first().map_or(0, |r| r.cells.len() + 1));
    for (i, row) in view.rows.iter().enumerate() {
        if i != 0 {
            text.push('\n');
        }
        let start = text.len();
        for cell in row.cells.iter() {
            text.push_str(&cell.text);
        }
        text.truncate(start + text[start..].trim_end().len());
    }
    text
}
pub fn report(view: &Screen) {
    let text = frame_text(view);
    println!("FRAME {} {}", view.n, link::hex(text.as_bytes()));
}
/// Same local Ghostty rendering and observation boundary for the SSH control.
pub fn observe(cols: u16, rows: u16) -> Result<()> {
    let mut vt = Vt::new(cols, rows)?;
    let mut buf = [0; 16384];
    let mut n = 0;
    loop {
        let len = std::io::stdin().read(&mut buf)?;
        if len == 0 {
            break;
        }
        let reply = vt.write(&buf[..len]);
        if !reply.is_empty() {
            println!("REPLY {}", link::hex(&reply));
        }
        if !vt.held()? {
            n += 1;
            report(&vt.feed(n, &[])?);
        }
    }
    Ok(())
}
fn profile_target(data: &[u8]) -> Option<u64> {
    let body = if data.first() == Some(&0x5d) {
        data.get(5..)?
    } else {
        data
    };
    retern::template::known_header(&retern::unpack(body).ok()?)
        .ok()
        .map(|p| p.0)
}
pub(crate) async fn datagrams(c: Connection, tx: mpsc::Sender<Vec<u8>>, profile: String) {
    let mut i = 0;
    while let Ok(data) = c.read_datagram().await {
        i += 1;
        let n = if profile == "clean" {
            None
        } else {
            profile_target(&data)
        };
        if profile != "clean"
            && (n == Some(pty::COUNT)
                || (profile == "loss" && i % 10 < 3)
                || (profile == "burst" && i % 20 < 14))
        {
            continue;
        }
        let tx = tx.clone();
        if profile == "clean" {
            if tx.send(data.to_vec()).await.is_err() {
                break;
            }
        } else {
            tokio::spawn(async move {
                sleep(Duration::from_millis(if i % 5 == 0 { 155 } else { 100 })).await;
                let _ = tx.send(data.to_vec()).await;
                if i % 7 == 0 {
                    let _ = tx.send(data.to_vec()).await;
                }
            });
        }
    }
}
pub(crate) async fn reliable(
    c: Connection,
    tx: mpsc::Sender<Vec<u8>>,
    version: Version,
    mut anchor: u64,
    fused: Option<mpsc::Sender<()>>,
) -> Result<()> {
    if version.modern() {
        let mut stream = c.accept_uni().await?;
        loop {
            let mut head = [0; 4];
            stream.read_exact(&mut head[..1]).await?;
            let marked = version == V7 && head[0] == 0x1d;
            if marked {
                stream.read_exact(&mut head[..1]).await?;
            }
            let combined = fused.is_some() && matches!(head[0], 0xa0..=0xfe);
            if combined {
                head[0] &= 0x7f;
            } else if fused.is_some() && head[0] == 0x1c {
                stream.read_exact(&mut head[..1]).await?;
                ensure!(matches!(head[0], 0xa0..=0xfe), "expected explicit echo");
            }
            let mut packet = if version.conditional() && matches!(head[0], 32..=126) {
                retern::expand_echo(anchor, head[0])?
            } else if matches!(head[0], 0xa0..=0xfe) {
                let mut buf = head[..1].to_vec();
                while buf.last().unwrap() & 0x80 != 0 {
                    ensure!(buf.len() < 11, "oversize echo");
                    stream.read_exact(&mut head[..1]).await?;
                    buf.push(head[0]);
                }
                buf
            } else {
                stream.read_exact(&mut head[1..]).await?;
                let n = u32::from_be_bytes(head) as usize;
                ensure!((1..=retern::LIMIT).contains(&n), "anchor length");
                let mut buf = vec![0; n];
                stream.read_exact(&mut buf).await?;
                buf
            };
            if version.conditional() {
                if packet.first() == Some(&0x32) {
                    packet = retern::unpack(&packet)?.into_owned();
                }
                anchor = retern::header(&packet)?.0;
                if version.guarded()
                    && (packet[0] == 0x31 || marked || (version == V6 && anchor.is_multiple_of(16)))
                {
                    let mut wrapped = vec![0x5d; 5];
                    stream.read_exact(&mut wrapped[1..]).await?;
                    wrapped.extend_from_slice(&packet);
                    packet = wrapped;
                }
            }
            if combined
                && let Some(acks) = &fused
                && acks.send(()).await.is_err()
            {
                return Ok(());
            }
            if tx.send(packet).await.is_err() {
                return Ok(());
            }
        }
    }
    loop {
        let mut s = c.accept_uni().await?;
        let data = s.read_to_end(retern::LIMIT).await?;
        if tx.send(data).await.is_err() {
            return Ok(());
        }
    }
}
pub fn stdin_events(live: bool) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel(16);
    std::thread::spawn(move || {
        let mut reader: Box<dyn Read> = if live {
            let Ok(tty) = std::fs::File::open("/dev/tty") else {
                return;
            };
            Box::new(tty)
        } else {
            Box::new(std::io::stdin())
        };
        let mut b = [0; 4096];
        while let Ok(n) = reader.read(&mut b) {
            if n == 0 || tx.blocking_send(b[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    rx
}
async fn input(tx: &mut quinn::SendStream, bytes: &[u8]) -> Result<()> {
    let mut data = vec![2];
    data.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    data.extend_from_slice(bytes);
    tx.write_all(&data).await?;
    Ok(())
}
pub(crate) fn control(bytes: &[u8], version: Version, mut ack: Vec<u8>) -> Vec<u8> {
    if version.modern()
        && let [ch @ 32..=126] = bytes
    {
        if ack == [0x80] {
            return vec![ch | 0x80];
        }
        ack.push(*ch);
    } else if version.conditional()
        && let Some(index) = KEYS.iter().position(|&key| key == bytes)
    {
        ack.push(5 + index as u8);
    } else if version.conditional() && (1..=15).contains(&bytes.len()) {
        ack.push(0x10 + bytes.len() as u8);
        ack.extend_from_slice(bytes);
    } else {
        ack.push(2);
        ack.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        ack.extend_from_slice(bytes);
    }
    ack
}
pub async fn run(
    ticket: &str,
    profile: &str,
    vim: bool,
    mode: &str,
    name: Option<&str>,
    predict: Option<crate::predict::Mode>,
) -> Result<()> {
    ensure!(
        matches!(profile, "clean" | "loss" | "burst"),
        "unknown test profile"
    );
    let live = mode == "attach";
    let probe = mode == "probe";
    let reserved = name.map(relay::bind).transpose()?;
    let ((ep, c, mut tx, mut rx), version) = link::connect(ticket).await?;
    let v3 = version.modern();
    let piggyback = v3 && mode != "check" && profile == "clean";
    let mut relay = reserved
        .map(|socket| relay::Relay::start(socket, ep.clone(), c.clone()))
        .transpose()?;
    let mut size = [3, 0, 96, 0, 24];
    // Diagnostics must not move the cursor owned by a live display.
    let trace =
        crate::config::var_os("TRACE").is_some() && !(live && std::io::stderr().is_terminal());
    let mut sent_at = None::<Instant>;
    let (frames, mut incoming) = mpsc::channel(64);
    let mut streams = tokio::spawn(reliable(c.clone(), frames.clone(), version, 0, None));
    let dg = tokio::spawn(datagrams(c.clone(), frames, profile.to_owned()));
    let (flush_tx, mut flush_rx) = mpsc::channel(1);
    let mut settling = false;
    let mut verify = tokio::spawn(async move {
        let mut tag = [0];
        rx.read_exact(&mut tag).await?;
        if v3 && tag == *b"F" {
            flush_tx.send(()).await?;
            rx.read_exact(&mut tag).await?;
        }
        ensure!(tag == *b"V", "invalid verification request");
        Ok::<_, anyhow::Error>(rx)
    });
    let mut keys = if live || probe {
        Some(stdin_events(live))
    } else {
        None
    };
    let mut tty = if live {
        Some(crate::tty::Display::new(predict)?)
    } else {
        None
    };
    if let Some(d) = &tty {
        tx.write_all(&d.resize()).await?;
    }
    let mut view = Screen::default();
    let mut templates = version.templates().then(retern::template::Cache::default);
    let mut context = version.guarded().then(|| shared::Shared::new(false));
    let mut rejected = 0;
    #[cfg(test)]
    let mut fault = crate::config::var("CONTEXT_FAULT").ok();
    let mut waiting: Option<(u64, u64, Vec<u8>)> = None;
    let mut applied = 0;
    let mut stale = 0;
    let mut vim_phase = 0;
    let mut transcript = Sha256::new();
    let mut grid = GridDigest::default();
    let mut delayed = std::collections::VecDeque::<(Option<Instant>, Vec<u8>)>::new();
    let mut clock = interval(Duration::from_millis(250));
    let mut rx = loop {
        let wake = context.as_ref().and_then(shared::Shared::deadline);
        let next = delayed.front().and_then(|(when, _)| *when);
        let expiry = tty.as_ref().and_then(|d| d.deadline());
        tokio::select! {
            _=async {tokio::time::sleep_until(expiry.unwrap()).await}, if expiry.is_some()=>{
                tty.as_mut().unwrap().expire()?;
            }
            _ = async {tokio::time::sleep_until(wake.unwrap()).await}, if wake.is_some()=> {
                if context.as_mut().unwrap().expire(Instant::now()){
                    *templates.as_mut().unwrap()=Default::default();
                }
            }
            result = &mut verify => break result??,
            Some(())=flush_rx.recv(), if !settling=>{
                settling=true;
                if piggyback && let Some((_,ack))=delayed.pop_front() {
                    crate::tty::send(&mut tty,tx.write_all(&ack)).await?;
                }
            }
            _ = clock.tick(), if live => {
                if let Some(d) = &mut tty && d.changed()? {
                    if let Some(ctx)=&mut context {ctx.reset();*templates.as_mut().unwrap()=Default::default();}
                    if view.n>0 {d.draw(&view,true)?;}
                    tx.write_all(&d.resize()).await?;
                }
            }
            event = async {
                if let Some(r)=&mut relay { r.events.recv().await }
                else { keys.as_mut().unwrap().recv().await.map(relay::Event::Input) }
            }, if keys.is_some() || relay.is_some() => {
                match event {
                    Some(relay::Event::Input(bytes))=>{
                        if let Some(d)=&mut tty {d.input(&bytes)?;}
                        if trace {sent_at=Some(Instant::now());}
                        let ack=if piggyback {delayed.pop_front().map(|(_,a)|a).unwrap_or_default()}else{vec![]};
                        if let Some(ctx)=&mut context {ctx.input(view.n,&bytes,Instant::now());}
                        crate::tty::send(&mut tty,tx.write_all(&control(&bytes,version,ack))).await?;
                    }
                    Some(relay::Event::Resize(b))=>{
                        if size!=b {
                            if let Some(ctx)=&mut context {ctx.reset();*templates.as_mut().unwrap()=Default::default();}
                            tx.write_all(&b).await?;size=b;
                        }
                    }
                    Some(relay::Event::Expired)=>bail!("relay detached for five minutes"),
                    None if relay.is_none()=>keys=None,
                    None=>bail!("relay stopped")
                }
            }
            _ = async { tokio::time::sleep_until(next.unwrap()).await }, if next.is_some() => {
                let (_, ack): (_,Vec<u8>) = delayed.pop_front().unwrap();
                crate::tty::send(&mut tty,tx.write_all(&ack)).await?;
            }
            packet = async {
                if waiting.as_ref().is_some_and(|w|w.1 <= view.n) {
                    waiting.take().map(|w| w.2)
                } else { incoming.recv().await }
            } => {
                let data = packet.context("channel closed")?;
                let arrived=Instant::now();
                let checkpoint=version.guarded() && data.first()==Some(&0x5d);
                let raw=if checkpoint {
                    ensure!(data.len()>5,"short checkpoint");
                    retern::unpack(&data[5..])?
                } else {retern::unpack(&data)?};
                let reference = (templates.is_some() && retern::template::is_reference(&raw))
                    || (version.guarded() && retern::template::uses_input(&raw));
                let (target, base) = if reference {retern::template::known_header(&raw)?} else {retern::header(&raw)?};
                if version==V6 {
                    ensure!(checkpoint==(!reference && (raw[0]==0x31 || target.is_multiple_of(16))),"incorrect context checkpoint");
                }
                if version==V7 && raw[0]==0x31 {ensure!(checkpoint,"missing full checkpoint");}
                if !shared::accept(rejected,raw[0],target) {continue;}
                if base > view.n {
                    if waiting.as_ref().is_none_or(|w|target > w.0) {
                        waiting = Some((target,base,data));
                    }
                    continue;
                }
                // Defer expansion until its predecessor is displayed. A stale
                // packet may depend on a template that has since been evicted.
                let old = view.n;
                if target<=old {stale+=1;continue;}
                if let Some(ctx)=&mut context && ctx.expire(arrived){
                    *templates.as_mut().unwrap()=Default::default();
                }
                let mut verified_digest=None;
                let checked=version.guarded() && (reference || checkpoint);
                let direct=version.guarded() && matches!(raw[0],0x5e|0x5f);
                let raw=if checked {
                    let ctx=context.as_mut().unwrap();
                    let cache=templates.as_mut().unwrap();
                    let (candidate,guard)=if !reference {
                        (Some(raw),&data[1..5])
                    } else {
                        let (body,guard)=if checkpoint {(&data[5..],&data[1..5])} else {
                            let len=if version==V7 { guard::width(raw[0]) } else { shared::guard_len(raw[0],target) };
                            ensure!(raw.len()>=len+2,"truncated context guard");
                            data.split_at(data.len()-len)
                        };
                        let input=ctx.known(base,arrived);
                        // Only the unit-test executable has a fault injector.
                        #[cfg(test)]
                        if direct {
                            println!("BLOCK {} {}",target,guard.len());
                        }
                        #[cfg(test)]
                        let input=if direct && fault.is_some() && (fault.as_deref()!=Some("warm") || guard.len()==2) {
                            println!("FAULT {} {}",target,guard.len());
                            match fault.take().as_deref() {
                                Some("missing")=>&[][..],
                                Some("wrong"|"warm")=>&b"WRONG-CONTEXT!!!"[..],
                                _=>unreachable!()
                            }
                        } else {input};
                        let bytes=if direct {retern::template::expand_direct(body,&view,input)?}
                            else {cache.expand_known(body,input)?};
                        (bytes.map(std::borrow::Cow::Owned),guard)
                    };
                    if let Some(ref bytes)=candidate {
                        verified_digest=shared::checked_apply(&mut view,&mut grid,bytes,guard)?;
                    }
                    if verified_digest.is_none(){
                        if let Some(d)=&mut tty {d.cancel()?;}
                        ensure!(candidate.as_ref().is_none_or(|p|p.first()!=Some(&0x31)),"invalid full checkpoint");
                        ctx.reset();
                        waiting=None;
                        *cache=Default::default();
                        if target>rejected {
                            let mut reject=vec![0];
                            reject.extend_from_slice(&target.to_be_bytes());
                            tx.write_all(&reject).await?;
                            rejected=target;
                        }
                        continue;
                    }
                    candidate.unwrap()
                } else if reference {
                    let Some(bytes)=templates.as_ref().unwrap().expand(&raw)? else {continue;};
                    std::borrow::Cow::Owned(bytes)
                } else {raw};
                if !checked && !view.apply(&raw)? {stale+=1;continue;}
                if let Some(ctx)=&mut context {
                    ctx.forget_input();
                    if raw[0]==0x31 {rejected=0;ctx.reset();*templates.as_mut().unwrap()=Default::default();}
                    else if matches!(raw[0],0x30|0x40..=0x4f) {ctx.touch(arrived);}
                }
                if !direct && let Some(cache)=&mut templates {cache.remember(&raw)?;}
                applied += 1;
                if let Some(start)=sent_at.take() {
                    eprintln!("client state={} arrival_us={} decode_us={} rtt_us={}",view.n,arrived.saturating_duration_since(start).as_micros(),arrived.elapsed().as_micros(),c.rtt().as_micros());
                }
                let full=raw[0]==0x31;
                let echo=raw[0]>=0xa0;
                if let Some(r)=&relay { r.publish(&view,base,if reference||checkpoint {raw.into_owned()} else {data}); }
                if probe { report(&view); }
                if let Some(d) = &mut tty { d.draw(&view,full)?; }
                transcript.update(verified_digest.unwrap_or_else(||grid.digest(&view,v3)));
                let ack = if view.n - old <= if v3 {32} else {128} {
                    vec![127 + (view.n - old) as u8]
                } else {
                    let mut buf = vec![1];
                    buf.extend_from_slice(&view.n.to_be_bytes());
                    buf
                };
                if piggyback && !delayed.is_empty() {
                    let (_,mut queued)=delayed.pop_front().unwrap();
                    queued.extend(ack);
                    crate::tty::send(&mut tty,tx.write_all(&queued)).await?;
                } else if piggyback && base!=0 && !settling {
                    // Never delay a display. Only an echo on the reliable stream
                    // can defer its application ACK until input, another frame or F.
                    let due=(!echo).then(||arrived+Duration::from_millis(34));
                    delayed.push_back((due,ack));
                } else if profile == "clean" {
                    crate::tty::send(&mut tty,tx.write_all(&ack)).await?;
                } else {
                    delayed.push_back((Some(Instant::now()+Duration::from_millis(100)),ack));
                }
                if vim {
                    if vim_phase == 0 && view.alt {
                        if delayed.is_empty() && let Some(ctx)=&mut context {ctx.input(view.n,b"iTERN-VIM-CHECK",Instant::now());}
                        input(&mut tx,b"iTERN-VIM-CHECK").await?;
                        vim_phase=1;
                    } else if vim_phase == 1 && view.rows.iter().any(|r|r.cells.iter()
                        .map(|c|c.text.as_str()).collect::<String>().contains("TERN-VIM-CHECK")) {
                        input(&mut tx,b"\x1b:qa!\r").await?;
                        vim_phase=2;
                    }
                }
            }
            res = &mut streams => { res??; bail!("stream receiver stopped"); }
        }
    };
    if let Some(d) = &mut tty {
        d.cancel()?;
    }
    let mut receipt = vec![4];
    receipt.extend_from_slice(&transcript.finalize());
    tx.write_all(&receipt).await?;
    ensure!(
        rx.read_to_end(2).await? == b"OK",
        "missing final verification"
    );
    // Keep QUIC alive until the peer has received the ACK for the final FIN.
    tokio::time::timeout(Duration::from_secs(6), c.closed()).await?;
    if let Some(r) = relay {
        r.finish().await;
    }
    streams.abort();
    dg.abort();
    ensure!(!vim || vim_phase == 2, "Vim echo not seen");
    if !live {
        println!(
            "client profile={profile} applied={applied} stale={stale} state={} vim_echo={}",
            view.n,
            vim_phase == 2
        );
    }
    Ok(())
}

#[test]
fn one_byte_input_and_piggyback() {
    assert_eq!(control(b"x", V3, vec![]), b"x");
    assert_eq!(control(b"x", V3, vec![0x80]), [0xf8]);
    assert_eq!(control(b"x", V2, vec![]), [2, 0, 1, b'x']);
    assert_eq!(control(b"ab", V3, vec![0x81]), [0x81, 2, 0, 2, b'a', b'b']);
}

#[test]
fn lossless_input_shortcuts() {
    for (i, key) in KEYS.iter().enumerate() {
        assert_eq!(control(key, V4, vec![]), [5 + i as u8]);
        assert_eq!(control(key, V4, vec![0x80]), [0x80, 5 + i as u8]);
    }
    for len in 1..=16 {
        let data = vec![0xc6; len];
        let wire = control(&data, V4, vec![]);
        assert_eq!(wire.len(), len + if len <= 15 { 1 } else { 3 });
        assert!(wire.ends_with(&data));
    }
    assert_eq!(control(b"p", V4, vec![0x80]), [0xf0]);
}

#[tokio::test]
#[ignore = "paired with a disposable host6/host7 in scripts/context_test.py"]
async fn context_probe() {
    assert!(matches!(
        crate::config::var("CONTEXT_FAULT").as_deref(),
        Ok("missing" | "wrong" | "warm")
    ));
    let mut ticket = String::new();
    std::io::stdin().read_line(&mut ticket).unwrap();
    assert!(ticket.starts_with("TERN6 ") || ticket.starts_with("TERN7 "));
    run(&ticket, "clean", false, "probe", None, None)
        .await
        .unwrap();
}

#[test]
fn loss_profile_can_identify_a_wrapped_target() {
    let raw = [0x30, 0xb4, 1, 0, 1];
    let mut data = vec![0x5d, 1, 2, 3, 4];
    data.extend(raw);
    assert_eq!(profile_target(&data), Some(180));
    assert_eq!(profile_target(&raw), Some(180));
    assert_eq!(profile_target(&[0x5d, 0]), None);
}

#[test]
fn frame_text_trims_each_row_in_isolation() {
    let mut vt = Vt::new(32, 5).unwrap();
    let s = vt
        .feed(1, "hello  \r\n\r\n  界e\u{301}\u{a0}\r\n\t🙂".as_bytes())
        .unwrap();
    let prior = s
        .rows
        .iter()
        .map(|r| {
            r.cells
                .iter()
                .map(|c| c.text.as_str())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(frame_text(&s), prior);
    assert!(prior.contains("\n\n  界"));
    assert!(prior.ends_with('\n'));
}
