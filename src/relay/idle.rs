use super::*;

/// Only completed detach/reattach gaps in this live relay. The next
/// horizon trades estimated keepalive bytes against a cold resume.
#[derive(Default)]
pub(super) struct Returns {
    away: Option<Instant>,
    gaps: std::collections::VecDeque<u64>,
}
impl Returns {
    pub fn transition(&mut self, attached: bool, now: Instant) {
        if !attached {
            self.away = Some(now);
        } else if let Some(t) = self.away.take() {
            if self.gaps.len() == 8 {
                self.gaps.pop_front();
            }
            self.gaps
                .push_back(now.saturating_duration_since(t).as_secs().saturating_add(1));
        }
    }
    pub fn limit(&self) -> Duration {
        if self.gaps.len() < 3 {
            return IDLE;
        }
        // Price one extra non-return at the full horizon. Warm gaps alone
        // are censored by the current timeout. This estimator makes no claim about later returns.
        let cost = |d: &u64| {
            30 * *d
                + self
                    .gaps
                    .iter()
                    .map(|&gap| 30 * gap.min(*d) + if gap > *d { 14_000 } else { 0 })
                    .sum::<u64>()
        };
        Duration::from_secs([30, 60, 120, 300].into_iter().min_by_key(cost).unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_real_revisits_can_shorten_idle() {
        let mut learned = Returns::default();
        let start = Instant::now();
        learned.transition(true, start);
        assert_eq!(learned.limit(), IDLE);
        for i in 1..=3 {
            let at = start + Duration::from_secs(i * 10);
            learned.transition(false, at);
            learned.transition(true, at + Duration::from_secs(3));
            assert_eq!(
                learned.limit(),
                if i < 3 { IDLE } else { Duration::from_secs(30) }
            );
        }
        learned.transition(false, start + Duration::from_secs(40));
        learned.transition(true, start + Duration::from_secs(126));
        assert!(learned.limit() >= Duration::from_secs(86));
    }
    #[test]
    fn no_infinite_history_or_unbounded_keepalive() {
        let mut learned = Returns::default();
        let mut now = Instant::now();
        learned.transition(true, now);
        for s in [290, 294, 295].into_iter().chain([11; 8]) {
            learned.transition(false, now);
            now += Duration::from_secs(s);
            learned.transition(true, now);
            assert!(learned.limit() <= IDLE);
        }
        assert_eq!(learned.limit(), Duration::from_secs(30));
    }
}
