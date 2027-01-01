//! One admission and one server-initiated, reliable QUIC stream per PTY.
//! The server fixes both command and slot count. A peer never supplies argv.
use super::*;
use frontend::{Local, Profile};
use std::cell::Cell;
use tokio::{sync::watch, task::JoinSet};

pub(crate) const MAX_SLOTS: u32 = 8;

#[derive(Default)]
pub(in crate::session) struct Transcript {
    grid: GridDigest,
    hash: Sha256,
}
impl Transcript {
    pub(in crate::session) fn record(&mut self, view: &Screen) {
        self.hash.update(self.grid.digest(view, true));
    }
    pub(in crate::session) fn receipt(&self) -> [u8; 32] {
        self.hash.clone().finalize().into()
    }
}

pub async fn serve(args: &[String]) -> Result<()> {
    let [addr, pin, count, options @ ..] = args else {
        bail!("serve-pool IP:PORT CLIENT_PIN COUNT [--ttl SECONDS] -- COMMAND ...");
    };
    let count: u32 = count.parse()?;
    ensure!((1..=MAX_SLOTS).contains(&count), "pool size must be 1..=8");
    let (ttl, command) = match options {
        [sep, cmd @ ..] if sep == "--" => (86400, cmd),
        [flag, ttl, sep, cmd @ ..] if flag == "--ttl" && sep == "--" => (ttl.parse()?, cmd),
        _ => bail!("expected [--ttl SECONDS] -- COMMAND ..."),
    };
    ensure!(
        !command.is_empty() && ttl <= 31_536_000,
        "invalid command or TTL"
    );
    let allowed = pin.parse()?;
    let id = Arc::new(Store::load()?.identity()?);
    let ep = id.listen_mode(addr.parse()?, true)?;
    println!("SERVING {} {}", ep.local_addr()?, id.pin());
    std::io::stdout().flush()?;
    let (gate, accepted) = admissions(&ep, id, allowed);
    // Ghostty VTs stay pinned to the same thread as the generation switch.
    let result = tokio::task::LocalSet::new()
        .run_until(host(gate, accepted, count, ttl, command))
        .await;
    ep.close(0u32.into(), b"pool closed");
    ep.wait_idle().await;
    result
}

// One overwriteable inbox per slot. No superseded stream or queued user
// message from a retired generation can cross an ownership change.
pub(super) type Lease = Cell<Option<Channel>>;

async fn host(
    gate: Arc<std::sync::Mutex<Gate>>,
    mut accepted: mpsc::Receiver<Candidate>,
    count: u32,
    ttl: u64,
    command: &[String],
) -> Result<()> {
    let mut owner: Option<Channel> = None;
    let mut slots = Vec::new();
    let (done, mut completions) = mpsc::channel(count as usize);
    let mut left = count;
    let mut result = Ok(());
    while left > 0 {
        let candidate = tokio::select! {
            candidate = accepted.recv() => candidate.context("listener stopped")?,
            Some(outcome) = completions.recv() => {
                left -= 1;
                if result.is_ok() { result = outcome; }
                continue;
            }
        };
        let Candidate {
            mut link,
            next,
            base,
        } = candidate;
        let c = &link.c;
        // Reserve all the peer's stream credit before retiring the current owner.
        let channels = timeout(HANDSHAKE, async {
            let mut channels = Vec::new();
            for _ in 0..count {
                let (tx, rx) = c.open_bi().await?;
                channels.push(Channel {
                    c: c.clone(),
                    tx,
                    rx,
                });
            }
            Ok::<_, quinn::ConnectionError>(channels)
        })
        .await;
        let Ok(Ok(channels)) = channels else {
            c.close(4u32.into(), b"pool streams unavailable");
            continue;
        };
        if base != 0 || !gate.lock().unwrap().commit(next) {
            c.close(4u32.into(), b"stale epoch");
            continue;
        }
        if let Some(old) = owner.take() {
            old.c.close(4u32.into(), b"stale epoch");
        } else {
            for _ in 0..count {
                let (tx, mut leases) = watch::channel(Lease::default());
                slots.push(tx);
                let cmd = command.to_vec();
                let done = done.clone();
                tokio::task::spawn_local(async move {
                    let outcome = slot(&mut leases, ttl, &cmd).await;
                    let _ = done.send(outcome).await;
                    // Preserve numbering. A completed PTY is never respawned.
                    loop {
                        let link = leases.borrow_and_update().take();
                        if let Some(mut link) = link {
                            let _ = link.tx.write_all(b"X").await;
                            let _ = link.tx.finish();
                        }
                        if leases.changed().await.is_err() {
                            return;
                        }
                    }
                });
            }
        }
        // The entire switch, including closing the old connection, is atomic
        // with respect to these single-threaded VT owners.
        for (slot, channel) in slots.iter().zip(channels) {
            slot.send_replace(Cell::new(Some(channel)));
        }
        let mut welcome = vec![b'Y'];
        welcome.extend(u64::from(count).to_be_bytes());
        if auth::retention(c)? {
            welcome.extend((ttl as u32).to_be_bytes());
        }
        if link.tx.write_all(&welcome).await.is_err() {
            c.close(4u32.into(), b"pool welcome lost");
        }
        owner = Some(link);
    }
    result
}

