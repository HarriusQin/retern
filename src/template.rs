//! Experimental v5 datagram templates. All reconstruction is over canonical
//! uncompressed v4 bytes, before ordinary state validation. One cache per peer.
use super::{Reader, Result, ensure, put};

const COUNT: usize = 8;
const MAX: usize = 4096;
const PATCHES: usize = 4;

#[derive(Default)]
struct Slot {
    n: u64,
    acked: bool,
    bytes: Vec<u8>,
}
#[derive(Default)]
pub struct Cache([Slot; COUNT]);

pub fn is_reference(data: &[u8]) -> bool {
    matches!(data.first(), Some(0x50..=0x5b))
}

pub fn header(data: &[u8]) -> Result<(u64, u64)> {
    if !is_reference(data) {
        return super::header(data);
    }
    let n = Reader(&data[1..]).num()?;
    ensure!(n > 1, "invalid template target");
    Ok((n, n - 1))
}

pub fn uses_input(data: &[u8]) -> bool {
    matches!(
        data.first(),
        Some(0x5c | 0x5e | 0x5f | 0x60..=0x6b | 0x70..=0x7b | 0x80..=0x8b | 0x90..=0x9b)
    )
}

pub fn known_header(data: &[u8]) -> Result<(u64, u64)> {
    if !uses_input(data) {
        return header(data);
    }
    let n = Reader(&data[1..]).num()?;
    ensure!(n > 1, "invalid input reference");
    Ok((n, n - 1))
}

// Two complete, deterministic edits. The sender compares the resulting
// screen, including styles, row identities and cursor, with the real PTY.
pub fn direct(old: &super::Screen, new: &super::Screen, input: &[u8]) -> Option<Vec<u8>> {
    if !(2..=128).contains(&input.len()) || old.n.checked_add(1) != Some(new.n) {
        return None;
    }
    // Both screens passed Encoder::replace. Compare the exact effect of a
    // default-paint overwrite, without building and revalidating a third grid.
    let (x, y, visible) = old.cursor;
    let y_index = y as usize;
    let width = old.rows.get(y_index)?.cells.len();
    if old.n == 0
        || old.alt != new.alt
        || old.rows.len() != new.rows.len()
        || !input.iter().all(|b| (32..=126).contains(b))
    {
        return None;
    }
    let (kind, from) = if old.cursor == new.cursor {
        (0x5f, (x as usize).checked_sub(input.len())?)
    } else if new.cursor == (x.checked_add(input.len() as u16)?, y, visible) {
        (0x5e, x as usize)
    } else {
        return None;
    };
    let end = from + input.len();
    if end >= width {
        return None;
    }
    for (i, (a, b)) in old.rows.iter().zip(&new.rows).enumerate() {
        if a.id != b.id || a.cells.len() != width || b.cells.len() != width {
            return None;
        }
        if i != y_index {
            if !std::sync::Arc::ptr_eq(&a.cells, &b.cells) && a.cells != b.cells {
                return None;
            }
        } else if a.cells[..from] != b.cells[..from]
            || a.cells[end..] != b.cells[end..]
            || b.cells[from..end].iter().zip(input).any(|(cell, &ch)| {
                cell.width != 1 || cell.wire_style() != 0 || cell.text.as_bytes() != [ch]
            })
        {
            return None;
        }
    }
    let mut packet = vec![kind];
    put(&mut packet, new.n);
    Some(packet)
}
pub fn expand_direct(packet: &[u8], old: &super::Screen, input: &[u8]) -> Result<Option<Vec<u8>>> {
    ensure!(matches!(packet.first(), Some(0x5e | 0x5f)), "block tag");
    let mut r = Reader(&packet[1..]);
    let n = r.num()?;
    ensure!(r.0.is_empty() && n > 1 && n - 1 == old.n, "block target");
    if !(2..=128).contains(&input.len()) || !input.iter().all(|b| (32..=126).contains(b)) {
        return Ok(None);
    }
    let (x, y, _) = old.cursor;
    let w = old
        .rows
        .get(y as usize)
        .ok_or_else(|| anyhow::anyhow!("missing block row"))?
        .cells
        .len();
    let mut out = Vec::with_capacity(input.len() + 24);
    if packet[0] == 0x5e {
        if x as usize + input.len() >= w {
            return Ok(None);
        }
        out.push(0x4a);
        put(&mut out, n);
        put(&mut out, x as u64 + input.len() as u64);
        put(&mut out, y.into());
    } else {
        if (x as usize) < input.len() {
            return Ok(None);
        }
        out.push(0x40);
        put(&mut out, n);
        let gap = y as usize * w + x as usize - input.len();
        if gap > 30 {
            out.push(31);
            put(&mut out, gap as u64);
        } else if gap != 0 {
            out.push(gap as u8);
        }
    }
    out.extend(input.iter().map(|b| 0x80 | b));
    out.push(0);
    Ok(Some(out))
}

