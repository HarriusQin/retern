//! V6 context lifetime. The ordered control stream gives the first input
//! after ACK n a unique identity. Removing its bytes never reopens that slot.
use tokio::time::{Duration, Instant};
use zeroize::Zeroizing;

pub struct Shared {
    sender: bool,
    spent: u64,
    bytes: Option<(Instant, Zeroizing<Vec<u8>>)>,
    cache_until: Option<Instant>,
    misses: u8,
    skip: u8,
    pub paused: usize,
    pub input_expired: usize,
    pub cache_expired: usize,
}

impl Shared {
    pub fn new(sender: bool) -> Self {
        Self {
            sender,
            spent: 0,
            bytes: None,
            cache_until: None,
            misses: 0,
            skip: 0,
            paused: 0,
            input_expired: 0,
            cache_expired: 0,
        }
    }
    pub fn input(&mut self, base: u64, bytes: &[u8], now: Instant) {
        if base <= self.spent {
            // A previously emitted reference may still be in flight.
            if self.sender {
                self.forget_input();
            }
            return;
        }
        self.forget_input();
        self.spent = base;
        if (1..=128).contains(&bytes.len()) && bytes.iter().all(|b| (32..=126).contains(b)) {
            let lifetime = Duration::from_millis(if self.sender { 250 } else { 1000 });
            self.bytes = Some((now + lifetime, Zeroizing::new(bytes.to_vec())));
        }
    }
    pub fn known(&self, base: u64, now: Instant) -> &[u8] {
        match &self.bytes {
            Some((expiry, data)) if self.spent == base && now < *expiry => data.as_slice(),
            _ => &[],
        }
    }
    pub fn forget_input(&mut self) {
        self.bytes = None;
    }
    pub fn reset(&mut self) {
        self.forget_input();
        self.cache_until = None;
        self.misses = 0;
        self.skip = 0;
    }
    pub fn touch(&mut self, now: Instant) {
        self.cache_until = Some(now + Duration::from_secs(if self.sender { 2 } else { 5 }));
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.bytes
            .as_ref()
            .map(|b| b.0)
            .into_iter()
            .chain(self.cache_until)
            .min()
    }
    /// Return true if the caller must also discard its v5 template cache.
    pub fn expire(&mut self, now: Instant) -> bool {
        if self.bytes.as_ref().is_some_and(|b| now >= b.0) {
            self.input_expired += 1;
            self.forget_input();
        }
        if self.cache_until.is_some_and(|t| now >= t) {
            self.cache_expired += 1;
            self.cache_until = None;
            self.misses = 0;
            self.skip = 0;
            return true;
        }
        false
    }
    pub fn search(&mut self) -> bool {
        if self.skip == 0 {
            return true;
        }
        self.skip -= 1;
        self.paused += 1;
        false
    }
    pub fn record(&mut self, hit: bool) {
        if hit {
            self.misses = 0;
        } else {
            self.misses += 1;
            if self.misses == 8 {
                self.skip = 8;
                self.misses = 0;
            }
        }
    }
}
/// Applies only to v6 references. Never use these hints as authentication.
pub fn guard_len(kind: u8, target: u64) -> usize {
    if matches!(kind, 0x5c | 0x5e | 0x5f) || target.is_multiple_of(16) {
        4
    } else {
        1
    }
}

pub fn accept(rejected: u64, kind: u8, n: u64) -> bool {
    rejected == 0 || (kind == 0x31 && n >= rejected)
}

