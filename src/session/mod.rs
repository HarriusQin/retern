//! A resumable lab session is independent of both SSH and any one transport.
mod auth;
pub(crate) mod cost;
mod flow;
mod frontend;
mod recovery;
mod schedule;
mod server;
pub(crate) use server::{pool, share};
mod store;
mod timeline;
use super::*;
use auth::{Identity, Pin};
use aws_lc_rs::hmac;
use std::{net::SocketAddr, sync::Arc};
use store::{Store, random};
use tokio::time::timeout;
use zeroize::{Zeroize, Zeroizing};

pub fn identity() -> Result<()> {
    let store = Store::load()?;
    println!("{}", store.identity()?.pin());
    Ok(())
}
pub use frontend::{forget, run};
pub use server::serve;

const IDLE_TIMEOUT: Duration = Duration::from_secs(8);
const HANDSHAKE: Duration = Duration::from_secs(6);
const CLIENT: usize = 32 + 16 + 8 + 8 + 32;
const SERVER: usize = 32 + 1 + 56;
const OPEN: Grant = Grant {
    id: [0; 16],
    epoch: 0,
    token: [0; 32],
};
#[derive(Clone)]
struct Grant {
    id: [u8; 16],
    epoch: u64,
    token: [u8; 32],
}
impl Drop for Grant {
    fn drop(&mut self) {
        self.token.zeroize()
    }
}
impl Grant {
    fn rotate(&self, token: [u8; 32]) -> Result<Self> {
        ensure!(self.epoch > 0, "cannot rotate Open");
        Ok(Self {
            id: self.id,
            epoch: self.epoch.checked_add(1).context("epoch exhausted")?,
            token,
        })
    }
    fn next(&self) -> Result<Self> {
        Ok(Self {
            id: if self.epoch == 0 { random()? } else { self.id },
            epoch: self.epoch.checked_add(1).context("epoch exhausted")?,
            token: random()?,
        })
    }
    fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.id);
        b.extend(self.epoch.to_be_bytes());
        b.extend(self.token);
    }
    fn parse(b: &[u8]) -> Result<Self> {
        ensure!(b.len() == 56, "grant length");
        Ok(Self {
            id: b[..16].try_into()?,
            epoch: u64::from_be_bytes(b[16..24].try_into()?),
            token: b[24..].try_into()?,
        })
    }
    fn key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &self.token)
    }
    // Send a channel-bound proof instead of revealing a reusable token in a request.
    fn request(&self, base: u64, binder: &[u8; 32]) -> Result<Vec<u8>> {
        let mut b = random::<32>()?.to_vec();
        b.extend(self.id);
        b.extend(self.epoch.to_be_bytes());
        b.extend(base.to_be_bytes());
        let tag = hmac::sign(&self.key(), &[binder.as_slice(), &b].concat());
        b.extend(tag.as_ref());
        Ok(b)
    }
    fn accepts(&self, b: &[u8], binder: &[u8; 32]) -> bool {
        b.len() == CLIENT
            && b[32..48] == self.id
            && b[48..56] == self.epoch.to_be_bytes()
            && hmac::verify(
                &self.key(),
                &[binder.as_slice(), &b[..64]].concat(),
                &b[64..],
            )
            .is_ok()
    }
}
// Proposal and commit use the same short critical section. A newer valid
// request fences every delayed commit before the replacement is sent.
// Order admissions before TLS, so a previous connection cannot reserve
// a compact rotation after recovery has replaced that candidate on disk.
struct Gate {
    current: Grant,
    pending: Option<[u8; 32]>,
    newest: u64,
    client_public: Option<Arc<[u8]>>,
}
impl Default for Gate {
    fn default() -> Self {
        Self {
            current: OPEN,
            pending: None,
            newest: 0,
            client_public: None,
        }
    }
}
impl Gate {
    fn reserve(
        &mut self,
        admission: u64,
        request: &[u8],
        binder: &[u8; 32],
        token: [u8; 32],
    ) -> bool {
        if admission <= self.newest
            || self.current.epoch == 0
            || self.current.epoch == u64::MAX
            || !self.current.accepts(request, binder)
        {
            return false;
        }
        self.newest = admission;
        self.pending = Some(Sha256::digest(token).into());
        true
    }
    fn propose(
        &mut self,
        admission: u64,
        request: &[u8],
        binder: &[u8; 32],
    ) -> Result<Option<Grant>> {
        if admission <= self.newest || !self.current.accepts(request, binder) {
            return Ok(None);
        }
        let next = self.current.next()?;
        self.newest = admission;
        self.pending = Some(Sha256::digest(next.token).into());
        Ok(Some(next))
    }
    fn commit(&mut self, next: Grant) -> bool {
        if self.pending != Some(Sha256::digest(next.token).into()) {
            return false;
        }
        self.pending = None;
        self.current = next;
        true
    }
}
struct Channel {
    c: quinn::Connection,
    tx: quinn::SendStream,
    rx: quinn::RecvStream,
}
struct Candidate {
    link: Channel,
    next: Grant,
    base: u64,
}
async fn offer(
    incoming: quinn::Incoming,
    admission: u64,
    id: &Identity,
    allowed: Pin,
    gate: Arc<std::sync::Mutex<Gate>>,
) -> Result<Candidate> {
    let c = incoming.await?;
    let binder = auth::binder(&c)?;
    let (mut tx, mut rx) = c.accept_bi().await?;
    if auth::modern(&c)? {
        let mut kind = [0];
        rx.read_exact(&mut kind).await?;
        match kind[0] {
            0 => {}
            1 => {
                return fast_offer(Channel { c, tx, rx }, admission, id, allowed, gate, &binder)
                    .await;
            }
            _ => bail!("unsupported session request"),
        }
    }
    let mut req = vec![0; CLIENT + auth::PROOF];
    rx.read_exact(&mut req).await?;
    allowed.verify(b"client", &binder, &req[..CLIENT], &req[CLIENT..])?;
    let next = {
        let mut g = gate.lock().unwrap();
        let proposal = g.propose(admission, &req[..CLIENT], &binder)?;
        if proposal.is_some() {
            g.client_public = Some(Arc::from(&req[CLIENT..CLIENT + auth::PUBLIC]));
        }
        proposal
    };
    let valid = next.is_some();
    let next = next.unwrap_or(OPEN);
    let mut reply = Zeroizing::new(Vec::with_capacity(SERVER + auth::PROOF));
    reply.extend(random::<32>()?);
    reply.push(u8::from(valid));
    next.put(&mut reply);
    let signed = Zeroizing::new([Sha256::digest(&req).as_slice(), reply.as_slice()].concat());
    reply.extend(id.sign(b"server", &binder, &signed)?);
    tx.write_all(&reply).await?;
    if !valid {
        tx.finish()?;
        let _ = tx.stopped().await;
        bail!("resume denied");
    }
    let mut commit = [0];
    rx.read_exact(&mut commit).await?;
    ensure!(commit == *b"C", "no commit");
    let base = u64::from_be_bytes(req[56..64].try_into()?);
    Ok(Candidate {
        link: Channel { c, tx, rx },
        next,
        base,
    })
}