pub struct Choice {
    pub packet: Option<Vec<u8>>,
    /// Cost without using the current input, including any supplied prices.
    pub v5_len: usize,
    pub fallback: Option<Vec<u8>>,
}

// Strip the target and the implied base, retaining the original opcode.
// A skip, interval repair, snapshot or echo can never become a dependency.
pub fn normalize(raw: &[u8]) -> Result<Option<Vec<u8>>> {
    if raw.len() > MAX || !matches!(raw.first(), Some(0x30 | 0x40..=0x4f)) {
        return Ok(None);
    }
    let (n, base) = super::header(raw)?;
    if n <= 1 || n - 1 != base {
        return Ok(None);
    }
    let mut r = Reader(&raw[1..]);
    r.num()?;
    if raw[0] == 0x30 {
        r.num()?;
    }
    let mut bytes = Vec::with_capacity(r.0.len() + 1);
    bytes.push(raw[0]);
    bytes.extend_from_slice(r.0);
    Ok(Some(bytes))
}

struct Prediction<'a> {
    recent: &'a [u8],
    older: Option<&'a [u8]>,
}
impl Prediction<'_> {
    fn at(&self, i: usize) -> u8 {
        let b = self.recent[i];
        self.older
            .map_or(b, |a| b.wrapping_add(b.wrapping_sub(a[i])))
    }
}

