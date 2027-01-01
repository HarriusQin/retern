//! Single-use test connection. Exchange the ticket via an authenticated channel (SSH).
use anyhow::{Context, Result, ensure};
use quinn::{
    Connection, Endpoint, RecvStream, SendStream,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use std::{io::Write, net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::timeout;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V2,
    V3,
    V4,
    V5,
    V6,
    V7,
}
impl Version {
    pub fn modern(self) -> bool {
        self != Self::V2
    }
    pub fn conditional(self) -> bool {
        matches!(self, Self::V4 | Self::V5 | Self::V6 | Self::V7)
    }
    pub fn templates(self) -> bool {
        matches!(self, Self::V5 | Self::V6 | Self::V7)
    }
    pub fn guarded(self) -> bool {
        matches!(self, Self::V6 | Self::V7)
    }
    fn alpn(self) -> Vec<u8> {
        match self {
            Self::V2 => b"tern-lab/2",
            Self::V3 => b"tern-lab/3",
            Self::V4 => b"tern-lab/4",
            Self::V5 => b"tern-lab/5",
            Self::V6 => b"tern-lab/6",
            Self::V7 => b"tern-lab/7",
        }
        .to_vec()
    }
    fn ticket(self) -> &'static str {
        match self {
            Self::V2 => "TERN2",
            Self::V3 => "TERN3",
            Self::V4 => "TERN4",
            Self::V5 => "TERN5",
            Self::V6 => "TERN6",
            Self::V7 => "TERN7",
        }
    }
}
pub type Link = (Endpoint, Connection, SendStream, RecvStream);

pub(crate) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    let mut p = aws_lc_rs::default_provider();
    p.kx_groups = vec![aws_lc_rs::kx_group::X25519MLKEM768];
    Arc::new(p)
}
pub fn hex(data: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(2 * data.len());
    for &b in data {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}
pub(crate) fn unhex(s: &str) -> Result<Vec<u8>> {
    ensure!(
        s.is_ascii() && s.len().is_multiple_of(2) && s.len() < 4096,
        "ticket length"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| Ok(u8::from_str_radix(&s[i..i + 2], 16)?))
        .collect()
}
/// Each lab endpoint owns one UDP port and one session. A non-empty CID
/// lets Quinn route rebinding and path migration. This selects only IDs
/// issued locally, never the first client-chosen Initial destination ID.
pub(crate) fn endpoint(
    addr: SocketAddr,
    version: Version,
    server: Option<quinn::ServerConfig>,
) -> Result<Endpoint> {
    // Quinn 0.11.19 counts 2^32 possible four-byte IDs in a usize.
    if !version.conditional() || usize::BITS <= 32 || crate::config::var_os("DEFAULT_CID").is_some()
    {
        return Ok(match server {
            Some(config) => Endpoint::server(config, addr)?,
            None => Endpoint::client(addr)?,
        });
    }
    let mut config = quinn::EndpointConfig::default();
    config.cid_generator(|| Box::new(quinn_proto::RandomConnectionIdGenerator::new(4)));
    // Purely random IDs have no cheap rejection filter for unknown IDs.
    // This endpoint is disposable, so keep reset replies infrequent.
    config.min_reset_interval(Duration::from_secs(1));
    Ok(Endpoint::new(
        config,
        server,
        std::net::UdpSocket::bind(addr)?,
        Arc::new(quinn::TokioRuntime),
    )?)
}

pub async fn listen(addr: SocketAddr, version: Version) -> Result<Link> {
    ensure!(!addr.ip().is_unspecified(), "bind a specific interface");
    let key = rcgen::generate_simple_self_signed(vec!["tern.invalid".into()])?;
    let der = key.cert.der().clone();
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![der.clone()],
            PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
        )?;
    tls.alpn_protocols = vec![version.alpn()];
    tls.send_tls13_tickets = 0;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    config.transport_config(transport(ack_delay(version, quick_ack(version))));
    let ep = endpoint(addr, version, Some(config))?;
    let mut token = [0; 32];
    getrandom::fill(&mut token).map_err(|_| anyhow::anyhow!("randomness"))?;
    println!(
        "{} {} {} {}",
        version.ticket(),
        ep.local_addr()?,
        hex(&der),
        hex(&token)
    );
    std::io::stdout().flush()?;
    timeout(Duration::from_secs(30), async {
        let conn = ep.accept().await.context("endpoint")?.await?;
        ep.set_server_config(None);
        let (tx, mut rx) = conn.accept_bi().await?;
        let mut got = [0; 32];
        rx.read_exact(&mut got).await?;
        ensure!(got == token, "ticket mismatch");
        Ok((ep, conn, tx, rx))
    })
    .await?
}
pub async fn connect(ticket: &str) -> Result<(Link, Version)> {
    let v: Vec<_> = ticket.split_whitespace().collect();
    ensure!(v.len() == 4, "expected a ReTern ticket on stdin");
    let version = [
        Version::V2,
        Version::V3,
        Version::V4,
        Version::V5,
        Version::V6,
        Version::V7,
    ]
    .into_iter()
    .find(|ver| ver.ticket() == v[0])
    .context("unknown ticket version")?;
    let addr: SocketAddr = v[1].parse()?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(unhex(v[2])?))?;
    let mut tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![version.alpn()];
    tls.resumption = rustls::client::Resumption::disabled();
    let local = if addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let mut ep = endpoint(local.parse()?, version, None)?;
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    config.transport_config(transport(None));
    ep.set_default_client_config(config);
    let conn = ep.connect(addr, "tern.invalid")?.await?;
    let (mut tx, rx) = conn.open_bi().await?;
    tx.write_all(&unhex(v[3])?).await?;
    Ok(((ep, conn, tx, rx), version))
}

pub fn quick_ack(version: Version) -> bool {
    version == Version::V7 && crate::config::var("QUICK_ACK").is_ok_and(|v| v == "1")
}
pub(crate) fn ack_delay(version: Version, quick: bool) -> Option<Duration> {
    version.modern().then(|| {
        Duration::from_millis(if quick && version == Version::V7 {
            15
        } else {
            40
        })
    })
}

// Short interactive sessions on an overlay: avoid padded PMTU probes.
fn transport(delay: Option<Duration>) -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    configure_ack(&mut t, delay);
    t.mtu_discovery_config(None);
    t.keep_alive_interval(Some(Duration::from_secs(10)));
    Arc::new(t)
}
pub(crate) fn configure_ack(t: &mut quinn::TransportConfig, delay: Option<Duration>) {
    if let Some(d) = delay {
        let mut ack = quinn::AckFrequencyConfig::default();
        ack.max_ack_delay(Some(d));
        t.ack_frequency_config(Some(ack));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_v7_can_request_a_shorter_quic_ack_delay() {
        for version in [
            Version::V2,
            Version::V3,
            Version::V4,
            Version::V5,
            Version::V6,
            Version::V7,
        ] {
            let normal = version.modern().then(|| Duration::from_millis(40));
            assert_eq!(ack_delay(version, false), normal);
            assert_eq!(
                ack_delay(version, true),
                if version == Version::V7 {
                    Some(Duration::from_millis(15))
                } else {
                    normal
                }
            );
        }
    }
    #[test]
    fn frame_hex_matches_every_octet() {
        let bytes: Vec<_> = (0..=255).collect();
        assert_eq!(
            hex(&bytes),
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        assert_eq!(hex(&[]), "");
    }
}