async fn slot(leases: &mut watch::Receiver<Lease>, ttl: u64, cmd: &[String]) -> Result<()> {
    let first = leases
        .borrow_and_update()
        .take()
        .context("missing initial pool slot")?;
    drive(cmd, ttl, first, Admissions::Slot(leases)).await
}

type Welcome = Option<(Channel, u64)>;

// No Local or queued input is moved until *all* numbered streams have
// arrived. A truncated welcome discards only the provisional QUIC streams.
async fn welcomes(c: &quinn::Connection, count: usize) -> Result<Vec<Welcome>> {
    let mut ready = Vec::with_capacity(count);
    for i in 0..count {
        let (tx, mut rx) = c.accept_bi().await?;
        ensure!(tx.id().index() == i as u64, "unexpected pool slot");
        let mut tag = [0];
        rx.read_exact(&mut tag).await?;
        if tag == *b"X" {
            ready.push(None);
            continue;
        }
        ensure!(tag == *b"Y", "invalid slot welcome");
        let mut n = [0; 8];
        rx.read_exact(&mut n).await?;
        ready.push(Some((
            Channel {
                c: c.clone(),
                tx,
                rx,
            },
            u64::from_be_bytes(n),
        )));
    }
    Ok(ready)
}

async fn connect(
    profile: &mut Profile,
    ep: &quinn::Endpoint,
    mut expected: Option<usize>,
    slots: &[Slot],
) -> Result<(Channel, Vec<Welcome>)> {
    let mut retry = expected.map(|_| recovery::Recovery::new(profile.ttl, profile.wake.clone()));
    loop {
        let result = async {
            let (owner, n) = timeout(HANDSHAKE, profile.establish(ep, 0, retry.as_mut())).await??;
            ensure!((1..=u64::from(MAX_SLOTS)).contains(&n), "invalid pool size");
            let count = n as usize;
            ensure!(*expected.get_or_insert(count) == count, "pool size changed");
            // A verified owner welcome commits a new generation. Even if
            // one slot welcome is lost, the server restarted its retention.
            retry = None;
            let ready = timeout(HANDSHAKE, welcomes(&owner.c, count)).await??;
            Ok((owner, ready))
        }
        .await;
        match result {
            // Keep fail-fast semantics for a first, unauthenticated dial.
            Err(e) if expected.is_some() && frontend::interrupted(&e) => {
                if !slots.is_empty()
                    && slots.iter().all(|s| match s {
                        Slot::Retired => true,
                        Slot::Retry(local) => local.relay.expired(),
                        Slot::Fresh => false,
                    })
                {
                    bail!("all local pool relays detached");
                }
                retry
                    .get_or_insert_with(|| {
                        recovery::Recovery::new(profile.ttl, profile.wake.clone())
                    })
                    .wait()
                    .await?;
            }
            result => return result,
        }
    }
}

enum Slot {
    Fresh,
    Retry(Box<Local>),
    Retired,
}