impl Cache {
    fn slot(&self, n: u64) -> Option<&Slot> {
        let s = &self.0[n as usize % COUNT];
        (s.n == n && !s.bytes.is_empty()).then_some(s)
    }
    fn store(&mut self, n: u64, bytes: Vec<u8>) {
        self.0[n as usize % COUNT] = Slot {
            n,
            bytes,
            acked: false,
        };
    }
    pub fn ack(&mut self, n: u64) {
        let s = &mut self.0[n as usize % COUNT];
        if s.n == n {
            s.acked = true;
        }
    }
    // After a repair we do not know which representation the peer applied.
    pub fn invalidate(&mut self, n: u64) {
        let s = &mut self.0[n as usize % COUNT];
        if s.n == n {
            *s = Slot::default();
        }
    }
    fn prediction(&self, n: u64, tag: u8, sending: bool) -> Option<Prediction<'_>> {
        let lag = u64::from(tag & 7) + 1;
        let get = |age| {
            let s = self.slot(n.checked_sub(age)?)?;
            (!sending || s.acked).then_some(s.bytes.as_slice())
        };
        let recent = get(lag)?;
        let older = if tag >= 0x58 {
            let a = get(2 * lag)?;
            if a.len() != recent.len() {
                return None;
            }
            Some(a)
        } else {
            None
        };
        Some(Prediction { recent, older })
    }
    /// Called only for a new datagram. Compare with the already packed body.
    pub fn offer(&mut self, raw: &[u8], wire: usize) -> Result<Option<Vec<u8>>> {
        Ok(self.offer_known(raw, wire, &[])?.packet)
    }
    /// The v5 winner is measured separately, with identical source bytes and history.
    pub fn offer_known(&mut self, raw: &[u8], wire: usize, input: &[u8]) -> Result<Choice> {
        self.offer_priced(raw, wire, input, |_| 0)
    }
    /// Price every candidate before pruning it. Shared checkpoint charges
    /// cancel when the ordinary representation must carry them too.
    pub fn offer_priced(
        &mut self,
        raw: &[u8],
        wire: usize,
        input: &[u8],
        price: impl Fn(u8) -> usize,
    ) -> Result<Choice> {
        let Some(bytes) = normalize(raw)? else {
            return Ok(Choice {
                packet: None,
                v5_len: wire,
                fallback: None,
            });
        };
        let n = Reader(&raw[1..]).num()?;
        let mut best = self.best(n, &bytes, wire, None, &price);
        let v5_len = best.as_ref().map_or(wire, |p| p.len() + price(p[0]));
        let mut fallback = None;
        if let [key @ 32..=126] = input
            && matches!(bytes[0], 0x40..=0x4f)
            && let Some(winner) = self.best(n, &bytes, v5_len, Some(*key), &price)
        {
            fallback = best.replace(winner);
        } else if (2..=128).contains(&input.len())
            && let Some(pos) = bytes[1..].windows(input.len()).position(|w| w == input)
        {
            let at = 1 + pos;
            let mut packet = vec![0x5c];
            put(&mut packet, n);
            put(&mut packet, at as u64);
            if (packet.len() + bytes.len() - input.len()).saturating_add(price(0x5c)) < v5_len {
                packet.extend_from_slice(&bytes[..at]);
                packet.extend_from_slice(&bytes[at + input.len()..]);
                fallback = best.replace(packet);
            }
        }
        self.store(n, bytes);
        Ok(Choice {
            packet: best,
            v5_len,
            fallback,
        })
    }
    fn best(
        &self,
        n: u64,
        bytes: &[u8],
        mut budget: usize,
        key: Option<u8>,
        price: &impl Fn(u8) -> usize,
    ) -> Option<Vec<u8>> {
        let mut best = None;
        let mut candidate = Vec::with_capacity(24);
        'tags: for tag in 0x50..=0x5b {
            let Some(p) = self.prediction(n, tag, true) else {
                continue;
            };
            if p.recent.len() != bytes.len() {
                continue;
            }
            candidate.clear();
            let at = if let Some(ch) = key {
                let Some(index) = (1..bytes.len().min(5))
                    .find(|&i| bytes[i] == (ch | (p.at(i) & 128)) && p.at(i) != bytes[i])
                else {
                    continue;
                };
                index
            } else {
                0
            };
            candidate.push(tag + 16 * at as u8);
            put(&mut candidate, n);
            if candidate.len() >= budget {
                break;
            }
            let fee = price(candidate[0]);
            let available = budget.saturating_sub(fee);
            if candidate.len() >= available {
                continue;
            }
            let (mut cursor, mut edits) = (0, 0);
            for (i, &b) in bytes.iter().enumerate() {
                if (i != at || key.is_none()) && b != p.at(i) {
                    edits += 1;
                    if edits > PATCHES {
                        continue 'tags;
                    }
                    put(&mut candidate, (i - cursor) as u64);
                    candidate.push(b);
                    if candidate.len() >= available {
                        continue 'tags;
                    }
                    cursor = i + 1;
                }
            }
            budget = candidate.len() + fee;
            best = Some(candidate.clone());
            if edits == 0 && fee == 0 {
                break;
            }
        }
        best
    }
    /// Index only a successfully applied original state or restored state.
    pub fn remember(&mut self, raw: &[u8]) -> Result<()> {
        if let Some(bytes) = normalize(raw)? {
            self.store(Reader(&raw[1..]).num()?, bytes);
        }
        Ok(())
    }
    /// Caller must first establish that the local state is exactly n-1.
    pub fn expand(&self, packet: &[u8]) -> Result<Option<Vec<u8>>> {
        ensure!(is_reference(packet), "template opcode");
        self.expand_known(packet, &[])
    }
    /// Missing context is recoverable. No state is changed on failure.
    pub fn expand_known(&self, packet: &[u8], input: &[u8]) -> Result<Option<Vec<u8>>> {
        ensure!(
            is_reference(packet) || (uses_input(packet) && !matches!(packet[0], 0x5e | 0x5f)),
            "template opcode"
        );
        let mut r = Reader(&packet[1..]);
        let n = r.num()?;
        ensure!(n > 1, "template number");
        if packet[0] == 0x5c {
            if !(2..=128).contains(&input.len()) {
                return Ok(None);
            }
            let at = r.bounded(MAX)?;
            ensure!(
                at > 0 && at <= r.0.len() && r.0.len() + input.len() <= MAX,
                "invalid input splice"
            );
            let mut bytes = r.0[..at].to_vec();
            bytes.extend_from_slice(input);
            bytes.extend_from_slice(&r.0[at..]);
            return restore(n, &bytes);
        }
        let tag = 0x50 | (packet[0] & 15);
        let at = usize::from((packet[0] - tag) / 16);
        let lag = u64::from(tag & 7) + 1;
        ensure!(
            n > if tag >= 0x58 { 2 * lag } else { lag },
            "impossible template age"
        );
        let Some(p) = self.prediction(n, tag, false) else {
            // A cache miss is treated as a lost datagram. Do not ACK it.
            return Ok(None);
        };
        let mut bytes: Vec<_> = (0..p.recent.len()).map(|i| p.at(i)).collect();
        if uses_input(packet) {
            let [ch @ 32..=126] = input else {
                return Ok(None);
            };
            ensure!(bytes.len() > at, "short input template");
            bytes[at] = ch | (bytes[at] & 128);
        }
        let mut cursor = 0u64;
        for _ in 0..PATCHES {
            if r.0.is_empty() {
                break;
            }
            let pos = cursor
                .checked_add(r.num()?)
                .ok_or_else(|| anyhow::anyhow!("patch overflow"))?;
            ensure!(pos < bytes.len() as u64, "patch offset");
            ensure!(
                !uses_input(packet) || pos != at as u64,
                "overwritten input prediction"
            );
            bytes[pos as usize] = r.byte()?;
            cursor = pos + 1;
        }
        ensure!(r.0.is_empty(), "too many patches");
        ensure!(
            !uses_input(packet) || matches!(bytes[0], 0x40..=0x4f),
            "invalid input template"
        );
        restore(n, &bytes)
    }
}
fn restore(n: u64, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    ensure!(matches!(bytes[0], 0x30 | 0x40..=0x4f), "template kind");
    let mut raw = vec![bytes[0]];
    put(&mut raw, n);
    if bytes[0] == 0x30 {
        put(&mut raw, n - 1);
    }
    raw.extend_from_slice(&bytes[1..]);
    ensure!(
        raw.len() <= MAX && super::header(&raw)? == (n, n - 1),
        "restored header"
    );
    Ok(Some(raw))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn sample(n: u64, byte: u8) -> Vec<u8> {
        let mut raw = vec![0x30];
        put(&mut raw, n);
        put(&mut raw, n - 1);
        raw.extend([byte; 20]);
        raw
    }

    #[test]
    fn rank_after_adding_the_guard() {
        let mut c = Cache::default();
        for (n, v) in [(2, 48), (5, 46), (6, 47)] {
            c.offer(&sample(n, v), 20).unwrap();
            c.ack(n);
        }
        // 0x54 and 0x58 both predict exactly. Only the latter has a short guard.
        let chosen = c
            .offer_priced(
                &sample(7, 48),
                20,
                &[],
                |kind| if kind == 0x54 { 2 } else { 1 },
            )
            .unwrap();
        assert_eq!(chosen.packet.unwrap(), [0x58, 7]);
        assert_eq!(chosen.v5_len, 3);

        let old = b"\x49\x02A\x1f\x80\x01Z\0";
        let new = b"\x49\x03B\x1f\x80\x01Z\0";
        let mut c = Cache::default();
        c.offer(old, 8).unwrap();
        c.ack(2);
        let chosen = c.offer_priced(new, 8, b"B", |_| 5).unwrap();
        assert_eq!(chosen.v5_len, 8);
        assert_eq!(chosen.packet.unwrap(), [0x60, 3]);
    }

    #[test]
    fn references_need_exact_acks_and_expire_by_sequence() {
        let mut c = Cache::default();
        assert!(c.offer(&sample(2, 40), 9).unwrap().is_none());
        assert!(c.offer(&sample(3, 40), 9).unwrap().is_none());
        c.ack(3);
        c.invalidate(3);
        c.ack(3);
        assert!(c.offer(&sample(4, 40), 9).unwrap().is_none());
        c.ack(4);
        assert_eq!(c.offer(&sample(12, 40), 9).unwrap().unwrap(), [0x57, 12]);
        assert!(c.offer(&sample(13, 40), 9).unwrap().is_none());
    }

    #[test]
    fn patched_reference_round_trips_varint_changes_and_chains() {
        let (mut tx, mut rx) = (Cache::default(), Cache::default());
        for n in 126..132 {
            let mut raw = sample(n, 41);
            raw.extend([44; 256]);
            raw[5] = n as u8;
            raw.push(n as u8);
            let choice = tx.offer(&raw, 30).unwrap();
            let out = match choice {
                Some(packet) => {
                    assert_eq!(header(&packet).unwrap(), (n, n - 1));
                    rx.expand(&packet).unwrap().unwrap()
                }
                None => {
                    assert_eq!(n, 126);
                    raw.clone()
                }
            };
            assert_eq!(out, raw);
            rx.remember(&out).unwrap();
            tx.ack(n);
        }
    }

    #[test]
    fn linear_prediction_requires_both_sources_and_strict_improvement() {
        let mut c = Cache::default();
        c.offer(&sample(2, 45), 20).unwrap();
        c.offer(&sample(3, 46), 20).unwrap();
        c.ack(3);
        assert!(c.offer(&sample(4, 47), 20).unwrap().is_none());
        c.ack(4);
        let p = c.offer(&sample(5, 48), 20).unwrap().unwrap();
        assert_eq!(p, [0x58, 5]);
        assert_eq!(c.expand(&p).unwrap().unwrap(), sample(5, 48));
        c.ack(5);
        assert!(c.offer(&sample(6, 49), 2).unwrap().is_none());
        assert!(c.offer(&[0x30, 7, 4, 0], 50).unwrap().is_none());
    }

    #[test]
    fn malformed_or_missing_references_never_create_a_template() {
        let mut c = Cache::default();
        assert!(c.expand(&[0x50, 3]).unwrap().is_none());
        c.remember(&sample(2, 1)).unwrap();
        for bad in [
            &[0x50, 3, 127, 1][..],
            &[0x50, 3, 1],
            &[0x50, 3, 0, 0x31],
            &[0x50, 3, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1],
            &[0x50, 0],
            &[0x57, 4],
            &[0x50, 0x83, 0],
            &[0x5c, 3],
            &[0x50, 3, 255, 255, 255, 255, 255, 255, 255, 255, 255, 1, 1],
        ] {
            assert!(c.expand(bad).is_err(), "{bad:?}");
        }
        assert!(c.expand(&[0x58, 3]).unwrap().is_none());
        assert_eq!(c.expand(&[0x50, 3]).unwrap().unwrap(), sample(3, 1));
    }
}
#[cfg(test)]
mod input_tests {
    use super::*;
    #[test]
    fn splice_is_exact_bound_to_one_target_and_strictly_shorter() {
        let mut tx = Cache::default();
        let rx = Cache::default();
        let raw = b"\x4a\x80\x01\x20\x03hello world\0";
        let choice = tx.offer_known(raw, raw.len(), b"hello world").unwrap();
        let data = choice.packet.unwrap();
        assert_eq!(data[0], 0x5c);
        assert_eq!(known_header(&data).unwrap(), (128, 127));
        assert_eq!(
            rx.expand_known(&data, b"hello world").unwrap().unwrap(),
            raw
        );
        assert!(rx.expand_known(&data, b"").unwrap().is_none());
        assert!(rx.expand_known(&[0x5c, 2, 255, 1, 0x40], b"hello").is_err());
        assert!(
            Cache::default()
                .offer_known(raw, 4, b"hello world")
                .unwrap()
                .packet
                .is_none()
        );
        assert!(
            Cache::default()
                .offer_known(raw, raw.len(), b"masked")
                .unwrap()
                .packet
                .is_none()
        );
    }
    #[test]
    fn omit_unpredictable_key_from_prior_template() {
        let (mut tx, mut rx) = (Cache::default(), Cache::default());
        let old = b"\x49\x02A\x1f\x80\x01Z\0";
        let new = b"\x49\x03B\x1f\x80\x01Z\0";
        tx.offer(old, 8).unwrap();
        tx.ack(2);
        rx.remember(old).unwrap();
        let choice = tx.offer_known(new, 8, b"B").unwrap();
        assert_eq!(choice.v5_len, 4);
        let data = choice.packet.unwrap();
        assert_eq!(data, [0x60, 3]);
        assert_eq!(rx.expand_known(&data, b"B").unwrap().unwrap(), new);
        assert!(rx.expand_known(&data, b"").unwrap().is_none());
        assert!(rx.expand_known(&data, b"AB").unwrap().is_none());
        assert!(
            Cache::default()
                .expand_known(&data, b"B")
                .unwrap()
                .is_none()
        );
        assert!(rx.expand(&data).is_err());
    }
}
#[cfg(test)]
mod block_tests {
    use super::*;
    #[test]
    fn block_replay_validates_against_the_whole_grid() {
        let mut vt = crate::Vt::new(24, 3).unwrap();
        let old = vt.feed(1, b"hello").unwrap();
        let new = vt.feed(2, b" world").unwrap();
        let packet = direct(&old, &new, b" world").unwrap();
        let mut view = old.clone();
        assert!(
            view.apply(&expand_direct(&packet, &old, b" world").unwrap().unwrap())
                .unwrap()
        );
        assert_eq!(view, new);
        let overwrite = vt.feed(3, b"\rhello wArld").unwrap();
        let packet = direct(&new, &overwrite, b" wArld").unwrap();
        assert!(
            view.apply(&expand_direct(&packet, &new, b" wArld").unwrap().unwrap())
                .unwrap()
        );
        assert_eq!(view, overwrite);
        let masked = vt.feed(4, b"******").unwrap();
        assert!(direct(&overwrite, &masked, b"secret").is_none());
        let extra = vt.feed(5, b"hi\x1b[2;1Hx\x1b[1;20H").unwrap();
        assert!(direct(&masked, &extra, b"hi").is_none());
    }
    #[test]
    fn block_never_hides_unrelated_mutations_or_layout_changes() {
        let mut vt = crate::Vt::new(24, 4).unwrap();
        let a = vt.feed(1, b"abc").unwrap();
        let b = vt.feed(2, b"defg").unwrap();
        assert!(direct(&a, &b, b"defg").is_some());
        for y in 0..4 {
            for x in 0..24 {
                let mut bad = b.clone();
                std::sync::Arc::make_mut(&mut bad.rows[y].cells)[x].style = 1;
                assert!(direct(&a, &bad, b"defg").is_none());
            }
        }
        for i in 0..4 {
            let mut bad = b.clone();
            match i {
                0 => bad.alt = !b.alt,
                1 => bad.cursor.2 = !b.cursor.2,
                2 => bad.rows[2].id += 123,
                _ => bad.cursor.0 += 1,
            }
            assert!(direct(&a, &bad, b"defg").is_none());
        }
    }
    #[test]
    fn predict_key_after_a_style_prefix() {
        let raw = b"\x49\x02\x80A\x1f\x80\x01Z\0";
        let next = b"\x49\x03\x80B\x1f\x80\x01Z\0";
        let mut c = Cache::default();
        c.remember(raw).unwrap();
        c.ack(2);
        let p = c.offer_known(next, 9, b"B").unwrap().packet.unwrap();
        assert_eq!(p, [0x70, 3]);
        assert_eq!(c.expand_known(&p, b"B").unwrap().unwrap(), next);
    }
}

pub mod history;
pub use history::is_history;
