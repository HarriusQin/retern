//! Pins bind an Ed25519 TLS raw public key and the canonical hybrid identity.
use super::*;
use aws_lc_rs::signature::{self, Ed25519KeyPair, KeyPair, PqdsaKeyPair, UnparsedPublicKey};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{
        CertificateDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime,
    },
};
use std::{net::SocketAddr, sync::Arc};

// Version 1 of the public protocol is the deployed v2 display mode with
// retention. Keep the prior ALPNs for rolling upgrades and experiments.
const RETERN: &[u8] = b"retern/1";
const RETERN_POOL: &[u8] = b"retern-pool/1";
const POOL: &[u8] = b"tern-pool/1";
pub fn pooled(c: &quinn::Connection) -> Result<bool> {
    Ok(negotiated(c)? == POOL)
}
const ALPN: &[u8] = b"tern-session/1";
pub const PUBLIC: usize = 2 + 32 + 1952;
pub const PROOF: usize = PUBLIC + 2 + 64 + 3309;
pub const SIGNATURE: usize = PROOF - PUBLIC;
const ECHO: &[u8] = b"tern-session/3";
const HISTORY: &[u8] = b"tern-session/4";
const V2: &[u8] = b"tern-session/2";
// Keep the underlying display protocol preference. Only upgraded peers
// append a retention hint to the authenticated session welcome.
fn with_retention(modes: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    modes
        .into_iter()
        .flat_map(|mode| {
            let mut extended = mode.clone();
            extended.extend_from_slice(b"+r");
            [extended, mode]
        })
        .collect()
}
fn wire_offers(pool: bool) -> Vec<Vec<u8>> {
    let modes = if pool {
        vec![POOL.to_vec()]
    } else {
        protocols()
    };
    let mut offers = with_retention(modes);
    // Advertise the alias at the same priority as the base mode. An
    // explicitly selected v3/v4 must remain ahead of the default.
    if pool {
        offers.insert(0, RETERN_POOL.to_vec());
    } else if let Some(i) = offers.iter().position(|p| p == b"tern-session/2+r") {
        offers.insert(i, RETERN.to_vec());
    }
    offers
}
fn protocols() -> Vec<Vec<u8>> {
    let enabled = |flag| crate::config::var(flag).is_ok_and(|v| v == "1");
    with_history(
        enabled("SESSION_V1"),
        enabled("SESSION_V3"),
        enabled("SESSION_V4"),
    )
}
fn with_history(legacy: bool, cost: bool, history: bool) -> Vec<Vec<u8>> {
    let mut choices = offers(legacy, cost || history);
    if history && !legacy {
        choices.insert(0, HISTORY.to_vec());
    }
    choices
}
fn offers(legacy: bool, cost: bool) -> Vec<Vec<u8>> {
    if legacy {
        vec![ALPN.to_vec()]
    } else if cost {
        vec![ECHO.to_vec(), V2.to_vec(), ALPN.to_vec()]
    } else {
        vec![V2.to_vec(), ALPN.to_vec()]
    }
}
pub fn modern(c: &quinn::Connection) -> Result<bool> {
    Ok(negotiated(c)? != ALPN)
}
pub fn echo(c: &quinn::Connection) -> Result<bool> {
    Ok(matches!(negotiated(c)?, ECHO | HISTORY))
}
pub fn history(c: &quinn::Connection) -> Result<bool> {
    Ok(negotiated(c)? == HISTORY)
}
pub(super) fn selected(c: &quinn::Connection) -> Result<Vec<u8>> {
    let h = c
        .handshake_data()
        .context("missing handshake metadata")?
        .downcast::<quinn::crypto::rustls::HandshakeData>()
        .map_err(|_| anyhow::anyhow!("non-TLS handshake"))?;
    h.protocol.context("missing ALPN")
}
pub fn retention(c: &quinn::Connection) -> Result<bool> {
    let wire = selected(c)?;
    Ok(matches!(wire.as_slice(), RETERN | RETERN_POOL) || wire.ends_with(b"+r"))
}
fn negotiated(c: &quinn::Connection) -> Result<&'static [u8]> {
    let wire = selected(c)?;
    match wire.as_slice() {
        RETERN => return Ok(V2),
        RETERN_POOL => return Ok(POOL),
        _ => {}
    }
    match wire.strip_suffix(b"+r").unwrap_or(&wire) {
        HISTORY => Ok(HISTORY),
        POOL => Ok(POOL),
        ECHO => Ok(ECHO),
        V2 => Ok(V2),
        ALPN => Ok(ALPN),
        _ => bail!("unknown session ALPN"),
    }
}
// Different label from the signature binder. This exporter is never transmitted.
pub fn rotation(c: &quinn::Connection, sid: &[u8; 16]) -> Result<[u8; 32]> {
    let mut t = [0; 32];
    c.export_keying_material(&mut t, b"EXPORTER-tern-session-2-rotation", sid)
        .map_err(|_| anyhow::anyhow!("credential export failed"))?;
    Ok(t)
}
const SCHEME: [u8; 2] = [0, 1];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin {
    ed: [u8; 32],
    fingerprint: [u8; 32],
}
impl std::fmt::Display for Pin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}.{}",
            link::hex(&self.ed),
            link::hex(&self.fingerprint)
        )
    }
}
impl std::str::FromStr for Pin {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let (ed, fp) = s
            .split_once('.')
            .context("expected public pin from retern identity")?;
        let decode = |s: &str| -> Result<[u8; 32]> {
            ensure!(
                s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid pin"
            );
            Ok(link::unhex(s)?.try_into().unwrap())
        };
        Ok(Self {
            ed: decode(ed)?,
            fingerprint: decode(fp)?,
        })
    }
}
fn message(role: &[u8], binder: &[u8; 32], payload: &[u8]) -> Vec<u8> {
    [
        b"tern-session/1 ".as_slice(),
        role,
        &[0],
        binder,
        &Sha256::digest(payload),
    ]
    .concat()
}
impl Pin {
    pub(super) fn from_public(p: &[u8]) -> Self {
        Self {
            ed: p[2..34].try_into().unwrap(),
            fingerprint: Sha256::digest(p).into(),
        }
    }
    pub fn verify(
        &self,
        role: &[u8],
        binder: &[u8; 32],
        payload: &[u8],
        proof: &[u8],
    ) -> Result<()> {
        ensure!(proof.len() == PROOF, "authentication length");
        let (public, sig) = proof.split_at(PUBLIC);
        self.verify_cached(role, binder, payload, public, sig)
    }
    pub fn matches(&self, public: &[u8]) -> bool {
        public.len() == PUBLIC && public[..2] == SCHEME && *self == Self::from_public(public)
    }
    pub fn verify_cached(
        &self,
        role: &[u8],
        binder: &[u8; 32],
        payload: &[u8],
        public: &[u8],
        sig: &[u8],
    ) -> Result<()> {
        ensure!(
            self.matches(public) && sig.len() == SIGNATURE && sig[..2] == SCHEME,
            "untrusted peer identity"
        );
        let msg = message(role, binder, payload);
        UnparsedPublicKey::new(&signature::ED25519, self.ed)
            .verify(&msg, &sig[2..66])
            .map_err(|_| anyhow::anyhow!("invalid Ed25519 proof"))?;
        UnparsedPublicKey::new(&signature::ML_DSA_65, &public[34..])
            .verify(&msg, &sig[66..])
            .map_err(|_| anyhow::anyhow!("invalid ML-DSA proof"))
    }
}

