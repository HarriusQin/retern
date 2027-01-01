//! Fixed-size, per-connection empirical distribution of input completion
//! intervals. This observes no payload, location, key code or screen.
pub(super) const BASE: u64 = 40;
// Successive requests must differ by >20% in both directions or Quinn can
// suppress an update. BASE means restore Quinn's normal RTT-limited setting.
const DELAYS: [u64; 4] = [BASE, 70, 98, 125];

#[derive(Default)]
pub(super) struct Policy {
    last: Option<(u64, u64)>,
    gaps: [u64; 8],
    used: usize,
    signal: Option<u64>,
    hold_until: u64,
    trouble: u64,
    requested: u64,
}

impl Policy {
    pub(super) fn observe_path(
        &mut self,
        now: u64,
        rtt: u64,
        min_rtt: u64,
        signal: u64,
        echo: bool,
    ) -> u64 {
        // A loss, congestion event or probe marks one troubled observation,
        // even if it moved several counters. EWMA in thousandths. This is
        // a risk proxy, not a claim to have observed packet-loss probability.
        let bad = self.signal.replace(signal).is_some_and(|old| old != signal);
        self.trouble = (self.trouble * 7 + u64::from(bad) * 1000) / 8;
        if bad {
            self.hold_until = now.saturating_add(2000);
        }
        let floor = rtt.min(min_rtt);
        let eligible = echo && now >= self.hold_until && (15..=250).contains(&floor) && rtt <= 250;
        let prev = std::mem::replace(&mut self.last, eligible.then_some((now, rtt)));
        let gap = prev.and_then(|(at, prior)| {
            let gap = now.saturating_sub(at);
            (eligible && (20..=350).contains(&gap) && prior.abs_diff(rtt) <= (prior / 4).max(8))
                .then_some(gap)
        });
        if let Some(gap) = gap {
            self.gaps.rotate_left(1);
            self.gaps[7] = gap;
            self.used = (self.used + 1).min(self.gaps.len());
        } else {
            self.used = 0;
        }
        self.requested = if self.used < 3 {
            BASE
        } else {
            self.choose(floor)
        };
        self.requested
    }

    fn choose(&self, floor: u64) -> u64 {
        // Compare expected costs in milli-bytes. A standalone ACK costs
        // about 22 B more than piggybacking (experiments/ack). Assume 5 ms
        // of slack and give the newest interval the largest linear weight.
        let gaps = &self.gaps[self.gaps.len() - self.used..];
        let total = (self.used * (self.used + 1) / 2) as u64;
        DELAYS
            .into_iter()
            .filter(|&delay| delay <= 3 * floor)
            .min_by_key(|&delay| {
                let misses: u64 = gaps
                    .iter()
                    .enumerate()
                    .filter(|&(_, gap)| gap.saturating_sub(floor) + 5 > delay)
                    .map(|(i, _)| i as u64 + 1)
                    .sum();
                // Price a longer PTO budget at 0.04 B/ms plus 3 B/ms on
                // troubled observations. Charge 1.5 B per key for changing
                // the request (amortized ACK_FREQUENCY control overhead).
                22_000 * misses / total
                    + (delay - BASE) * (40 + 3 * self.trouble.max(5))
                    + 1_500 * u64::from(delay != self.requested)
            })
            .unwrap_or(BASE)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
