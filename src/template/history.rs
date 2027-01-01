//! Native session v4 only. References reconstruct an ordinary grid patch,
//! including its explicit target and the original, possibly non-unit interval.
use super::{MAX, Reader, Result, ensure, put};

pub fn is_history(packet: &[u8]) -> bool {
    matches!(
        packet.first(),
        Some(0x00..=0x07 | 0x0a..=0x0f | 0x14..=0x16)
    )
}
pub struct Header {
    pub target: u64,
    pub base: u64,
    pub source: u64,
}

pub struct Delta<'a> {
    pub target: u64,
    pub base: u64,
    pub kind: u8,
    pub payload: &'a [u8],
}
pub fn delta(raw: &[u8]) -> Result<Option<Delta<'_>>> {
    if raw.len() > MAX || !matches!(raw.first(), Some(0x30 | 0x40..=0x4f)) {
        return Ok(None);
    }
    let kind = raw[0];
    let mut r = Reader(&raw[1..]);
    let target = r.num()?;
    ensure!(target > 1, "history target");
    let base = if kind == 0x30 { r.num()? } else { target - 1 };
    ensure!(base > 0 && base < target, "history base");
    Ok(Some(Delta {
        target,
        base,
        kind,
        payload: r.0,
    }))
}

pub struct Splice<'a> {
    pub start: usize,
    pub remove: usize,
    pub insert: &'a [u8],
}

pub fn reference(n: u64, base: u64, age: u64, edit: Option<Splice<'_>>) -> Vec<u8> {
    // The tag's low nibble selects a one-byte guard only for ages 1–4.
    let tag = match (edit.is_some(), n - base, age) {
        (true, ..) => 0x16,
        (false, 1, 1..=8) => age as u8 - 1,
        (false, 1, 9..=14) => age as u8 + 1,
        (false, 1, _) => 0x14,
        _ => 0x15,
    };
    let mut out = Vec::with_capacity(16 + edit.as_ref().map_or(0, |e| e.insert.len()));
    out.push(tag);
    put(&mut out, n);
    if tag >= 0x14 {
        put(&mut out, age);
    }
    if tag >= 0x15 {
        put(&mut out, n - base);
    }
    if let Some(e) = edit {
        put(&mut out, e.start as u64);
        put(&mut out, e.remove as u64);
        out.extend_from_slice(e.insert);
    }
    out
}
fn read(r: &mut Reader<'_>) -> Result<Header> {
    let kind = r.byte()?;
    let target = r.num()?;
    let age = match kind {
        0..=7 => u64::from(kind) + 1,
        0x0a..=0x0f => u64::from(kind) - 1,
        0x14..=0x16 => r.num()?,
        _ => anyhow::bail!("history opcode"),
    };
    let gap = if kind >= 0x15 { r.num()? } else { 1 };
    ensure!(
        gap > 0 && gap <= age && age < 128 && age < target,
        "history dependency"
    );
    Ok(Header {
        target,
        base: target - gap,
        source: target - age,
    })
}
pub fn header(packet: &[u8]) -> Result<Header> {
    read(&mut Reader(packet))
}
pub fn expand(packet: &[u8], kind: u8, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(packet.len() <= MAX && payload.len() <= MAX, "history size");
    let mut r = Reader(packet);
    let h = read(&mut r)?;
    ensure!(
        kind == 0x30 || (matches!(kind, 0x40..=0x4f) && h.base == h.target - 1),
        "history kind"
    );
    let mut raw = Vec::with_capacity(payload.len() + 21);
    raw.push(kind);
    put(&mut raw, h.target);
    if kind == 0x30 {
        put(&mut raw, h.base);
    }
    if packet[0] == 0x16 {
        let start = r.bounded(payload.len())?;
        let remove = r.bounded(payload.len() - start)?;
        ensure!(
            raw.len() + payload.len() - remove + r.0.len() <= MAX,
            "history splice size"
        );
        raw.extend_from_slice(&payload[..start]);
        raw.extend_from_slice(r.0);
        raw.extend_from_slice(&payload[start + remove..]);
    } else {
        ensure!(
            r.0.is_empty() && raw.len() + payload.len() <= MAX,
            "history payload"
        );
        raw.extend_from_slice(payload);
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_every_age_and_interval_across_varint_boundaries() {
        for n in [128, 129, 16384, u64::MAX] {
            for age in 1..=127 {
                for gap in [1, 2, 19] {
                    if age >= n || gap >= n || age < gap {
                        continue;
                    }
                    let body = reference(n, n - gap, age, None);
                    assert!(is_history(&body));
                    let h = header(&body).unwrap();
                    assert_eq!((h.target, h.base, h.source), (n, n - gap, n - age));
                    let raw = expand(&body, 0x30, &[0; 5]).unwrap();
                    assert_eq!(crate::header(&raw).unwrap(), (n, n - gap));
                    let mut extra = body;
                    extra.push(1);
                    assert!(expand(&extra, 0x30, &[0; 5]).is_err());
                }
            }
        }
    }

    #[test]
    fn impossible_sources_and_splices_are_rejected() {
        for packet in [
            &[0, 1][..],
            &[0x14, 3, 255],
            &[0x15, 10, 1, 0],
            &[0x16, 8, 1, 1, 255],
            &[0x16, 8, 1, 1, 2, 20],
        ] {
            assert!(expand(packet, 0x30, b"ab").is_err());
        }
        let body = reference(24, 20, 12, None);
        assert!(expand(&body, 0x40, b"x").is_err());
    }
}
