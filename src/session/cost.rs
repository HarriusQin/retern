//! Local, per-connection prices for negotiated native sessions. No peer
//! depends on these heuristics to decode a particular representation.
const WINDOW: u8 = 8;
const NS_PER_BYTE: u128 = 2_500;
const HORIZON: u8 = 32;

#[derive(Default)]
pub(crate) struct Selector {
    trials: u8,
    benefit: u128,
    work: u128,
    skip: u8,
    cooldown: u8,
    marginal: bool,
    repair: usize,
    remaining: u8,
    pub mtu: usize,
    pub skipped: usize,
    pub refused: usize,
    pub rescued: usize,
    pub net_bytes: usize,
    pub rejects: usize,
}

impl Selector {
    pub fn reset_search(&mut self) {
        self.trials = 0;
        self.benefit = 0;
        self.work = 0;
        self.skip = 0;
        self.marginal = false;
        self.cooldown = 0;
    }
    pub fn search(&mut self) -> bool {
        if self.skip == 0 {
            return true;
        }
        self.skip -= 1;
        self.skipped += 1;
        false
    }
    // Never charge an already completed lookup to this frame. Its time
    // changes whether we should search subsequent frames of the same path.
    pub fn record(&mut self, saved: usize, ns: u128) {
        self.trials += 1;
        self.benefit += saved as u128 * NS_PER_BYTE;
        self.work += ns;
        if self.trials == WINDOW {
            if self.benefit > self.work {
                self.cooldown = 0;
                self.marginal = false;
            } else if self.benefit > 0 && !self.marginal && self.cooldown == 0 {
                // A new template needs examples before it can pay back its
                // warm-up. Confirm one marginal window; zero wins pause now.
                self.marginal = true;
            } else {
                self.cooldown = (self.cooldown * 2).clamp(8, 64);
                self.skip = self.cooldown;
            }
            self.trials = 0;
            self.work = 0;
            self.benefit = 0;
        }
    }
    // A rejected reference required a fresh snapshot. Charge a bounded,
    // linearly decaying premium, initially 1/32 of the observed repair.
    // This is a policy, not a measured probability of packet loss.
    pub fn reject(&mut self, bytes: usize) {
        self.rejects += 1;
        self.repair = bytes.min(4096 * HORIZON as usize);
        self.remaining = HORIZON;
    }
    pub fn risk(&self) -> usize {
        (self.repair * self.remaining as usize).div_ceil(usize::from(HORIZON).pow(2))
    }
    pub fn advance(&mut self) {
        self.remaining = self.remaining.saturating_sub(1);
    }
    pub fn gain(&self, direct: usize, reference: usize) -> usize {
        // Compare using the available DATAGRAM budget after any shared
        // checkpoint. Account for one extra short packet at a size crossing.
        direct.saturating_sub(reference)
            + 22 * usize::from(direct > self.mtu && reference <= self.mtu)
    }
}
// One completed-input ACK and an ordinary datagram body share one
// reliable control record. Keep STREAM LEN in its one-octet range.
// The enclosed state is not an implicit-echo anchor.
pub(super) fn inline_tag(n: usize, allowed: bool, acks: usize) -> Option<u8> {
    (allowed && acks == 1 && (1..=62).contains(&n)).then_some(0x80 | n as u8)
}
pub(super) fn inline_len(tag: u8) -> Option<usize> {
    (0x81..=0xbe)
        .contains(&tag)
        .then_some(usize::from(tag & 0x7f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_backoff_is_bounded_and_restores_useful_work() {
        let mut c = Selector::default();
        for pause in [8, 16, 32, 64, 64] {
            for _ in 0..8 {
                assert!(c.search());
                c.record(0, 10_000);
            }
            for _ in 0..pause {
                assert!(!c.search());
            }
        }
        for _ in 0..8 {
            assert!(c.search());
            c.record(16, 1_000);
        }
        assert!(c.search());
        for _ in 0..8 {
            c.record(0, 10_000);
        }
        assert!(!c.search());
        c.reset_search();
        assert!(c.search());
    }

    #[test]
    fn a_cold_but_useful_window_gets_one_confirmation() {
        let mut c = Selector::default();
        for _ in 0..8 {
            c.record(1, 10_000);
        }
        for _ in 0..8 {
            assert!(c.search());
            c.record(8, 1_000);
        }
        for _ in 0..16 {
            assert!(c.search());
            c.record(1, 10_000);
        }
        assert!(!c.search());
        c.reset_search();
        for _ in 0..8 {
            c.record(0, 500);
        }
        assert!(!c.search());
    }

    #[test]
    fn loss_price_is_bounded_and_expires() {
        let mut c = Selector::default();
        assert_eq!(c.risk(), 0);
        c.reject(1200);
        assert!(c.risk() > 12);
        let first = c.risk();
        c.advance();
        assert!(c.risk() <= first);
        for _ in 0..64 {
            c.advance();
        }
        assert_eq!(c.risk(), 0);
        c.reject(usize::MAX);
        assert!(c.risk() <= 4096);
    }
}

#[test]
fn only_one_small_settled_update_can_share_the_control_stream() {
    for n in 0..=128 {
        assert_eq!(inline_tag(n, true, 1).is_some(), (1..=62).contains(&n));
        assert_eq!(inline_tag(n, false, 1), None);
        assert_eq!(inline_tag(n, true, 0), None);
        assert_eq!(inline_tag(n, true, 2), None);
        if let Some(tag) = inline_tag(n, true, 1) {
            assert_eq!(inline_len(tag), Some(n));
        }
    }
    for tag in 0u8..=255 {
        assert_eq!(inline_len(tag).is_some(), (0x81..=0xbe).contains(&tag));
    }
}