pub struct Identity {
    ed: Ed25519KeyPair,
    pq: PqdsaKeyPair,
    public: Vec<u8>,
}
impl Identity {
    pub fn load(seed: &[u8]) -> Result<Self> {
        ensure!(seed.len() == 64, "invalid private identity");
        let ed = Ed25519KeyPair::from_seed_unchecked(&seed[..32])
            .map_err(|_| anyhow::anyhow!("Ed25519 key"))?;
        let pq = PqdsaKeyPair::from_seed(&signature::ML_DSA_65_SIGNING, &seed[32..])
            .map_err(|_| anyhow::anyhow!("ML-DSA key"))?;
        let public = [
            SCHEME.as_slice(),
            ed.public_key().as_ref(),
            pq.public_key().as_ref(),
        ]
        .concat();
        ensure!(public.len() == PUBLIC, "unexpected public key length");
        Ok(Self { ed, pq, public })
    }
    pub fn pin(&self) -> Pin {
        Pin::from_public(&self.public)
    }
    pub fn sign(&self, role: &[u8], binder: &[u8; 32], payload: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(PROOF);
        out.extend_from_slice(&self.public);
        self.append_signature(role, binder, payload, &mut out)?;
        Ok(out)
    }
    pub fn signature(&self, role: &[u8], binder: &[u8; 32], payload: &[u8]) -> Result<Vec<u8>> {
        let mut sig = Vec::with_capacity(SIGNATURE);
        self.append_signature(role, binder, payload, &mut sig)?;
        Ok(sig)
    }
    fn append_signature(
        &self,
        role: &[u8],
        binder: &[u8; 32],
        payload: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let msg = message(role, binder, payload);
        let start = out.len();
        out.extend(SCHEME);
        out.extend(
            self.ed
                .try_sign(&msg)
                .map_err(|_| anyhow::anyhow!("Ed25519 signing"))?
                .as_ref(),
        );
        out.resize(start + SIGNATURE, 0);
        let size = self
            .pq
            .sign(&msg, &mut out[start + 66..])
            .map_err(|_| anyhow::anyhow!("ML-DSA signing"))?;
        ensure!(size == 3309, "unexpected signature size");
        Ok(())
    }
    pub fn listen(&self, addr: SocketAddr) -> Result<quinn::Endpoint> {
        self.listen_mode(addr, false)
    }
    pub fn listen_mode(&self, addr: SocketAddr, pool: bool) -> Result<quinn::Endpoint> {
        self.listen_with(addr, pool, wire_offers(pool))
    }
    pub(super) fn listen_with(
        &self,
        addr: SocketAddr,
        pool: bool,
        protocols: Vec<Vec<u8>>,
    ) -> Result<quinn::Endpoint> {
        ensure!(!addr.ip().is_unspecified(), "bind a specific interface");
        let provider = link::provider();
        let pk = self
            .ed
            .to_pkcs8v1()
            .map_err(|_| anyhow::anyhow!("TLS key"))?;
        let key = provider
            .key_provider
            .load_private_key(PrivatePkcs8KeyDer::from(pk.as_ref().to_vec()).into())?;
        let spki = key
            .public_key()
            .context("missing raw public key")?
            .as_ref()
            .to_vec();
        let key = rustls::sign::CertifiedKey::new(vec![CertificateDer::from(spki)], key);
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(
                rustls::server::AlwaysResolvesServerRawPublicKeys::new(Arc::new(key)),
            ));
        tls.alpn_protocols = protocols;
        tls.send_tls13_tickets = 0;
        let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
        cfg.transport_config(transport(true, pool)?);
        link::endpoint(addr, V7, Some(cfg))
    }
}