pub async fn run(name: &str, open: Option<(SocketAddr, Pin)>) -> Result<()> {
    ensure!(
        name.len() <= 38,
        "pool names must leave room for the slot suffix"
    );
    // The unsuffixed name owns the journal lock, never a terminal.
    // Refuse accidental joins instead of leaving them in an unserved backlog.
    let (_exclusive, socket) = relay::bind(name)?;
    drop(socket);
    let mut profile = Profile::load(name, open)?;
    let ep = auth::dial_mode(profile.addr, profile.peer, true)?;
    let (mut owner, mut ready) = connect(&mut profile, &ep, None, &[]).await?;
    let count = ready.len();
    let mut locals: Vec<Slot> = (0..count).map(|_| Slot::Fresh).collect();
    let mut detached = false;
    let mut error = None;
    loop {
        let mut workers = JoinSet::new();
        for (i, (slot, welcome)) in locals.iter_mut().zip(ready).enumerate() {
            let state = std::mem::replace(slot, Slot::Retired);
            let Some((link, applied)) = welcome else {
                if let Slot::Retry(local) = state {
                    local.relay.finish().await;
                }
                continue;
            };
            let mut local = match state {
                Slot::Retired => continue,
                Slot::Retry(local) => local,
                Slot::Fresh => Box::new(Local::new(relay::Relay::with_idle(
                    relay::bind(&format!("{name}-{}", i + 1))?,
                    ep.clone(),
                    owner.c.clone(),
                    false,
                    profile.wake.clone(),
                )?)),
            };
            workers.spawn(async move {
                let result = local.online(link, applied).await;
                (i, local, result)
            });
        }
        while let Some(result) = workers.join_next().await {
            let (i, local, result) = result?;
            match result {
                Err(e) if frontend::interrupted(&e) && owner.c.close_reason().is_some() => {
                    locals[i] = Slot::Retry(local);
                }
                result => {
                    local.relay.finish().await;
                    match result {
                        Ok(end) => detached |= !end,
                        Err(e) => {
                            error.get_or_insert(e);
                        }
                    }
                }
            }
        }
        // Report a failed slot only after every healthy sibling has finished.
        // Once retired, a slot must not acquire a fresh relay on a later retry.
        if !locals.iter().any(|s| matches!(s, Slot::Retry(_))) {
            if let Some(e) = error {
                return Err(e);
            }
            if !detached {
                std::fs::remove_file(&profile.path)?;
            }
            return Ok(());
        }
        (owner, ready) = connect(&mut profile, &ep, Some(count), &locals).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_truncated_second_welcome_retries_the_entire_generation() -> Result<()> {
        let id = Identity::load(&[45; 64])?;
        let server = id.listen_mode("127.0.0.1:0".parse()?, true)?;
        let addr = server.local_addr()?;
        let client = auth::dial_mode(addr, id.pin(), true)?;
        let host = async {
            for epoch in 0..2 {
                let c = server.accept().await.unwrap().await?;
                for n in [23u64, 71] {
                    let (mut tx, _rx) = c.open_bi().await?;
                    tx.write_all(b"Y").await?;
                    let len = if epoch == 0 && n == 71 { 3 } else { 8 };
                    tx.write_all(&n.to_be_bytes()[..len]).await?;
                    tx.finish()?;
                }
                c.closed().await;
            }
            Ok::<_, anyhow::Error>(())
        };
        let peer = async {
            let c = client.connect(addr, "tern.invalid")?.await?;
            let e = welcomes(&c, 2)
                .await
                .err()
                .context("accepted a partial generation")?;
            assert!(frontend::interrupted(&e));
            c.close(0u32.into(), b"retry");
            let c = client.connect(addr, "tern.invalid")?.await?;
            let ready = welcomes(&c, 2).await?;
            assert_eq!(ready[0].as_ref().unwrap().1, 23);
            assert_eq!(ready[1].as_ref().unwrap().1, 71);
            c.close(0u32.into(), b"done");
            Ok::<_, anyhow::Error>(())
        };
        timeout(HANDSHAKE, async { tokio::try_join!(host, peer) }).await??;
        Ok(())
    }

    #[tokio::test]
    async fn a_bad_slot_receipt_does_not_close_its_sibling() -> Result<()> {
        let id = Identity::load(&[12; 64])?;
        let server = id.listen_mode("127.0.0.1:0".parse()?, true)?;
        let addr = server.local_addr()?;
        let client = auth::dial_mode(addr, id.pin(), true)?;
        let peer = async {
            let c = client.connect(addr, "tern.invalid")?.await?;
            ensure!(auth::pooled(&c)?, "missing pool negotiation");
            for i in 0..2 {
                let (mut tx, mut rx) = c.accept_bi().await?;
                let mut data = [0; 10];
                rx.read_exact(&mut data).await?;
                assert_eq!(data[0], b'Y');
                assert_eq!(data[1..9], (i + 41u64).to_be_bytes());
                assert_eq!(data[9], 30);
                let mut receipt = vec![4];
                receipt.extend(Sha256::digest([]));
                if i == 0 {
                    receipt[1] ^= 1;
                }
                tx.write_all(&receipt).await?;
                if i == 1 {
                    rx.read_exact(&mut data[..1]).await?;
                    assert_eq!(data[0], 31);
                }
            }
            let _ = c.closed().await;
            Ok::<_, anyhow::Error>(())
        };
        let host = async {
            let c = server.accept().await.unwrap().await?;
            for i in 0..2 {
                let (tx, rx) = c.open_bi().await?;
                let active = Active::start(
                    Channel {
                        c: c.clone(),
                        tx,
                        rx,
                    },
                    0,
                    i + 41,
                    0,
                )?;
                let result = active.finish(&Encoder::default()).await;
                if i == 0 {
                    assert!(result.unwrap_err().to_string().contains("transcript"));
                } else {
                    result?;
                }
                assert!(c.close_reason().is_none());
            }
            c.close(0u32.into(), b"done");
            Ok::<_, anyhow::Error>(())
        };
        timeout(HANDSHAKE, async { tokio::try_join!(peer, host) }).await??;
        Ok(())
    }
}