pub fn checked_apply(
    view: &mut crate::Screen,
    grid: &mut crate::GridDigest,
    raw: &[u8],
    guard: &[u8],
) -> crate::Result<Option<[u8; 32]>> {
    anyhow::ensure!(matches!(guard.len(), 1 | 2 | 4), "invalid guard length");
    let mut candidate = view.clone();
    if !matches!(candidate.apply(raw), Ok(true)) {
        return Ok(None);
    }
    let digest = grid.digest(&candidate, true);
    if !digest.starts_with(guard) {
        return Ok(None);
    }
    *view = candidate;
    Ok(Some(digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_input_is_one_shot_and_never_rebound() {
        let now = Instant::now();
        let mut s = Shared::new(true);
        s.input(4, b"abc", now);
        assert_eq!(s.known(4, now), b"abc");
        assert_eq!(s.known(3, now), b"");
        s.input(4, b"another", now);
        assert!(s.known(4, now).is_empty());
        s.input(4, b"third", now);
        assert!(s.known(4, now).is_empty());
        s.input(5, b"X", now);
        s.forget_input();
        s.input(5, b"Y", now);
        assert!(s.known(5, now).is_empty());
        s.input(6, b"\x1b[A", now);
        s.input(6, b"allowed", now);
        assert!(s.known(6, now).is_empty());
        s.input(7, &[b'x'; 129], now);
        assert!(s.known(7, now).is_empty());
    }
    #[test]
    fn timeouts_fire_even_if_no_frame_arrives() {
        let now = Instant::now();
        let mut s = Shared::new(true);
        s.input(1, b"Z", now);
        s.touch(now);
        let cutoff = now + Duration::from_millis(250);
        assert_eq!(s.deadline(), Some(cutoff));
        assert!(s.known(1, cutoff).is_empty());
        assert!(!s.expire(cutoff));
        assert!(s.bytes.is_none());
        assert_eq!(s.deadline(), Some(now + Duration::from_secs(2)));
        assert!(s.expire(now + Duration::from_secs(2)));
        assert_eq!(s.deadline(), None);
        s.input(1, b"X", now + Duration::from_secs(3));
        assert!(s.bytes.is_none());
        let mut receiver = Shared::new(false);
        receiver.input(1, b"Z", now);
        assert_eq!(receiver.known(1, cutoff), b"Z");
        assert!(receiver.known(1, now + Duration::from_secs(1)).is_empty());
    }
    #[test]
    fn sleeping_search_wakes_and_can_be_reset() {
        let mut s = Shared::new(true);
        for _ in 0..8 {
            assert!(s.search());
            s.record(false);
        }
        for _ in 0..8 {
            assert!(!s.search());
        }
        assert!(s.search());
        s.record(true);
        assert!(s.search());
        for _ in 0..8 {
            s.record(false);
        }
        s.reset();
        assert!(s.search());
    }
}

#[cfg(test)]
mod checked_tests {
    use super::*;
    use crate::{GridDigest, Vt};

    #[test]
    fn verify_before_publication() {
        let mut vt = Vt::new(16, 4).unwrap();
        let mut view = vt.feed(1, b"A").unwrap();
        let before = view.clone();
        let next = vt.feed(2, b"B").unwrap();
        let raw = next.residual(&view, 100).unwrap();
        let mut grid = GridDigest::default();
        let digest = GridDigest::default().digest(&next, true);
        for len in [1, 2, 4] {
            let mut wrong = digest[..len].to_vec();
            wrong[0] ^= 1;
            assert!(
                checked_apply(&mut view, &mut grid, &raw, &wrong)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(view, before);
        }
        assert_eq!(
            checked_apply(&mut view, &mut grid, &raw, &digest[..4]).unwrap(),
            Some(digest)
        );
        assert_eq!(view, next);
        assert_eq!(guard_len(0x60, 2), 1);
        assert_eq!(guard_len(0x5c, 3), 4);
        assert_eq!(guard_len(0x58, 16), 4);
    }
}
#[cfg(test)]
mod lifetime_tests {
    use super::*;
    #[test]
    fn in_flight_first_key_survives_a_second_key_at_the_receiver() {
        let mut ctx = Shared::new(false);
        let now = Instant::now();
        ctx.input(7, b"first", now);
        ctx.input(7, b"later", now);
        assert_eq!(ctx.known(7, now), b"first");
    }
    #[test]
    fn rejected_target_blocks_intervening_updates() {
        assert!(accept(0, 0x30, 31));
        assert!(!accept(30, 0x30, 31));
        assert!(!accept(30, 0x31, 29));
        assert!(accept(30, 0x31, 30));
        assert!(accept(30, 0x31, 32));
    }
}