// Only a previously committed identity can use this path. The proof
// still covers the new TLS channel and a fresh nonce. A signed acceptance
// alone is not a commit: only the owner can send the final Y/watermark.
async fn fast_offer(
    mut link: Channel,
    admission: u64,
    id: &Identity,
    allowed: Pin,
    gate: Arc<std::sync::Mutex<Gate>>,
    binder: &[u8; 32],
) -> Result<Candidate> {
    let mut req = vec![0; CLIENT + auth::SIGNATURE];
    link.rx.read_exact(&mut req).await?;
    let public = gate
        .lock()
        .unwrap()
        .client_public
        .clone()
        .context("no cached session")?;
    allowed.verify_cached(
        b"resume-client",
        binder,
        &req[..CLIENT],
        &public,
        &req[CLIENT..],
    )?;
    let sid = req[32..48].try_into()?;
    let token = Zeroizing::new(auth::rotation(&link.c, &sid)?);
    let next = {
        let mut g = gate.lock().unwrap();
        if g.reserve(admission, &req[..CLIENT], binder, *token) {
            Some(g.current.rotate(*token)?)
        } else {
            None
        }
    };
    let mut reply = vec![u8::from(next.is_some())];
    let signed = [Sha256::digest(&req).as_slice(), reply.as_slice()].concat();
    reply.extend(id.signature(b"resume-server", binder, &signed)?);
    link.tx.write_all(&reply).await?;
    let Some(next) = next else {
        link.tx.finish()?;
        let _ = link.tx.stopped().await;
        bail!("resume denied")
    };
    Ok(Candidate {
        link,
        next,
        base: u64::from_be_bytes(req[56..64].try_into()?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_grant_only_and_same_channel() {
        let current = OPEN.next().unwrap();
        let req = current.request(4, &[5; 32]).unwrap();
        assert!(current.accepts(&req, &[5; 32]));
        assert!(!current.accepts(&req, &[6; 32]));
        assert!(!current.next().unwrap().accepts(&req, &[5; 32]));
        let mut other = current.clone();
        other.token[0] ^= 1;
        assert!(!other.accepts(&req, &[5; 32]));
    }
}
#[test]
fn delayed_commit_cannot_win_after_a_new_proposal() {
    let mut gate = Gate::default();
    let b = [3; 32];
    let open = OPEN.request(0, &b).unwrap();
    let first = gate.propose(1, &open, &b).unwrap().unwrap();
    assert!(gate.commit(first.clone()));
    let resume = first.request(0, &b).unwrap();
    let delayed = gate.propose(2, &resume, &b).unwrap().unwrap();
    let retry = gate.propose(3, &resume, &b).unwrap().unwrap();
    assert!(!gate.commit(delayed));
    assert!(gate.commit(retry.clone()));
    assert!(!gate.commit(retry));
    assert!(gate.propose(4, &resume, &b).unwrap().is_none());
}
#[test]
fn only_a_committed_session_can_rotate_before_sending() {
    let token = [11; 32];
    let b = [3; 32];
    let mut gate = Gate::default();
    let init = OPEN.request(0, &b).unwrap();
    assert!(!gate.reserve(1, &init, &b, token));
    let first = gate.propose(2, &init, &b).unwrap().unwrap();
    assert!(gate.commit(first.clone()));
    let req = first.request(32, &b).unwrap();
    assert!(!gate.reserve(3, &req, &[7; 32], token));
    assert!(gate.reserve(4, &req, &b, token));
    assert!(gate.commit(first.rotate(token).unwrap()));
    assert!(!gate.reserve(5, &req, &b, token));
}

#[test]
fn an_older_connection_cannot_replace_a_recovery_proposal() {
    let mut gate = Gate::default();
    let b = [0; 32];
    let request = OPEN.request(0, &b).unwrap();
    let grant = gate.propose(1, &request, &b).unwrap().unwrap();
    assert!(gate.commit(grant.clone()));
    let delayed = grant.request(1, &b).unwrap();
    let fresh = grant.request(2, &b).unwrap();
    let recovery = gate.propose(4, &fresh, &b).unwrap().unwrap();
    assert!(!gate.reserve(2, &delayed, &b, [7; 32]));
    assert!(gate.propose(3, &delayed, &b).unwrap().is_none());
    assert!(gate.commit(recovery.clone()));
    assert!(gate.reserve(5, &recovery.request(3, &b).unwrap(), &b, [8; 32]));
}
