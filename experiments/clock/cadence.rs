//! Server side, isolated native-session experiment. No changes to the
//! application ACK deadline, display scheduling, or client decoding.
mod policy;
use policy::{BASE, Policy};
use quinn::Connection;
use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

#[derive(Copy, Clone, PartialEq)]
enum Mode {
    Base,
    Timing,
    Cost,
}

pub(crate) struct Cadence {
    mode: Mode,
    epoch: Instant,
    input: Option<u64>,
    remote: SocketAddr,
    policy: Policy,
    requested: u64,
    peak: u128,
    changes: usize,
    extended: usize,
    returns: usize,
}

impl Cadence {
    pub(crate) fn new(c: &Connection, fused: bool) -> Self {
        let mode = match (fused, std::env::var("TERN_ACK_POLICY").as_deref()) {
            (true, Ok("cost")) => Mode::Cost,
            (true, Ok("timing")) => Mode::Timing,
            _ => Mode::Base,
        };
        Self {
            mode,
            epoch: Instant::now(),
            input: None,
            remote: c.remote_address(),
            policy: Policy::default(),
            requested: BASE,
            peak: 0,
            changes: 0,
            extended: 0,
            returns: 0,
        }
    }

    // Timestamp completion of the PTY write, before waiting for a matching
    // screen. Multiple completions sharing a frame are excluded by sample().
    pub(crate) fn input(&mut self) {
        if self.mode != Mode::Base {
            self.input = Some(self.epoch.elapsed().as_millis() as u64);
        }
    }

    pub(crate) fn sample(&mut self, c: &Connection, joined: bool) {
        if self.mode == Mode::Base {
            return;
        }
        let at = self.input.take().filter(|_| joined);
        let now = at.unwrap_or_else(|| self.epoch.elapsed().as_millis() as u64);
        let stats = c.stats();
        let path = stats.path;
        let remote = c.remote_address();
        if remote != self.remote {
            self.remote = remote;
            self.policy = Policy::default();
        }
        self.peak = self.peak.max(c.confirmed_ack_delay().as_millis());
        let signal = path.lost_packets
            + path.congestion_events
            + stats.frame_tx.immediate_ack
            + stats.frame_rx.immediate_ack;
        let delay = self.policy.observe_path(
            now,
            path.rtt.as_millis() as u64,
            path.min_rtt.as_millis() as u64,
            signal,
            at.is_some(),
        );
        if delay != self.requested {
            self.requested = delay;
            self.changes += 1;
            self.returns += usize::from(delay == BASE);
            c.set_interactive_ack_delay(
                (delay > BASE).then(|| Duration::from_millis(delay)),
                self.mode == Mode::Cost,
            );
        }
        self.extended += usize::from(delay > BASE);
    }

    pub(crate) fn report(&self, c: &Connection) {
        let stats = c.stats();
        let confirmed = c.confirmed_ack_delay().as_millis();
        println!(
            "ack_clock={} ack_changes={} ack_extended={} ack_returns={} ack_peak_ms={} ack_end_ms={} ack_frequency_tx={} ack_loss={} ack_probes={} peer_probes={} tail_requeues={} min_rtt_ms={} srtt_ms={}",
            self.mode as u8,
            self.changes,
            self.extended,
            self.returns,
            self.peak.max(confirmed),
            confirmed,
            stats.frame_tx.ack_frequency,
            stats.path.lost_packets,
            stats.frame_tx.immediate_ack,
            stats.frame_rx.immediate_ack,
            stats.path.tail_requeues,
            stats.path.min_rtt.as_millis(),
            stats.path.rtt.as_millis()
        );
    }
}
