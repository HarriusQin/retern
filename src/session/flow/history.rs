//! Time-bounded, per-connection reuse of confirmed ordinary deltas.
//! A hash or detected period is only a lookup hint. Every reused byte
//! must match the newly encoded target before this sender publishes it.
use super::*;
use retern::template::history as wire;
use std::{collections::hash_map::RandomState, hash::BuildHasher};

const COUNT: usize = 128;
pub(super) struct Entry {
    n: u64,
    expires: Instant,
    acked: bool,
    kind: u8,
    payload: Zeroizing<Vec<u8>>,
}
pub(super) struct History {
    sender: bool,
    entries: Box<[Option<Entry>]>,
    until: Option<Instant>,
    hash: RandomState,
    index: Box<[u64; COUNT]>,
    period: u64,
    search: cost::Selector,
    hits: usize,
    periodic: usize,
    splices: usize,
    saved: usize,
    expired: usize,
}
pub(super) struct Offer {
    body: Vec<u8>,
    price: usize,
    pub optimal: bool,
    periodic: bool,
}

impl History {
    pub fn new(sender: bool) -> Self {
        Self {
            sender,
            entries: (0..COUNT).map(|_| None).collect(),
            until: None,
            hash: RandomState::new(),
            index: Box::new([0; COUNT]),
            period: 0,
            search: Default::default(),
            hits: 0,
            periodic: 0,
            splices: 0,
            saved: 0,
            expired: 0,
        }
    }
    pub fn report(&self) {
        println!(
            "history_v4=1 hits={} periodic={} splices={} saved={} expired={} history_skipped={}",
            self.hits, self.periodic, self.splices, self.saved, self.expired, self.search.skipped
        );
    }
    pub fn reset(&mut self) {
        self.entries.fill_with(|| None);
        self.index.fill(0);
        self.period = 0;
        self.until = None;
        self.search.reset_search();
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.until
    }
    pub fn expire(&mut self, now: Instant) {
        if self.until.is_none_or(|t| t > now) {
            return;
        }
        self.until = None;
        for slot in &mut self.entries {
            if let Some(e) = slot {
                if e.expires <= now {
                    *slot = None;
                    self.expired += 1;
                } else {
                    self.until = Some(self.until.map_or(e.expires, |t| t.min(e.expires)));
                }
            }
        }
        if self.until.is_none() {
            self.reset();
        }
    }
    pub fn get(&self, n: u64) -> Option<&Entry> {
        self.entries[n as usize % COUNT]
            .as_ref()
            .filter(|e| e.n == n && e.acked)
    }
    pub fn ack(&mut self, n: u64) {
        if let Some(e) = &mut self.entries[n as usize % COUNT]
            && e.n == n
        {
            e.acked = true;
            self.index[n as usize % COUNT] = self.hash.hash_one((e.kind, e.payload.as_slice()));
        }
    }
    pub fn forget(&mut self, n: u64) {
        let slot = &mut self.entries[n as usize % COUNT];
        if slot.as_ref().is_some_and(|e| e.n == n) {
            *slot = None;
        }
    }
    pub fn remember(&mut self, raw: &[u8], now: Instant) -> Result<()> {
        if let Some(d) = wire::delta(raw)? {
            self.store(&d, now);
        }
        Ok(())
    }
    fn store(&mut self, d: &wire::Delta<'_>, now: Instant) {
        let expires = now + Duration::from_secs(if self.sender { 8 } else { 16 });
        self.until.get_or_insert(expires);
        self.entries[d.target as usize % COUNT] = Some(Entry {
            n: d.target,
            expires,
            acked: !self.sender,
            kind: d.kind,
            payload: Zeroizing::new(d.payload.to_vec()),
        });
    }
    pub fn expand(&self, body: &[u8]) -> Result<Option<Vec<u8>>> {
        let h = wire::header(body)?;
        let Some(e) = self.get(h.source) else {
            return Ok(None);
        };
        wire::expand(body, e.kind, &e.payload).map(Some)
    }
    fn exact(&self, d: &wire::Delta<'_>, source: u64) -> bool {
        source <= d.base
            && d.target - source < COUNT as u64
            && self
                .get(source)
                .is_some_and(|e| e.kind == d.kind && e.payload.as_slice() == d.payload)
    }
    // A single literal replacement can keep an entire line or layout on
    // either side of a new field. At most eight recent candidates compete.
    fn splice(&self, d: &wire::Delta<'_>, mut ceiling: usize) -> Option<Vec<u8>> {
        let mut best = None;
        for age in (d.target - d.base)
            ..=(d.target - d.base)
                .saturating_add(7)
                .min(127)
                .min(d.target - 1)
        {
            let Some(e) = self.get(d.target - age) else {
                continue;
            };
            if e.kind != d.kind {
                continue;
            }
            let a = e.payload.as_slice();
            let b = d.payload;
            let start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
            let tail = a[start..]
                .iter()
                .rev()
                .zip(b[start..].iter().rev())
                .take_while(|(x, y)| x == y)
                .count();
            let insert = &b[start..b.len() - tail];
            if start + tail < 12 || insert.len() + 6 >= ceiling {
                continue;
            }
            let edit = wire::Splice {
                start,
                remove: a.len() - start - tail,
                insert,
            };
            let packet = wire::reference(d.target, d.base, age, Some(edit));
            if packet.len() < ceiling {
                ceiling = packet.len();
                best = Some(packet);
            }
        }
        best
    }
    pub fn offer(
        &mut self,
        plan: &sender::Plan,
        now: Instant,
        cost: &cost::Selector,
    ) -> Result<Option<Offer>> {
        self.expire(now);
        if plan.snapshot {
            self.reset();
        }
        if plan.delivery != sender::Delivery::Datagram || plan.repair {
            return Ok(None);
        }
        let raw = plan.uncompressed.as_deref().unwrap_or(&plan.body);
        let Some(d) = wire::delta(raw)? else {
            return Ok(None);
        };
        let predicted = d.target.saturating_sub(self.period);
        let periodic = self.period > 0 && self.exact(&d, predicted);
        let source = if periodic {
            Some(predicted)
        } else {
            // Keep one fingerprint per generation. A colliding value may
            // trigger a full comparison, but cannot hide any other slot.
            let key = self.hash.hash_one((d.kind, d.payload));
            (d.target.saturating_sub(COUNT as u64 - 1)..=d.base)
                .rev()
                .find(|&n| self.index[n as usize % COUNT] == key && self.exact(&d, n))
        };
        let wire = plan.body.len();
        let mut trial = None;
        let body = if let Some(source) = source {
            self.period = d.target - source;
            Some(wire::reference(d.target, d.base, self.period, None))
        } else if wire >= 16 && d.payload.len() >= 16 && self.search.search() {
            trial = Some(std::time::Instant::now());
            self.splice(&d, wire.min(cost.mtu.saturating_add(1)))
        } else {
            None
        };
        self.store(&d, now);
        let mut benefit = 0;
        let offer = body.and_then(|body| {
            let price = body.len() + plan.mode.cost(body[0], plan.target);
            let gain = cost.gain(wire, price);
            if price >= wire || price > cost.mtu || gain <= cost.risk() {
                return None;
            }
            benefit = gain - cost.risk();
            let optimal = body[0] <= 3 || (body[0] <= 15 && plan.mode != guard::Mode::Stable);
            Some(Offer {
                body,
                price,
                optimal,
                periodic,
            })
        });
        if let Some(t) = trial {
            self.search.record(benefit, t.elapsed().as_nanos());
        }
        Ok(offer)
    }
    pub fn choose(&mut self, plan: &mut sender::Plan, offer: Option<Offer>, digest: &[u8; 32]) {
        if let Some(mut o) = offer {
            let prior = plan.body.len()
                + 5 * usize::from(plan.reference() && plan.mode == guard::Mode::Watch);
            if o.price < prior || (o.optimal && o.price == prior) {
                self.hits += 1;
                self.periodic += usize::from(o.periodic);
                self.splices += usize::from(o.body[0] == 0x16);
                self.saved += prior - o.price;
                if !plan.mode.strong(true) {
                    o.body.extend_from_slice(&digest[..guard::width(o.body[0])]);
                }
                plan.body = o.body;
            }
        }
        // Direct input writes are free to reconstruct different canonical bytes.
        if matches!(plan.body[0], 0x5e | 0x5f) {
            self.forget(plan.target);
        }
    }
}
