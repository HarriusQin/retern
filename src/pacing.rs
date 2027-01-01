//! A short interactive response is ready on the current task poll. A timer set
//! to "now" can still enqueue a wakeup on the runtime timer wheel.
use tokio::time::{Duration, Instant, Interval, MissedTickBehavior, interval};

// Full PTY chunks often mean a repaint continues in the next read. This
// cutoff affects pacing only. A short tail or the first deadline releases it.
const BURST: usize = 1024;
// Count unconfirmed screen states, independent of QUIC packet numbers.
// At the hard bound continue consuming PTY output, input, ACKs and repairs.
const INTERACTIVE_LIMIT: usize = 8;
pub const WINDOW: usize = 32;
#[derive(PartialEq, Eq)]
enum Phase {
    Background,
    Collecting,
    Ready,
}

pub struct Pacer {
    tick: Interval,
    urgent_until: Instant,
    phase: Phase,
}
impl Pacer {
    pub fn new() -> Self {
        let mut tick = interval(Duration::from_millis(16));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Self {
            tick,
            urgent_until: Instant::now(),
            phase: Phase::Background,
        }
    }
    pub fn input(&mut self, now: Instant) {
        self.urgent_until = now + Duration::from_millis(40);
    }
    pub fn output(&mut self, now: Instant, len: usize, outstanding: usize) {
        if now >= self.urgent_until || outstanding >= INTERACTIVE_LIMIT {
            return;
        }
        if len < BURST {
            self.phase = Phase::Ready;
        } else if self.phase == Phase::Background {
            self.tick.reset_at(now + Duration::from_millis(1));
            self.phase = Phase::Collecting;
        }
    }
    pub async fn wait(&mut self) {
        if self.phase == Phase::Ready {
            // Consume exactly one wakeup. If synchronized output is held,
            // either another PTY read or the regular tick retries.
            self.tick.reset();
        } else {
            self.tick.tick().await;
        }
        self.phase = Phase::Background;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Poll, Waker};

    fn poll_once(clock: &mut Pacer) -> Poll<()> {
        let mut cx = Context::from_waker(Waker::noop());
        std::pin::pin!(clock.wait()).poll(&mut cx)
    }

    #[tokio::test]
    async fn interactive_output_needs_no_timer_and_cannot_spin() {
        let mut clock = Pacer::new();
        clock.tick.reset_after(Duration::from_secs(60));
        let now = Instant::now();
        assert!(poll_once(&mut clock).is_pending());
        clock.input(now);
        assert!(poll_once(&mut clock).is_pending());
        clock.output(now, 1, 0);
        clock.output(now + Duration::from_millis(1), 1, 0);
        assert!(poll_once(&mut clock).is_ready());
        assert!(poll_once(&mut clock).is_pending());
        clock.output(now + Duration::from_millis(39), 1, 0);
        assert!(poll_once(&mut clock).is_ready());
        clock.output(now + Duration::from_millis(40), 1, 0);
        assert!(poll_once(&mut clock).is_pending());
    }

    #[tokio::test]
    async fn full_pty_reads_coalesce_but_short_tail_is_ready() {
        let mut clock = Pacer::new();
        let now = Instant::now();
        clock.input(now);
        clock.output(now, 1024, 0);
        assert!(poll_once(&mut clock).is_pending());
        clock.output(now, 1024, 0);
        assert!(poll_once(&mut clock).is_pending());
        clock.output(now, 44, 0);
        clock.output(now, 1024, 0); // A later burst cannot defer an already ready frame.
        assert!(poll_once(&mut clock).is_ready());
        assert!(poll_once(&mut clock).is_pending());
        clock.output(now, 16384, 0);
        tokio::time::timeout(Duration::from_millis(100), clock.wait())
            .await
            .unwrap();
        assert!(poll_once(&mut clock).is_pending());
    }

    #[tokio::test]
    async fn backlog_paces_interactive_input_and_bursts_have_one_deadline() {
        let mut clock = Pacer::new();
        let now = Instant::now();
        clock.tick.reset_after(Duration::from_secs(60));
        clock.input(now);
        clock.output(now, 1, INTERACTIVE_LIMIT);
        assert!(poll_once(&mut clock).is_pending());
        clock.output(now, 1, INTERACTIVE_LIMIT - 1);
        assert!(poll_once(&mut clock).is_ready());
        clock.output(now, 1024, 0);
        // A second large read with a later timestamp must not slide the deadline.
        let later = now + Duration::from_secs(2);
        clock.input(later);
        clock.output(later, 1024, 0);
        tokio::time::timeout(Duration::from_millis(300), clock.wait())
            .await
            .unwrap();
    }
}

/// Experimental application deadline for a single outstanding datagram.
/// Reliable echoes can defer their ACK indefinitely and cannot train it.
#[derive(Default)]
pub struct RepairTimer {
    last: Option<(Instant, Duration)>,
    count: u8,
    excess: Duration,
}
impl RepairTimer {
    fn fresh(&self, now: Instant, rtt: Duration) -> bool {
        self.last.is_some_and(|(at, prior)| {
            now.saturating_duration_since(at) < Duration::from_secs(2)
                && prior.abs_diff(rtt) <= (prior / 4).max(Duration::from_millis(3))
        })
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn sample(&mut self, now: Instant, rtt: Duration, age: Duration) {
        if !self.fresh(now, rtt) {
            self.reset();
        }
        self.last = Some((now, rtt));
        self.count = self.count.saturating_add(1);
        let late = age.saturating_sub(rtt + Duration::from_millis(34));
        self.excess = (self.excess - self.excess / 8).max(late);
    }
    pub fn delay(&self, now: Instant, rtt: Duration) -> Duration {
        let normal = rtt * 2 + Duration::from_millis(50);
        if self.count < 3 || !self.fresh(now, rtt) {
            return normal;
        }
        // Allow the entire 34ms delayed ACK plus scheduling/path variation.
        normal.min(
            rtt + Duration::from_millis(34)
                + (rtt / 4).max(Duration::from_millis(12))
                + self.excess,
        )
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn shorten_only_after_clean_samples_and_restore_on_uncertainty() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut timer = RepairTimer::default();
        let delay = |timer: &RepairTimer, now| timer.delay(now, ms(40));
        assert_eq!(delay(&timer, t), ms(130));
        for i in 0..3 {
            timer.sample(t + ms(i * 80), ms(40), ms(76));
        }
        assert_eq!(delay(&timer, t + ms(200)), ms(88));
        assert_eq!(delay(&timer, t + ms(3000)), ms(130));
        assert_eq!(timer.delay(t + ms(200), ms(110)), ms(270));
        timer.sample(t + ms(250), ms(40), ms(130));
        assert_eq!(delay(&timer, t + ms(260)), ms(130));
        timer.reset();
        timer.sample(t + ms(300), ms(40), ms(72));
        assert_eq!(delay(&timer, t + ms(350)), ms(130));
    }

    #[test]
    fn never_exceed_baseline_or_undercut_the_delayed_ack() {
        let mut timer = RepairTimer::default();
        let t = Instant::now();
        for ms in [1, 5, 10, 40, 80, 180, 500] {
            let rtt = Duration::from_millis(ms);
            for _ in 0..4 {
                timer.sample(t, rtt, rtt);
            }
            let delay = timer.delay(t, rtt);
            assert!(delay >= rtt + Duration::from_millis(34));
            assert!(delay <= rtt * 2 + Duration::from_millis(50));
        }
    }
}