fn transport(server: bool, pool: bool) -> Result<Arc<quinn::TransportConfig>> {
    let mut t = quinn::TransportConfig::default();
    if server {
        link::configure_ack(&mut t, link::ack_delay(V7, link::quick_ack(V7)));
    }
    t.keep_alive_interval(Some(Duration::from_secs(2)));
    t.max_idle_timeout(Some(IDLE_TIMEOUT.try_into()?));
    // Only the server opens PTY streams, after committing the admission.
    let streams = if pool && !server { pool::MAX_SLOTS } else { 1 };
    t.max_concurrent_bidi_streams(streams.into())
        .max_concurrent_uni_streams(u32::from(!pool).into());
    t.mtu_discovery_config(None);
    Ok(Arc::new(t))
}
pub fn dial(addr: SocketAddr, pin: Pin) -> Result<quinn::Endpoint> {
    dial_mode(addr, pin, false)
}
pub fn dial_mode(addr: SocketAddr, pin: Pin, pool: bool) -> Result<quinn::Endpoint> {
    dial_with(addr, pin, pool, wire_offers(pool))
}
pub(super) fn dial_with(
    addr: SocketAddr,
    pin: Pin,
    pool: bool,
    protocols: Vec<Vec<u8>>,
) -> Result<quinn::Endpoint> {
    let mut tls = rustls::ClientConfig::builder_with_provider(link::provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(pin))
        .with_no_client_auth();
    tls.resumption = rustls::client::Resumption::disabled();
    tls.alpn_protocols = protocols;
    let mut cfg = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport(false, pool)?);
    let mut ep = link::endpoint(
        if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        }
        .parse()?,
        V7,
        None,
    )?;
    ep.set_default_client_config(cfg);
    Ok(ep)
}
// RFC 7250. Pin the exact RFC 8410 Ed25519 SubjectPublicKeyInfo. rustls
// verifies TLS CertificateVerify separately, before any session request.
impl ServerCertVerifier for Pin {
    fn requires_raw_public_keys(&self) -> bool {
        true
    }
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let spki = cert.as_ref();
        if chain.is_empty()
            && spki.len() == 44
            && spki[..12] == [0x30, 42, 0x30, 5, 6, 3, 43, 101, 112, 3, 33, 0]
            && spki[12..] == self.ed
        {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("server key mismatch".into()))
        }
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 required".into()))
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature_with_raw_key(
            msg,
            &SubjectPublicKeyInfoDer::from(cert.as_ref()),
            sig,
            &link::provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}
