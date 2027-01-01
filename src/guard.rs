//! Only the sender estimates confidence. All verification widths follow
//! from the bytes on the wire. These checks never authenticate a peer.
use tokio::time::{Duration, Instant};

const INTERVAL: u64 = 32;
const HORIZON: Duration = Duration::from_secs(2);
const WARMUP: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Fixed, // v6 or earlier
    Due,   // pay for a checkpoint even without a reference
    Watch, // promote only references
    Stable,
}

// A prediction whose oldest source is at most four states back uses
// one byte. Longer references and whole input blocks use two.
pub fn width(kind: u8) -> usize {
    if matches!(kind & 15, 0..=3 | 8..=9) {
        1
    } else {
        2
    }
}

impl Mode {
    pub fn strong(self, reference: bool) -> bool {
        self == Self::Due || (self == Self::Watch && reference)
    }

    // Incremental cost compared with sending the ordinary state. A due
    // checkpoint is paid by either representation, exactly once in send().
    pub fn cost(self, kind: u8, n: u64) -> usize {
        match self {
            Self::Fixed => crate::shared::guard_len(kind, n),
            Self::Due => 0,
            Self::Watch => 5,
            Self::Stable => width(kind),
        }
    }
}

#[derive(Default)]
pub struct Policy {
    barrier: u64,
    consecutive: u8,
    confirmed: Option<(u64, Instant)>,
    last_send: Option<Instant>,
    attempt: Option<(u64, Instant)>,
    acked: u64,
    weak: u64,
    pub max_weak: u64,
    pub gaps: u64,
}

impl Policy {
    pub fn reset(&mut self, through: u64) {
        self.barrier = through;
        self.consecutive = 0;
        // Keep the count of weak publications across resets.
        self.attempt = None;
    }

    // ACKs are monotone, but not cumulative evidence of display. A repair
    // of a weak target cannot upgrade the original packet's proof bit.
    pub fn ack(&mut self, k: u64, strong: bool, sent: Instant) {
        let prev = self.acked;
        self.acked = k;
        // One ordered application ACK per publication. A jump skips all
        // intermediate states, so they cannot consume the remaining budget.
        self.weak = if strong { 0 } else { self.weak + 1 };
        self.max_weak = self.max_weak.max(self.weak);
        self.gaps += u64::from(k != prev + 1);
        if k <= self.barrier {
            return;
        }
        if k != prev + 1 {
            self.consecutive = 0;
        } else {
            self.consecutive = self.consecutive.saturating_add(1);
        }
        if strong {
            self.confirmed = Some((k, sent));
        }
    }

