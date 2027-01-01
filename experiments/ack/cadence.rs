//! Isolated ordinary-echo experiment. All inputs below are timing/counter
//! samples. No character values, key history or predictions are recorded.
use std::time::{Duration, Instant};

const BASE: u64 = 40;

#[derive(Default)]
struct Policy {
    last: Option<(u64, u64)>,
    gaps: [u64; 3],
    count: usize,
    signal: Option<u64>,
    cool_until: u64,
}
impl Policy {
    #[cfg(test)]
    fn observe(&mut self, now: u64, rtt: u64, signal: u64, echo: bool) -> u64 {
        self.observe_path(now, rtt, rtt, signal, echo)
    }
    fn observe_path(&mut self, now: u64, rtt: u64, min_rtt: u64, signal: u64, echo: bool) -> u64 {
        if self.signal.replace(signal).is_some_and(|n| n != signal) {
            self.cool_until = now + 2000;
        }
        if !echo || now < self.cool_until || !(15..=250).contains(&rtt) {
            self.count = 0;
            self.last = None;
            return BASE;
        }
        let Some((at, prior)) = self.last.replace((now, rtt)) else {
            return BASE;
        };
        let gap = now.saturating_sub(at);
        if !(35..=300).contains(&gap) || prior.abs_diff(rtt) > (prior / 4).max(8) {
            self.count = 0;
            return BASE;
        }
        self.gaps[self.count % 3] = gap;
        self.count += 1;
        if self.count < 3 {
            return BASE;
        }
        let mut gaps = self.gaps;
        gaps.sort_unstable();
        if gaps[2] - gaps[0] > (gaps[1] / 5).max(15) {
            return BASE;
        }
        // A reply takes one RTT out of the inter-key gap. Pay for longer
        // feedback only if it is likely to remove a stand-alone ACK.
        // A delayed ACK can bias smoothed RTT upwards. Use the shortest
        // observed round trip for the margin, smoothed RTT for the risk cap.
        let floor = rtt.min(min_rtt);
        let wait = gaps[1].saturating_sub(floor);
        if wait <= BASE || gap.saturating_sub(floor) <= BASE {
            return BASE;
        }
        let need = wait + 10;
        [70, 100, 125, 145]
            .into_iter()
            .find(|&d| d >= need && d <= rtt * 3)
            .unwrap_or(BASE)
    }
}
#[derive(PartialEq)]
enum Mode {
    Baseline,
    Fixed,
    Adaptive,
    Timing,
}
pub(crate) struct Cadence {
    epoch: Instant,
    mode: Mode,
    policy: Policy,
    requested: u64,
    last_path: std::net::SocketAddr,
    max_confirmed: u128,
    extended: usize,
    changes: usize,
    fallback: usize,
    last_signal: u64,
}
impl Cadence {
    pub fn new(c: &quinn::Connection, enabled: bool) -> Self {
        let mode = match (enabled, std::env::var("TERN_ACK_POLICY").as_deref()) {
            (true, Ok("timing")) => Mode::Timing,
            (true, Ok("fixed")) => Mode::Fixed,
            (true, Ok("base")) | (false, _) => Mode::Baseline,
            _ => Mode::Adaptive,
        };
        Self {
            epoch: Instant::now(),
            mode,
            policy: Policy::default(),
            requested: BASE,
            last_path: c.remote_address(),
            max_confirmed: 0,
            extended: 0,
            changes: 0,
            fallback: 0,
            last_signal: 0,
        }
    }
    pub fn sample(&mut self, c: &quinn::Connection, echo: bool) {
        let now = self.epoch.elapsed().as_millis() as u64;
        let s = c.stats();
        let signal = s.path.lost_packets
            + s.path.congestion_events
            + s.frame_tx.immediate_ack
            + s.frame_rx.immediate_ack;
        self.last_signal = signal;
        self.max_confirmed = self.max_confirmed.max(c.confirmed_ack_delay().as_millis());
        let addr = c.remote_address();
        if self.last_path != addr {
            self.last_path = addr;
            self.policy = Policy::default();
        }
        let value = match self.mode {
            Mode::Baseline => BASE,
            Mode::Fixed => 145,
            Mode::Adaptive | Mode::Timing => self.policy.observe_path(
                now,
                s.path.rtt.as_millis() as u64,
                s.path.min_rtt.as_millis() as u64,
                signal,
                echo,
            ),
        };
        if value != self.requested {
            self.changes += 1;
            self.fallback += usize::from(value == BASE);
            self.requested = value;
            c.set_interactive_ack_delay(
                (value > BASE).then(|| Duration::from_millis(value)),
                self.mode == Mode::Adaptive,
            );
        }
        self.extended += usize::from(value > BASE);
    }
    pub fn report(&self, c: &quinn::Connection) {
        let s = c.stats();
        println!(
            "ack_changes={} ack_extended={} ack_returns={} ack_peak_ms={} ack_end_ms={} ack_frequency_tx={} ack_signals={} ack_loss={} ack_probes={} peer_probes={} tail_requeues={} min_rtt_ms={} srtt_ms={}",
            self.changes,
            self.extended,
            self.fallback,
            self.max_confirmed.max(c.confirmed_ack_delay().as_millis()),
            c.confirmed_ack_delay().as_millis(),
            s.frame_tx.ack_frequency,
            self.last_signal,
            s.path.lost_packets,
            s.frame_tx.immediate_ack,
            s.frame_rx.immediate_ack,
            s.path.tail_requeues,
            s.path.min_rtt.as_millis(),
            s.path.rtt.as_millis()
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn sample(p: &mut Policy, t: u64) -> u64 {
        p.observe(t, 55, 0, true)
    }
    #[test]
    fn warm_before_extending_and_reset_on_silence() {
        let mut p = Policy::default();
        for t in [0, 160, 320] {
            assert_eq!(sample(&mut p, t), 40);
        }
        assert!((115..=145).contains(&sample(&mut p, 480)));
        assert_eq!(sample(&mut p, 1480), 40);
        for t in 1..=12 {
            assert_eq!(sample(&mut p, 1480 + t * 80), 40);
        }
    }
    #[test]
    fn loss_or_unrelated_output_cancels_aggregation() {
        let mut p = Policy::default();
        for t in 0..6 {
            sample(&mut p, t * 160);
        }
        assert!(sample(&mut p, 960) > 100);
        assert_eq!(p.observe(1120, 55, 1, true), 40);
        for n in 1..=9 {
            assert_eq!(p.observe(1120 + 160 * n, 55, 1, true), 40);
        }
        for n in 10..=20 {
            p.observe(1120 + 160 * n, 55, 1, true);
        }
        assert!(p.observe(4480, 55, 1, true) > 100);
        assert_eq!(p.observe(4490, 55, 1, false), 40);
    }
    #[test]
    fn only_extend_when_an_ack_can_fit() {
        for (interval, rtt) in [(320, 55), (160, 135), (80, 60), (160, 7)] {
            let mut p = Policy::default();
            for i in 0..16 {
                assert_eq!(p.observe(i * interval, rtt, 0, true), 40);
            }
        }
        let mut p = Policy::default();
        for i in 0..16 {
            assert_eq!(sample(&mut p, i * 135 + i % 2 * 55), 40);
        }
    }
    #[test]
    fn allow_for_delayed_ack_bias_in_smoothed_rtt() {
        let mut p = Policy::default();
        for i in 0..3 {
            assert_eq!(p.observe_path(i * 160, 83, 50, 0, true), BASE);
        }
        assert_eq!(p.observe_path(480, 83, 50, 0, true), 125);
        let mut p = Policy::default();
        for i in 0..8 {
            assert_eq!(p.observe_path(i * 80, 72, 50, 0, true), BASE);
        }
    }
    #[test]
    fn changes_in_rate_or_path_clear_confidence() {
        let mut p = Policy::default();
        for i in 0..5 {
            sample(&mut p, i * 160);
        }
        assert_eq!(sample(&mut p, 720), 40);
        for i in 0..5 {
            sample(&mut p, 800 + i * 160);
        }
        assert_eq!(p.observe(1600, 110, 0, true), 40);
    }
}