pub fn binder(c: &quinn::Connection) -> Result<[u8; 32]> {
    let mut value = [0; 32];
    c.export_keying_material(&mut value, b"EXPORTER-tern-auth-v1", b"")
        .map_err(|_| anyhow::anyhow!("TLS channel binding failed"))?;
    Ok(value)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_signatures_and_the_channel_are_required() {
        let id = Identity::load(&[9; 64]).unwrap();
        let pin = id.pin();
        let mut proof = id.sign(b"request", &[7; 32], b"test").unwrap();
        pin.verify(b"request", &[7; 32], b"test", &proof).unwrap();
        assert!(pin.verify(b"request", &[8; 32], b"test", &proof).is_err());
        assert!(pin.verify(b"reply", &[7; 32], b"test", &proof).is_err());
        assert!(
            pin.verify(b"request", &[7; 32], b"changed", &proof)
                .is_err()
        );
        for offset in [0, 17, 36, PUBLIC, PUBLIC + 5, PUBLIC + 72] {
            proof[offset] ^= 1;
            assert!(pin.verify(b"request", &[7; 32], b"test", &proof).is_err());
            proof[offset] ^= 1;
        }
    }
}

#[test]
fn cached_identity_still_requires_new_dual_proofs() {
    let me = Identity::load(&[23; 64]).unwrap();
    let other = Identity::load(&[42; 64]).unwrap();
    let mut signature = me.signature(b"resume-client", &[4; 32], b"req").unwrap();
    let pin = me.pin();
    assert_eq!(signature.len(), 3375);
    pin.verify_cached(b"resume-client", &[4; 32], b"req", &me.public, &signature)
        .unwrap();
    assert!(
        pin.verify_cached(b"resume-client", &[5; 32], b"req", &me.public, &signature)
            .is_err()
    );
    assert!(
        pin.verify_cached(
            b"resume-client",
            &[4; 32],
            b"req",
            &other.public,
            &signature
        )
        .is_err()
    );
    for n in [0, 5, 80] {
        signature[n] ^= 1;
        assert!(
            pin.verify_cached(b"resume-client", &[4; 32], b"req", &me.public, &signature)
                .is_err()
        );
        signature[n] ^= 1;
    }
}

#[test]
fn opt_in_requires_both_peers_and_keeps_legacy_fallback() {
    let v3: &[u8] = b"tern-session/3";
    assert_eq!(offers(false, false), [V2, ALPN]);
    assert_eq!(offers(true, true), [ALPN]);
    let find = |a, b| {
        offers(false, a)
            .into_iter()
            .find(|p| offers(false, b).contains(p))
    };
    assert_eq!(find(false, true), Some(V2.to_vec()));
    assert_eq!(find(true, false), Some(V2.to_vec()));
    assert_eq!(find(true, true), Some(v3.to_vec()));
}

#[test]
fn temporal_offer_requires_both_ends_and_keeps_older_choices() {
    assert_eq!(with_history(true, true, true), [ALPN]);
    assert_eq!(with_history(false, false, false), [V2, ALPN]);
    assert_eq!(with_history(false, true, false), [ECHO, V2, ALPN]);
    assert_eq!(with_history(false, false, true), [HISTORY, ECHO, V2, ALPN]);
}

#[test]
fn retention_is_negotiated_per_mode_and_keeps_unmodified_fallbacks() {
    for modes in [
        with_history(false, false, true),
        with_history(true, false, false),
        vec![POOL.to_vec()],
    ] {
        let upgraded = with_retention(modes.clone());
        assert_eq!(upgraded.len(), modes.len() * 2);
        for (pair, old) in upgraded.as_chunks::<2>().0.iter().zip(&modes) {
            assert_eq!(pair[0].strip_suffix(b"+r"), Some(old.as_slice()));
            assert_eq!(&pair[1], old);
        }
        assert_eq!(upgraded.iter().find(|x| modes.contains(x)), modes.first());
    }
}

#[tokio::test]
async fn formal_alpn_selects_the_right_session_and_retention() -> Result<()> {
    let id = Identity::load(&[48; 64])?;
    for pool in [false, true] {
        let listener = id.listen_mode("127.0.0.1:0".parse()?, pool)?;
        let addr = listener.local_addr()?;
        let dialer = dial_mode(addr, id.pin(), pool)?;
        let (client, host) = timeout(Duration::from_secs(5), async {
            tokio::try_join!(
                async { Ok::<_, anyhow::Error>(dialer.connect(addr, "tern.invalid")?.await?) },
                async { Ok::<_, anyhow::Error>(listener.accept().await.unwrap().await?) }
            )
        })
        .await??;
        for c in [&client, &host] {
            let wire = selected(c)?;
            let expected: &[u8] = if pool { b"retern-pool/1" } else { b"retern/1" };
            if pool || protocols().first().is_some_and(|v| v == V2) {
                assert_eq!(wire, expected);
                assert!(retention(c)?);
                assert!(modern(c)?);
            }
            assert_eq!(pooled(c)?, pool);
        }
    }
    Ok(())
}
