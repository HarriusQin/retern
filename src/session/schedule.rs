//! Per-connection publication decisions. A deadline belongs to the FIRST
//! dirty read in a burst. Later reads can accelerate it but cannot slide it.
use super::*;

#[derive(Default)]
pub(super) struct Schedule {
    pub due: Option<Instant>,
    quiet: Option<Instant>,
    key_until: Option<Instant>,
    last: Option<Instant>,
    blocked_until: Option<Instant>,
    interactive: bool,
    clean: u8,
    resumed: usize,
    reads: usize,
    combined: usize,
    eager: usize,
    refused: usize,
}

impl Schedule {
    pub fn key(&mut self, now: Instant) {
        self.key_until = Some(now + Duration::from_millis(40));
    }
    pub fn output(&mut self, now: Instant, len: usize, window: usize, rtt: Duration) {
        self.reads += 1;
        let hot = self.key_until.is_some_and(|t| now < t);
        let burst = self
            .last
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(20));
        if self.due.is_some() {
            self.combined += 1;
        }
        let delay = if hot && window < 8 {
            if len < 1024 {
                self.eager += 1;
                Duration::ZERO
            } else {
                Duration::from_millis(1)
            }
        } else {
            // Tail refreshes are a poor match for reliable control records:
            // avoid serializing newer updates behind them. Forget after quiet.
            if window > 0 || burst {
                let soft = now + Duration::from_millis(280);
                self.blocked_until = Some(self.blocked_until.map_or(soft, |t| t.max(soft)));
                self.clean = 0;
            }
            let interval = (rtt / 4 + Duration::from_millis(window.min(8) as u64 * 2))
                .clamp(Duration::from_millis(8), Duration::from_millis(32));
            if window >= 8 {
                interval
            } else if let Some(last) = self.last {
                interval
                    .saturating_sub(now.saturating_duration_since(last))
                    .max(Duration::from_millis(if len >= 1024 { 2 } else { 1 }))
            } else {
                Duration::from_millis(1)
            }
        };
        // A short silence after the last fragment can release the tail
        // early. Only the silence hint can slide, never the refresh limit.
        self.quiet = (!hot && window < 8 && (burst || self.due.is_some()))
            .then(|| now + Duration::from_millis(4));
        let deadline = now + delay;
        self.due = Some(self.due.map_or(deadline, |t| t.min(deadline)));
    }
    pub fn release(&self) -> Option<Instant> {
        self.due.map(|end| self.quiet.map_or(end, |t| t.min(end)))
    }
    pub fn hold(&mut self, now: Instant) {
        self.quiet = None;
        self.due = Some(now + Duration::from_millis(8));
    }
    pub fn take(&mut self, now: Instant, changed: bool) {
        self.quiet = None;
        self.due = None;
        if changed {
            self.interactive = self.key_until.is_some_and(|t| now <= t);
            self.last = Some(now);
            self.key_until = None;
        }
    }
    pub fn confirm(&mut self, settled: bool) {
        // The next target cannot use the reliable shortcut until the
        // receiver has caught up on two distinct, input-driven publications.
        if !settled || !std::mem::take(&mut self.interactive) {
            self.clean = 0;
            return;
        }
        if self.blocked_until.is_some() {
            self.clean += 1;
            if self.clean >= 2 {
                self.clean = 0;
                self.blocked_until = None;
                self.resumed += 1;
            }
        }
    }
    pub fn repair(&mut self, now: Instant) {
        self.clean = 0;
        self.interactive = false;
        self.blocked_until = Some(now + Duration::from_secs(1));
    }
    pub fn inline(&mut self, now: Instant) -> bool {
        if self.blocked_until.is_some_and(|t| now >= t) {
            self.blocked_until = None;
            self.clean = 0;
        }
        let ok = self.blocked_until.is_none();
        self.refused += usize::from(!ok);
        ok
    }
    pub fn report(&self) {
        println!(
            "paced_reads={} coalesced_reads={} eager_reads={} inline_blocked={} inline_resumed={}",
            self.reads, self.combined, self.eager, self.refused, self.resumed
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    #[test]
    fn first_small_reply_never_waits_and_background_cannot_slide() {
        let mut s = Schedule::default();
        let now = Instant::now();
        s.key(now);
        s.output(now, 4, 0, ms(60));
        assert_eq!(s.due, Some(now));
        s.take(now, true);
        s.output(now + ms(1), 4, 0, ms(60));
        let end = s.due.unwrap();
        assert!(end > now + ms(1) && end <= now + ms(33));
        for dt in 2..15 {
            s.output(now + ms(dt), 1, 0, ms(60));
            assert_eq!(s.due, Some(end));
        }
        assert!(!s.inline(now + ms(14)));
        s.key(now + ms(15));
        s.output(now + ms(15), 1, 0, ms(60));
        assert!(s.due.unwrap() <= now + ms(15));
    }
    #[test]
    fn interactive_burst_backpressure_and_quiet_recovery() {
        let t = Instant::now();
        let mut s = Schedule::default();
        s.key(t);
        s.output(t, 4096, 0, ms(50));
        assert!(s.due.unwrap() > t && s.due.unwrap() <= t + ms(2));
        s.output(t, 12, 0, ms(50));
        assert_eq!(s.due, Some(t));
        s.take(t, true);
        s.key(t + ms(3));
        s.output(t + ms(3), 1, 8, ms(400));
        assert!(s.due.unwrap() > t + ms(3) && s.due.unwrap() <= t + ms(35));
        s.repair(t + ms(4));
        assert!(!s.inline(t + ms(40)));
        assert!(s.inline(t + ms(1300)));
    }
    #[test]
    fn no_visible_change_does_not_consume_input_priority() {
        let now = Instant::now();
        let mut s = Schedule::default();
        s.key(now);
        s.output(now, 2, 0, ms(30));
        s.take(now, false);
        s.output(now + ms(5), 3, 0, ms(30));
        assert_eq!(s.due, Some(now + ms(5)));
        s.take(now + ms(5), true);
        s.output(now + ms(7), 3, 0, ms(30));
        assert!(s.due.unwrap() > now + ms(7));
    }

    #[test]
    fn redraw_tail_can_finish_before_the_refresh_interval() {
        let mut s = Schedule::default();
        let at = Instant::now();
        s.take(at, true);
        s.output(at + ms(1), 10, 1, ms(76));
        let cap = s.due.unwrap();
        assert!(s.release().unwrap() <= at + ms(6));
        s.output(at + ms(4), 20, 1, ms(76));
        assert!(s.release().unwrap() > at + ms(6));
        for i in 5..=20 {
            s.output(at + ms(i), 4, 1, ms(76));
        }
        assert!(s.release().unwrap() <= cap);
        s.take(cap, true);
        assert_eq!(s.release(), None);
        s.output(cap + ms(1), 100, 9, ms(80));
        assert_eq!(s.release(), s.due);
    }

    #[test]
    fn early_inline_recovery_needs_two_settled_interactive_replies() {
        let t = Instant::now();
        let mut s = Schedule::default();
        s.repair(t);
        for (i, settled) in [true, false, true, true].into_iter().enumerate() {
            let now = t + ms((i as u64 + 1) * 75);
            s.key(now);
            s.output(now, 13, 0, ms(60));
            s.take(now, true);
            s.confirm(settled);
            assert_eq!(s.inline(now + ms(60)), i == 3);
        }
        s.repair(t + ms(400));
        s.output(t + ms(403), 12, 1, ms(60));
        s.take(t + ms(420), true);
        s.confirm(true);
        s.confirm(true);
        assert!(!s.inline(t + ms(900)));
        assert!(s.inline(t + ms(1500)));
    }
}
