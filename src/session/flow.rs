//! A connection owns all knowledge used for v7 predictions. Only the
//! signed baseline and the authoritative grid survive a change of writer.
use super::*;
mod history;

pub(super) struct Flight {
    pub plan: sender::Plan,
    pub digest: [u8; 32],
    pub inline: bool,
}

pub(super) struct Tx {
    ack: u64,
    anchor: u64,
    pending: BTreeMap<u64, ([u8; 32], Instant, bool)>,
    policy: guard::Policy,
    templates: sender::Templates,
    history: Option<history::History>,
    shared: shared::Shared,
    grid: GridDigest,
    transcript: Sha256,
    progress: Instant,
    timer: pacing::RepairTimer,
    reset_through: u64,
}
impl Tx {
    pub fn new(base: u64) -> Self {
        Self {
            ack: base,
            anchor: base,
            pending: Default::default(),
            policy: Default::default(),
            templates: Default::default(),
            history: None,
            shared: shared::Shared::new(true),
            grid: Default::default(),
            transcript: Sha256::new(),
            progress: Instant::now(),
            timer: Default::default(),
            reset_through: 0,
        }
    }
    pub fn enable_cost(&mut self) {
        self.templates.cost = Some(cost::Selector::default());
    }
    pub fn enable_history(&mut self) {
        self.history = Some(history::History::new(true));
    }
    pub fn report(&self) {
        if let Some(h) = &self.history {
            h.report();
        }
        if let Some(c) = &self.templates.cost {
            println!(
                "cost_v3=1 searches={} search_ns={} skipped={} risk_refused={} ref_saved={} mtu_rescued={} rejections={}",
                self.templates.attempts,
                self.templates.ns,
                c.skipped,
                c.refused,
                c.net_bytes,
                c.rescued,
                c.rejects
            );
        }
        println!(
            "session references={} shared={} max_weak={} final=ok",
            self.templates.hits, self.templates.input_hits, self.policy.max_weak
        );
    }
    pub fn latest(&self) -> u64 {
        self.pending.last_key_value().map_or(self.ack, |(&n, _)| n)
    }
    pub fn outstanding(&self) -> usize {
        self.pending.len()
    }
    pub fn settled(&self) -> bool {
        self.pending.is_empty()
    }
    pub fn receipt(&self) -> [u8; 32] {
        self.transcript.clone().finalize().into()
    }
    pub fn forget_input(&mut self) {
        self.shared.forget_input();
    }
    pub fn input(&mut self, data: &[u8]) {
        if self.settled() {
            self.shared.input(self.ack, data, Instant::now());
        } else {
            self.shared.forget_input();
        }
    }
    pub fn reset(&mut self) {
        self.timer.reset();
        self.policy.reset(self.latest());
        self.shared.reset();
        if let Some(h) = &mut self.history {
            h.reset();
        }
        if let Some(c) = &mut self.templates.cost {
            c.reset_search();
        }
        self.templates.cache = Default::default();
    }
    pub fn expire(&mut self) {
        let now = Instant::now();
        if let Some(h) = &mut self.history {
            h.expire(now);
        }
        if self.shared.expire(now) {
            if let Some(c) = &mut self.templates.cost {
                c.reset_search();
            }
            self.templates.cache = Default::default();
        }
    }
    pub fn publish(
        &mut self,
        enc: &Encoder,
        prev: Option<&Screen>,
        mut mtu: usize,
    ) -> Result<Flight> {
        let n = enc.screen().n;
        ensure!(self.outstanding() < pacing::WINDOW, "full session window");
        ensure!(n > self.latest(), "obsolete session state");
        let now = Instant::now();
        let mode = if prev.is_none() {
            guard::Mode::Due
        } else {
            self.policy.next(n, now)
        };
        if mode == guard::Mode::Due {
            mtu = mtu.saturating_sub(5);
        }
        let limit = if let Some(c) = &mut self.templates.cost {
            c.mtu = mtu;
            if mtu > 0 { usize::MAX } else { 0 }
        } else {
            mtu
        };
        let mut plan = sender::plan(enc, prev, V7, self.ack, self.anchor, limit)?;
        plan.mode = mode;
        let digest = self.grid.digest(enc.screen(), true);
        let offer = match (&mut self.history, &self.templates.cost) {
            (Some(h), Some(c)) => h.offer(&plan, now, c)?,
            _ => None,
        };
        if let Some(old) = prev
            && !offer.as_ref().is_some_and(|o| o.optimal)
        {
            self.templates.select(
                &mut plan,
                Some(&mut self.shared),
                &digest,
                old,
                enc.screen(),
            )?;
        }
        if let Some(h) = &mut self.history {
            h.choose(&mut plan, offer, &digest);
        }
        if let Some(c) = &mut self.templates.cost {
            c.advance();
            if plan.delivery == sender::Delivery::Datagram && plan.body.len() > mtu {
                ensure!(!plan.reference(), "reference exceeds datagram budget");
                plan.delivery = sender::Delivery::Reliable;
            }
        }
        self.shared.forget_input();
        if self.settled() {
            self.progress = now;
        }
        let inline = self.settled()
            && plan.delivery == sender::Delivery::Datagram
            && self.templates.cost.as_ref().is_some_and(|c| c.risk() == 0);
        self.pending.insert(n, (digest, now, plan.strong()));
        if plan.delivery == sender::Delivery::Reliable {
            self.anchor = n;
        }
        Ok(Flight {
            plan,
            digest,
            inline,
        })
    }
    pub fn ack(&mut self, k: u64, rtt: Duration) -> Result<()> {
        let &(digest, when, strong) = self.pending.get(&k).context("unsent or stale state")?;
        self.transcript.update(digest);
        self.policy.ack(k, strong, when);
        if k == self.latest() && k == self.ack + 1 && k > self.anchor {
            self.timer.sample(Instant::now(), rtt, when.elapsed());
        }
        self.ack = k;
        self.templates.cache.ack(k);
        if let Some(h) = &mut self.history {
            h.ack(k);
        }
        self.pending.retain(|&n, _| n > k);
        self.progress = Instant::now();
        Ok(())
    }
    pub fn repair_deadline(&self, rtt: Duration) -> Option<Instant> {
        let n = self.latest();
        if n <= self.anchor.max(self.ack) {
            return None;
        }
        let d = if n == self.ack + 1 {
            self.timer.delay(Instant::now(), rtt)
        } else {
            rtt * 2 + Duration::from_millis(50)
        };
        Some(self.progress + d)
    }
    pub fn wake(&self, rtt: Duration) -> Option<Instant> {
        self.shared
            .deadline()
            .into_iter()
            .chain(self.history.as_ref().and_then(history::History::deadline))
            .chain(self.repair_deadline(rtt))
            .min()
    }
    pub fn reject(&mut self, k: u64, enc: &Encoder) -> Result<Option<Flight>> {
        ensure!(k > 0 && k <= self.latest(), "invalid rejection");
        if k <= self.ack.max(self.reset_through) {
            return Ok(None);
        }
        self.reset_through = self.latest();
        let fix = self.repair(enc, true)?;
        if let Some(c) = &mut self.templates.cost {
            c.reject(fix.plan.body.len() + 8);
        }
        Ok(Some(fix))
    }
    pub fn repair(&mut self, enc: &Encoder, full: bool) -> Result<Flight> {
        let n = enc.screen().n;
        let digest = self.pending.get(&n).context("no outstanding state")?.0;
        let (base, anchor) = if full {
            (0, 0)
        } else {
            (self.ack, self.anchor)
        };
        let plan = sender::plan(enc, None, V7, base, anchor, 0)?;
        ensure!(!full || plan.snapshot, "expected a reset snapshot");
        // The original flight may win the race. Do not upgrade its proof.
        self.anchor = n;
        self.reset();
        Ok(Flight {
            plan,
            digest,
            inline: false,
        })
    }
}
pub(super) enum Action {
    Skip,
    Reject(u64),
    Display(u64, Vec<u8>),
}
pub(super) struct Rx {
    history: Option<history::History>,
    shared: shared::Shared,
    templates: retern::template::Cache,
    grid: GridDigest,
    transcript: Sha256,
    rejected: u64,
    waiting: Option<(u64, u64, Vec<u8>)>,
}
impl Default for Rx {
    fn default() -> Self {
        Self {
            history: None,
            shared: shared::Shared::new(false),
            templates: Default::default(),
            grid: Default::default(),
            transcript: Sha256::new(),
            rejected: 0,
            waiting: None,
        }
    }
}
impl Rx {
    pub fn enable_history(&mut self) {
        self.history = Some(history::History::new(false));
    }
    pub fn receipt(&self) -> [u8; 32] {
        self.transcript.clone().finalize().into()
    }
    pub fn input(&mut self, n: u64, bytes: &[u8]) {
        self.shared.input(n, bytes, Instant::now());
    }
    pub fn reset(&mut self) {
        self.shared.reset();
        if let Some(h) = &mut self.history {
            h.reset();
        }
        self.templates = Default::default();
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.shared
            .deadline()
            .into_iter()
            .chain(self.history.as_ref().and_then(history::History::deadline))
            .min()
    }
    pub fn expire(&mut self) {
        let now = Instant::now();
        if let Some(h) = &mut self.history {
            h.expire(now);
        }
        if self.shared.expire(now) {
            self.templates = Default::default();
        }
    }
    pub fn ready(&mut self, n: u64) -> Option<Vec<u8>> {
        if self.waiting.as_ref().is_some_and(|w| w.1 <= n) {
            self.waiting.take().map(|w| w.2)
        } else {
            None
        }
    }
    pub fn apply(&mut self, view: &mut Screen, data: Vec<u8>) -> Result<Action> {
        let checkpoint = data.first() == Some(&0x5d);
        let body = if checkpoint {
            data.get(5..).context("truncated checkpoint")?
        } else {
            &data
        };
        let raw = retern::unpack(body)?;
        let historical = retern::template::is_history(&raw);
        let reference = historical
            || retern::template::is_reference(&raw)
            || retern::template::uses_input(&raw);
        let (target, base) = if historical {
            ensure!(self.history.is_some(), "unnegotiated history reference");
            let h = retern::template::history::header(&raw)?;
            (h.target, h.base)
        } else if reference {
            retern::template::known_header(&raw)?
        } else {
            retern::header(&raw)?
        };
        ensure!(raw[0] != 0x31 || checkpoint, "missing snapshot checkpoint");
        if target <= view.n || !shared::accept(self.rejected, raw[0], target) {
            return Ok(Action::Skip);
        }
        if base > view.n {
            if self.waiting.as_ref().is_none_or(|w| target > w.0) {
                self.waiting = Some((target, base, data));
            }
            return Ok(Action::Skip);
        }
        self.expire();
        let direct = matches!(raw[0], 0x5e | 0x5f);
        let (bytes, digest) = if reference || checkpoint {
            let (body, guard) = if checkpoint {
                (body, &data[1..5])
            } else {
                let len = guard::width(raw[0]);
                ensure!(body.len() >= len + 2, "short reference");
                body.split_at(body.len() - len)
            };
            let packet = if historical {
                self.history
                    .as_ref()
                    .context("missing session history")?
                    .expand(body)?
            } else if reference {
                let input = self.shared.known(base, Instant::now());
                if direct {
                    retern::template::expand_direct(body, view, input)?
                } else {
                    self.templates.expand_known(body, input)?
                }
            } else {
                Some(raw.into_owned())
            };
            let verified = if let Some(bytes) = &packet {
                shared::checked_apply(view, &mut self.grid, bytes, guard)?
            } else {
                None
            };
            let Some(digest) = verified else {
                ensure!(
                    packet.as_ref().is_none_or(|p| p.first() != Some(&0x31)),
                    "invalid full checkpoint"
                );
                self.reset();
                self.waiting = None;
                self.rejected = target;
                return Ok(Action::Reject(target));
            };
            (packet.unwrap(), digest)
        } else {
            if !view.apply(&raw)? {
                return Ok(Action::Skip);
            }
            (raw.into_owned(), self.grid.digest(view, true))
        };
        self.shared.forget_input();
        if bytes[0] == 0x31 {
            self.rejected = 0;
            self.reset();
        } else if matches!(bytes[0], 0x30 | 0x40..=0x4f) {
            self.shared.touch(Instant::now());
        }
        if !direct {
            self.templates.remember(&bytes)?;
            if let Some(h) = &mut self.history {
                h.remember(&bytes, Instant::now())?;
            }
        }
        self.transcript.update(digest);
        Ok(Action::Display(base, bytes))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn grid() -> Encoder {
        let mut e = Encoder::default();
        e.commit(Vt::new(96, 24).unwrap().feed(1, b"initial").unwrap())
            .unwrap();
        e
    }
    fn update(e: &mut Encoder, ch: u8) -> Screen {
        let mut next = e.screen().clone();
        next.n += 1;
        std::sync::Arc::make_mut(&mut next.rows[0].cells)[15] = retern::Cell::from(ch);
        e.replace(next).unwrap()
    }
    pub(super) fn packet(job: Flight) -> Vec<u8> {
        if job.plan.strong() {
            let mut p = vec![0x5d];
            p.extend(&job.digest[..4]);
            p.extend(job.plan.body);
            p
        } else {
            job.plan.body
        }
    }
    #[tokio::test]
    async fn a_lost_tail_and_out_of_order_packets_converge() {
        let mut e = grid();
        let mut view = e.screen().clone();
        let mut tx = Tx::new(1);
        let mut rx = Rx::default();
        let old = update(&mut e, b'a');
        let first = tx.publish(&e, Some(&old), 1200).unwrap();
        assert_eq!(first.plan.delivery, sender::Delivery::Datagram);
        assert!(tx.repair_deadline(Duration::from_millis(40)).is_some());
        let old = update(&mut e, b'b');
        let second = tx.publish(&e, Some(&old), 1200).unwrap();
        assert!(matches!(
            rx.apply(&mut view, packet(second)).unwrap(),
            Action::Display(..)
        ));
        assert!(matches!(
            rx.apply(&mut view, packet(first)).unwrap(),
            Action::Skip
        ));
        assert_eq!(view, *e.screen());
        tx.ack(3, Duration::from_millis(40)).unwrap();
        assert!(tx.ack(3, Duration::ZERO).is_err());
        assert!(tx.ack(4, Duration::ZERO).is_err());
        let old = update(&mut e, b'c');
        let lost = tx.publish(&e, Some(&old), 1200).unwrap();
        assert_eq!(lost.plan.delivery, sender::Delivery::Datagram);
        let fix = tx.repair(&e, false).unwrap();
        assert_eq!(fix.plan.delivery, sender::Delivery::Reliable);
        rx.apply(&mut view, packet(fix)).unwrap();
        assert_eq!(view, *e.screen());
        tx.ack(view.n, Duration::ZERO).unwrap();
        assert_eq!(tx.receipt(), rx.receipt());
    }
    #[tokio::test]
    async fn corrupted_checkpoint_never_reaches_the_live_grid() {
        let mut e = grid();
        let mut view = e.screen().clone();
        let before = view.clone();
        let mut tx = Tx::new(1);
        let mut rx = Rx::default();
        let old = update(&mut e, b'x');
        let mut p = packet(tx.publish(&e, Some(&old), 1200).unwrap());
        assert_eq!(p[0], 0x5d);
        p[1] ^= 1;
        assert!(matches!(rx.apply(&mut view, p).unwrap(), Action::Reject(2)));
        assert_eq!(view, before);
        let fix = tx.repair(&e, true).unwrap();
        assert!(fix.plan.snapshot);
        rx.apply(&mut view, packet(fix)).unwrap();
        assert_eq!(view, *e.screen());
    }

    #[tokio::test]
    async fn wait_for_reliable_base_before_expanding() {
        let mut e = grid();
        let mut tx = Tx::new(0);
        let mut rx = Rx::default();
        let mut view = Screen::default();
        let anchor = packet(tx.publish(&e, None, 1200).unwrap());
        let old = update(&mut e, b'X');
        let delta = packet(tx.publish(&e, Some(&old), 1200).unwrap());
        assert!(matches!(rx.apply(&mut view, delta).unwrap(), Action::Skip));
        assert!(rx.ready(0).is_none());
        rx.apply(&mut view, anchor).unwrap();
        let ready = rx.ready(view.n).unwrap();
        rx.apply(&mut view, ready).unwrap();
        assert_eq!(&view, e.screen());
        assert!(rx.ready(view.n).is_none());
    }

    #[tokio::test]
    async fn no_publication_or_guess_after_context_is_lost() {
        for priced in [false, true] {
            let mut e = grid();
            let mut tx = Tx::new(1);
            if priced {
                tx.enable_cost();
            }
            let mut rx = Rx::default();
            let mut view = e.screen().clone();
            let block = b"0123456789abcdef";
            tx.input(block);
            let mut next = view.clone();
            next.n += 1;
            let start = next.cursor.0 as usize;
            let cells = Arc::make_mut(&mut next.rows[0].cells);
            for (i, &ch) in block.iter().enumerate() {
                cells[start + i] = retern::Cell::from(ch);
            }
            next.cursor.0 += block.len() as u16;
            let old = e.replace(next).unwrap();
            let f = tx.publish(&e, Some(&old), 1200).unwrap();
            assert!(retern::template::uses_input(&f.plan.body));
            let p = packet(f);
            rx.input(1, block);
            rx.reset();
            assert!(matches!(
                rx.apply(&mut view, p.clone()).unwrap(),
                Action::Reject(2)
            ));
            assert_eq!(view, old);
            assert!(matches!(rx.apply(&mut view, p).unwrap(), Action::Skip));
            let reset = tx.reject(2, &e).unwrap().unwrap();
            assert!(!reset.inline && reset.plan.snapshot);
            assert_eq!(reset.plan.delivery, sender::Delivery::Reliable);
            assert!(tx.reject(2, &e).unwrap().is_none());
            if let Some(c) = &tx.templates.cost {
                assert_eq!(c.rejects, 1);
                assert!(c.risk() > 0);
            }
            rx.apply(&mut view, packet(reset)).unwrap();
            assert_eq!(&view, e.screen());
            tx.ack(2, Duration::ZERO).unwrap();
            assert_eq!(rx.receipt(), tx.receipt());
        }
    }

    #[tokio::test]
    async fn full_window_defers_final_publication() {
        let mut e = grid();
        let mut tx = Tx::new(1);
        for i in 0..pacing::WINDOW {
            let old = update(&mut e, b'A' + i as u8);
            tx.publish(&e, Some(&old), 1200).unwrap();
        }
        let old = update(&mut e, b'z');
        assert!(tx.publish(&e, Some(&old), 1200).is_err());
        tx.ack(2, Duration::ZERO).unwrap();
        tx.publish(&e, Some(&old), 1200).unwrap();
        assert_eq!(tx.outstanding(), pacing::WINDOW);
    }

    #[tokio::test]
    async fn sleeping_template_search_still_checks_a_fresh_input_block() {
        let mut e = grid();
        let mut tx = Tx::new(1);
        tx.enable_cost();
        for _ in 0..8 {
            tx.templates.cost.as_mut().unwrap().record(0, 10_000);
        }
        let block = b"abcdefgh";
        tx.input(block);
        let mut next = e.screen().clone();
        next.n += 1;
        let cells = Arc::make_mut(&mut next.rows[0].cells);
        for (i, &ch) in block.iter().enumerate() {
            cells[next.cursor.0 as usize + i] = retern::Cell::from(ch);
        }
        next.cursor.0 += block.len() as u16;
        let old = e.replace(next).unwrap();
        let f = tx.publish(&e, Some(&old), 1200).unwrap();
        assert_eq!(f.plan.body[0], 0x5e);
        assert_eq!(tx.templates.cost.as_ref().unwrap().skipped, 1);
    }

    #[tokio::test]
    async fn v3_prices_reference_before_committing_to_a_stream() {
        for (warm, minimum, mode) in [
            (0, 7, guard::Mode::Due),
            (1, 7, guard::Mode::Watch),
            (5, 4, guard::Mode::Stable),
        ] {
            for mtu in [0, minimum - 1, minimum, 1200] {
                let mut e = grid();
                let mut view = e.screen().clone();
                let mut rx = Rx::default();
                let mut tx = Tx::new(1);
                tx.enable_cost();
                for k in 0..warm {
                    let old = update(&mut e, b'a' + k);
                    let f = tx.publish(&e, Some(&old), 1200).unwrap();
                    rx.apply(&mut view, packet(f)).unwrap();
                    tx.ack(view.n, Duration::ZERO).unwrap();
                }
                let block = b"0123456789abcdef";
                tx.input(block);
                rx.input(view.n, block);
                let mut next = view.clone();
                next.n += 1;
                let start = next.cursor.0 as usize;
                let cells = Arc::make_mut(&mut next.rows[0].cells);
                for (i, &ch) in block.iter().enumerate() {
                    cells[start + i] = retern::Cell::from(ch);
                }
                next.cursor.0 += block.len() as u16;
                let old = e.replace(next).unwrap();
                let f = tx.publish(&e, Some(&old), mtu).unwrap();
                assert_eq!(f.plan.mode, mode);
                if mtu < minimum {
                    assert_eq!(f.plan.delivery, sender::Delivery::Reliable);
                    assert!(!retern::template::uses_input(&f.plan.body));
                } else {
                    assert_eq!(f.plan.delivery, sender::Delivery::Datagram);
                    assert!(f.plan.reference());
                    assert_eq!(
                        f.plan.body.len() + 5 * usize::from(f.plan.strong()),
                        minimum
                    );
                }
                let p = packet(f);
                assert!(matches!(
                    rx.apply(&mut view, p).unwrap(),
                    Action::Display(..)
                ));
                tx.ack(view.n, Duration::ZERO).unwrap();
                assert_eq!(&view, e.screen());
                assert_eq!(tx.receipt(), rx.receipt());
            }
        }
    }
}

#[cfg(test)]
#[path = "flow/history_tests.rs"]
mod history_tests;
