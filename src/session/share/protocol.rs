//! retern/2 authenticates once. Each additional stream asks for one
//! attachment. Capabilities describe wire syntax, never local policy.
use super::*;
use hub::Request;
use quinn::{Connection, RecvStream, SendStream};

pub(super) const V2: &[u8] = b"retern/2";
pub(super) const LITERAL: u8 = 1;
pub(super) fn offers() -> Vec<Vec<u8>> {
    vec![V2.to_vec(), ALPN.to_vec()]
}
fn domains(v2: bool) -> (&'static [u8], &'static [u8]) {
    if v2 {
        (b"retern/2 client", b"retern/2 server")
    } else {
        (b"share-client", b"share-server")
    }
}

impl Request {
    pub(super) fn encode(&self, name: &str, compact: bool) -> Vec<u8> {
        let mut data = vec![self.mode];
        if !compact || self.mode == b'C' {
            data.extend(self.session);
            data.extend(self.lease);
        }
        data.push(name.len() as u8);
        data.extend(name.as_bytes());
        data
    }
    pub(super) async fn read(
        rx: &mut (impl AsyncRead + Unpin),
        compact: bool,
    ) -> Result<(Self, String)> {
        let mode = rx.read_u8().await?;
        ensure!(
            matches!(mode, b'A' | b'R' | b'T' | b'C'),
            "invalid attachment operation"
        );
        let mut req = Self::first(mode);
        if !compact || mode == b'C' {
            rx.read_exact(&mut req.session).await?;
            rx.read_exact(&mut req.lease).await?;
        }
        let n = rx.read_u8().await? as usize;
        ensure!((1..=40).contains(&n), "bad session name");
        let mut name = vec![0; n];
        rx.read_exact(&mut name).await?;
        let name = String::from_utf8(name)?;
        valid_name(&name)?;
        Ok((req, name))
    }
}

pub(super) struct Stream {
    pub tx: SendStream,
    pub rx: RecvStream,
}
impl Stream {
    pub async fn role(&mut self) -> Result<u8> {
        let role = self.rx.read_u8().await?;
        ensure!(matches!(role, b'W' | b'R'), "session access denied");
        Ok(role)
    }
    pub async fn open(c: &Connection, req: &Request, name: &str) -> Result<Self> {
        let (mut tx, rx) = c.open_bi().await?;
        tx.write_all(&req.encode(name, true)).await?;
        Ok(Self { tx, rx })
    }
}

pub(super) struct Peer {
    pub pin: Pin,
    pub caps: u8,
    pub v2: bool,
}
pub(super) async fn initiate(
    c: &Connection,
    identity: &Identity,
    server: Pin,
    req: &Request,
    name: &str,
) -> Result<(Peer, Stream)> {
    let v2 = auth::selected(c)? == V2;
    let binder = auth::binder(c)?;
    let (client_domain, server_domain) = domains(v2);
    let (mut tx, mut rx) = c.open_bi().await?;
    let mut data = req.encode(name, v2);
    if v2 {
        data.push(LITERAL);
    }
    data.extend(identity.sign(client_domain, &binder, &data)?);
    tx.write_all(&data).await?;
    let caps = if v2 {
        let mut byte = [0];
        rx.read_exact(&mut byte).await?;
        ensure!(byte[0] & !LITERAL == 0, "unsupported capabilities");
        data.extend(byte);
        byte[0]
    } else {
        0
    };
    let mut proof = vec![0; auth::PROOF];
    rx.read_exact(&mut proof).await?;
    server.verify(server_domain, &binder, &Sha256::digest(&data), &proof)?;
    tx.write_all(b"Y").await?;
    Ok((
        Peer {
            pin: server,
            caps,
            v2,
        },
        Stream { tx, rx },
    ))
}

pub(super) async fn accept(
    c: &Connection,
    identity: &Identity,
) -> Result<(Peer, Stream, Request, String)> {
    let v2 = auth::selected(c)? == V2;
    let binder = auth::binder(c)?;
    let (client_domain, server_domain) = domains(v2);
    let (mut tx, mut rx) = c.accept_bi().await?;
    let (req, name) = Request::read(&mut rx, v2).await?;
    let mut data = req.encode(&name, v2);
    let caps = if v2 {
        let mut byte = [0];
        rx.read_exact(&mut byte).await?;
        data.extend(byte);
        byte[0] & LITERAL
    } else {
        0
    };
    let mut proof = vec![0; auth::PROOF];
    rx.read_exact(&mut proof).await?;
    let pin = Pin::from_public(&proof[..auth::PUBLIC]);
    pin.verify(client_domain, &binder, &data, &proof)?;
    data.extend(proof);
    let mut reply = Vec::new();
    if v2 {
        data.push(caps);
        reply.push(caps);
    }
    reply.extend(identity.sign(server_domain, &binder, &Sha256::digest(&data))?);
    tx.write_all(&reply).await?;
    let mut commit = [0];
    rx.read_exact(&mut commit).await?;
    ensure!(commit == *b"Y", "client did not confirm");
    Ok((Peer { pin, caps, v2 }, Stream { tx, rx }, req, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn compact_open_omits_only_unused_fields() {
        for mode in *b"ATRC" {
            let mut req = Request::first(mode);
            if mode == b'C' {
                req.session = [4; 16];
                req.lease = [7; 16];
            }
            for compact in [true, false] {
                let wire = req.encode("work", compact);
                assert_eq!(wire.len(), if compact && mode != b'C' { 6 } else { 38 });
                let (got, name) = Request::read(&mut &wire[..], compact).await.unwrap();
                assert_eq!(
                    (got.mode, got.session, got.lease),
                    (mode, req.session, req.lease)
                );
                assert_eq!(name, "work");
            }
        }
        for invalid in [b"S\x01x".as_slice(), b"A\x02..", b"A\x00", b"C\x01x"] {
            assert!(Request::read(&mut &invalid[..], true).await.is_err());
        }
    }
}