    pub fn next(&mut self, n: u64, now: Instant) -> Mode {
        if self
            .last_send
            .replace(now)
            .is_some_and(|t| now.duration_since(t) >= HORIZON)
        {
            self.reset(n - 1);
        }
        // All outstanding states could still be published, including the
        // candidate. Treat them as weak until we get exact feedback.
        let age = self.weak + (n - self.acked);
        let fresh = self.confirmed.is_some_and(|(k, _)| k > self.barrier);
        let cautious = !fresh || self.consecutive < WARMUP || n - self.acked > 4;
        let expired = self
            .confirmed
            .is_none_or(|(_, t)| now.duration_since(t) >= HORIZON);
        // Coalesce soft probes while feedback is in flight. At 32 there is
        // no coalescing: a lost or superseded probe never extends the bound.
        let ready = self
            .attempt
            .is_none_or(|(k, t)| n - k >= 8 || now.duration_since(t) >= Duration::from_millis(250));
        if age >= INTERVAL || (ready && (!fresh || expired || (cautious && age >= 12))) {
            self.attempt = Some((n, now));
            Mode::Due
        } else if cautious || expired {
            Mode::Watch
        } else {
            Mode::Stable
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn warm(t: Instant) -> Policy {
        let mut p = Policy::default();
        for n in 1..=4 {
            let m = p.next(n, t);
            assert_eq!(m, if n == 1 { Mode::Due } else { Mode::Watch });
            p.ack(n, n == 1, t);
        }
        p
    }

    #[test]
    fn only_an_exact_ack_can_extend_the_interval() {
        let t = Instant::now();
        let mut p = warm(t);
        for n in 5..=32 {
            assert_eq!(p.next(n, t), Mode::Stable);
            p.ack(n, false, t);
        }
        assert_eq!(p.next(33, t), Mode::Due);
        assert_eq!(p.next(34, t), Mode::Due);
        // The unacknowledged checkpoint at 33 could have been lost.
        p.ack(34, true, t);
        // Its successor at 34 was itself strong. A gap reduces confidence,
        // but cannot invalidate a proof for an independently checked state.
        assert_eq!(p.next(36, t), Mode::Watch);
        assert_eq!(p.confirmed.unwrap().0, 34);
    }

    #[test]
    fn repair_and_idle_discard_confidence_and_stale_feedback() {
        let t = Instant::now();
        let mut p = warm(t);
        p.reset(8);
        for n in 5..=8 {
            p.ack(n, true, t);
        }
        assert_eq!(p.next(9, t), Mode::Due);
        for n in 9..=12 {
            p.ack(n, n == 9, t);
        }
        assert_eq!(p.next(13, t), Mode::Stable);
        assert_eq!(p.next(14, t + Duration::from_secs(2)), Mode::Due);
        p.ack(13, true, t);
        assert_eq!(p.next(15, t + Duration::from_secs(2)), Mode::Watch);
        assert_eq!(p.next(16, t + Duration::from_millis(2250)), Mode::Due);
    }

    #[test]
    fn coalesce_under_pressure_without_exceeding_hard_limit() {
        let t = Instant::now();
        let mut p = warm(t);
        let mut sent = Vec::new();
        for n in 5..=36 {
            if p.next(n, t) == Mode::Due {
                sent.push(n);
            }
        }
        assert_eq!(sent, [13, 21, 29, 33, 34, 35, 36]);
        p.ack(36, true, t);
        assert_eq!(p.next(37, t), Mode::Watch);
    }

    #[test]
    fn a_skipped_state_cannot_have_been_published() {
        let t = Instant::now();
        let mut p = warm(t);
        for n in 5..=32 {
            p.next(n, t);
        }
        // Only 5 and 32 were actually applied. Intermediate states were
        // superseded. Their strong probes buy us no extra credit, either.
        p.ack(5, false, t);
        p.ack(32, false, t);
        assert_eq!(p.next(33, t), Mode::Watch);
        assert_eq!(p.confirmed.unwrap().0, 1);
        assert_eq!(p.weak, 5);
    }

    #[test]
    fn active_session_has_a_time_limit_too() {
        let t = Instant::now();
        let mut p = warm(t);
        assert_eq!(p.next(5, t + Duration::from_secs(1)), Mode::Stable);
        assert_eq!(p.next(6, t + Duration::from_secs(2)), Mode::Due);
    }

    #[test]
    fn every_publication_is_budgeted_under_delayed_and_missing_feedback() {
        let mut p = Policy::default();
        let mut pending = std::collections::VecDeque::new();
        let start = Instant::now();
        for n in 1..=10000u64 {
            let t = start + Duration::from_millis(n * 17);
            if n % 101 == 0 {
                p.reset(n - 1);
            }
            let mode = p.next(n, t);
            if n % 7 != 0 && n % 31 < 21 {
                pending.push_back((n, mode.strong(n % 4 == 0), t));
            }
            while pending.len() > (n % 13) as usize {
                let (k, strong, sent) = pending.pop_front().unwrap();
                p.ack(k, strong, sent);
                assert!(p.weak < INTERVAL);
            }
        }
        assert!(p.gaps > 100 && p.max_weak >= 10);
    }

    #[test]
    fn reference_floor_depends_on_predictor() {
        assert_eq!(width(0x50), 1);
        assert_eq!(width(0x63), 1);
        assert_eq!(width(0x54), 2);
        assert_eq!(width(0x98), 1);
        assert_eq!(width(0x59), 1);
        assert_eq!(width(0x5a), 2);
        assert_eq!(width(0x5f), 2);
        assert_eq!(Mode::Watch.cost(0x5f, 2), 5);
        assert_eq!(Mode::Due.cost(0x5f, 2), 0);
        assert_eq!(Mode::Fixed.cost(0x5f, 2), 4);
        assert_eq!(Mode::Stable.cost(0x5f, 2), 2);
    }
    #[test]
    #[ignore = "release microbenchmark of sender policy only, excluding transport and hashing"]
    fn decision_cost() {
        use std::{hint::black_box, mem::size_of};
        let base = Instant::now();
        let times: Vec<_> = (0..1024)
            .map(|i| base + Duration::from_millis(i * 17))
            .collect();
        let mut samples = Vec::new();
        for _ in 0..11 {
            let start = std::time::Instant::now();
            for _ in 0..256 {
                let mut p = Policy::default();
                for (i, &t) in times.iter().enumerate() {
                    let n = i as u64 + 1;
                    let mode = black_box(&mut p).next(n, t);
                    let strong = black_box(mode).strong(false);
                    p.ack(n, strong, t);
                }
                black_box(p);
            }
            samples.push(start.elapsed().as_nanos() as f64 / (times.len() * 256) as f64);
        }
        samples.sort_by(f64::total_cmp);
        type Old = ([u8; 32], Instant);
        type New = ([u8; 32], Instant, bool);
        println!(
            "policy_bytes={} pending_extra_bytes={} median_ns={:.2} batches_ns={:?}",
            size_of::<Policy>(),
            size_of::<New>() - size_of::<Old>(),
            samples[5],
            samples
        );
    }
}
