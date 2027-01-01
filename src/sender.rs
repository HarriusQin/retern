//! The source chooses a lossless representation and delivery contract.
//! No rendering commands, local terminal capabilities or frontend state.
use crate::{Encoder, Result, Screen, Version, guard::Mode};

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Reliable,
    Datagram,
}

pub struct Plan {
    pub mode: Mode,
    pub body: Vec<u8>,
    // The selected v4 payload before Zstd. Avoid decompressing our own output.
    pub(crate) uncompressed: Option<Vec<u8>>,
    pub delivery: Delivery,
    pub target: u64,
    pub snapshot: bool,
    pub echo: bool,
    pub repair: bool,
    pub reference_bytes: usize,
    pub blank_map: bool,
    pub residual: bool,
}

impl Plan {
    pub fn reference(&self) -> bool {
        self.delivery == Delivery::Datagram
            && (retern::template::is_reference(&self.body)
                || retern::template::uses_input(&self.body)
                || retern::template::is_history(&self.body))
    }
    pub fn strong(&self) -> bool {
        self.snapshot || self.mode.strong(self.reference())
    }
}

/// The acknowledged state and the last ordered state are different facts.
/// Only the latter can imply a sequence number. A repair has no predecessor
/// argument and must remain valid over the whole unacknowledged interval.
pub fn plan(
    enc: &Encoder,
    previous: Option<&Screen>,
    version: Version,
    ack: u64,
    anchor: u64,
    mtu: usize,
) -> Result<Plan> {
    let repair = previous.is_none();
    let mut raw = if repair {
        enc.encode(ack)
    } else if version.modern() {
        enc.compact(ack.max(anchor))
    } else {
        enc.encode(ack.max(anchor))
    };
    let (target, base) = retern::header(&raw)?;
    let snapshot = raw[0] == 0x31;
    let echo = matches!(raw[0], 0xa0..=0xfe);
    let mut body = retern::pack(&raw)?;
    let reference_bytes = body.len();
    if version.conditional() && echo && base == anchor {
        body.truncate(1);
        body[0] &= 0x7f;
    } else if version.conditional()
        && raw[0] == 0x30
        && base == target - 1
        && let Some(old) = previous
        && old.n == base
        && let Some(smaller) = enc.screen().residual(old, body.len())
    {
        body = smaller;
    }
    // Even a one-range map needs at least 11 bytes. Compare actual packed
    // bodies, retaining the same base, delivery eligibility and repair rules.
    let mut blank_map = false;
    if version.conditional()
        && raw[0] == 0x30
        && body.len() > 11
        && let Some(alternative) = enc.blank_map(base)
        && alternative.len() <= retern::LIMIT
        && let Ok(packed) = retern::pack(&alternative)
        && packed.len() < body.len()
    {
        body = packed;
        raw = alternative;
        blank_map = true;
    }
    let delivery = if !repair && !snapshot && !echo && body.len() <= mtu {
        Delivery::Datagram
    } else {
        Delivery::Reliable
    };
    let uncompressed =
        (version.templates() && delivery == Delivery::Datagram && body[0] == 0x32).then_some(raw);
    Ok(Plan {
        mode: if version == Version::V7 {
            Mode::Due
        } else {
            Mode::Fixed
        },
        residual: !echo && matches!(body[0], 0x40..=0x4f),
        body,
        uncompressed,
        delivery,
        target,
        snapshot,
        echo,
        repair,
        reference_bytes,
        blank_map,
    })
}

/// Per-session stats. V5 never transmits a template on the repair lane.
#[derive(Default)]
pub struct Templates {
    pub cost: Option<crate::session::cost::Selector>,
    pub cache: retern::template::Cache,
    pub attempts: usize,
    pub hits: usize,
    pub linear: usize,
    pub saved: usize,
    pub ns: u128,
    pub input_hits: usize,
    pub input_saved: usize,
    pub guard_bytes: usize,
    pub guard_rejects: usize,
    pub resets: usize,
}
impl Templates {
    pub fn select(
        &mut self,
        plan: &mut Plan,
        mut context: Option<&mut crate::shared::Shared>,
        digest: &[u8; 32],
        old: &Screen,
        new: &Screen,
    ) -> Result<()> {
        let now = tokio::time::Instant::now();
        if let Some(ctx) = context.as_deref_mut() {
            if ctx.expire(now) || plan.snapshot {
                if let Some(c) = &mut self.cost {
                    c.reset_search();
                }
                self.cache = Default::default();
            }
            if plan.snapshot {
                ctx.reset();
            }
        }
        if plan.delivery != Delivery::Datagram || plan.repair {
            return Ok(());
        }
        let t = std::time::Instant::now();
        let mut direct_only = false;
        if let Some(ctx) = context.as_deref_mut() {
            // A direct write needs no prior template. During backoff check
            // just that candidate without scanning or refreshing the cache.
            let block_input = ctx.known(plan.target - 1, now).len() >= 2;
            let search = match &mut self.cost {
                Some(c) => c.search(),
                None => block_input || ctx.search(),
            };
            if search {
                ctx.touch(now);
            } else if block_input {
                direct_only = true;
            } else {
                return Ok(());
            }
        }
        self.attempts += 1;
        let wire = plan.body.len();
        // The normal candidate may need a stream. Still allow a smaller
        // reference to compete, but never send it over the datagram limit.
        let ceiling = self
            .cost
            .as_ref()
            .map_or(wire, |c| wire.min(c.mtu.saturating_add(1)));
        let raw = plan.uncompressed.as_deref().unwrap_or(&plan.body);
        let input = context
            .as_ref()
            .map_or(&[][..], |c| c.known(plan.target - 1, now));
        let choice = if direct_only {
            retern::template::Choice {
                packet: None,
                v5_len: ceiling,
                fallback: None,
            }
        } else if plan.mode == Mode::Fixed {
            self.cache.offer_known(raw, wire, input)?
        } else {
            self.cache.offer_priced(raw, ceiling, input, |kind| {
                plan.mode.cost(kind, plan.target)
            })?
        };
        let mut selected = choice.packet;
        let mut benefit = 0;
        if input.len() >= 2
            && choice.v5_len > 2 + plan.mode.cost(0x5f, plan.target)
            && let Some(block) = retern::template::direct(old, new, input)
            && block.len() + plan.mode.cost(block[0], plan.target) < choice.v5_len
            && selected.as_ref().is_none_or(|p| {
                if self.cost.is_some() {
                    block.len() + plan.mode.cost(block[0], plan.target)
                        < p.len() + plan.mode.cost(p[0], plan.target)
                } else {
                    block.len() < p.len()
                }
            })
        {
            // Direct writes reconstruct the grid, not necessarily the sender's
            // exact v4 syntax. Neither side may use this encoding as a template.
            self.cache.invalidate(plan.target);
            selected = Some(block);
        }
        if let Some(ctx) = context {
            if let Some(packet) = &selected
                && retern::template::uses_input(packet)
                && packet.len() + plan.mode.cost(packet[0], plan.target) >= choice.v5_len
            {
                selected = choice.fallback;
                self.guard_rejects += 1;
            }
            if let (Some(c), Some(packet)) = (&mut self.cost, &selected) {
                let size = packet.len() + plan.mode.cost(packet[0], plan.target);
                let gain = c.gain(wire, size);
                if size > c.mtu || gain <= c.risk() {
                    c.refused += 1;
                    selected = None;
                } else {
                    benefit = gain - c.risk();
                    c.net_bytes += wire - size;
                    c.rescued += usize::from(wire > c.mtu);
                }
            }
            if let Some(packet) = &mut selected {
                let len = plan.mode.cost(packet[0], plan.target);
                let uses = retern::template::uses_input(packet);
                // Require a strict improvement over the best non-input choice.
                let budget = if uses { choice.v5_len } else { wire };
                if packet.len() + len >= budget {
                    selected = None;
                    self.guard_rejects += 1;
                } else {
                    if !plan.mode.strong(true) {
                        packet.extend_from_slice(&digest[..len]);
                        self.guard_bytes += len;
                    }
                    if uses {
                        self.input_saved += choice.v5_len
                            - packet.len()
                            - if plan.mode == Mode::Watch { len } else { 0 };
                        self.input_hits += 1;
                    }
                }
            }
            if self.cost.is_none() {
                ctx.record(selected.is_some());
            }
        }
        if let Some(packet) = selected {
            self.hits += 1;
            self.linear +=
                usize::from(packet[0] != 0x5c && packet[0] & 15 >= 8 && packet[0] & 15 <= 11);
            self.saved += wire - packet.len();
            plan.body = packet;
        }
        let ns = t.elapsed().as_nanos();
        self.ns += ns;
        if !direct_only && let Some(c) = &mut self.cost {
            c.record(benefit, ns);
        }
        Ok(())
    }
    pub fn report_shared(&self, s: &crate::shared::Shared) {
        println!(
            "shared_hits={} shared_saved={} guard_bytes={} guard_rejects={} context_resets={} input_expired={} cache_expired={} paused={}",
            self.input_hits,
            self.input_saved,
            self.guard_bytes,
            self.guard_rejects,
            self.resets,
            s.input_expired,
            s.cache_expired,
            s.paused
        );
    }
    pub fn report(&self) {
        println!(
            "template_attempts={} template_hits={} template_linear={} template_saved={} template_ns={}",
            self.attempts, self.hits, self.linear, self.saved, self.ns
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{V4, Vt};

    #[test]
    fn same_grid_different_receiver_baselines() {
        let mut vt = Vt::new(24, 4).unwrap();
        let mut enc = Encoder::default();
        let first = vt.feed(1, b"base").unwrap();
        enc.commit(first.clone()).unwrap();
        let prior = vt.feed(2, b"X").unwrap();
        enc.commit(prior.clone()).unwrap();
        let next = vt.feed(3, b"Z").unwrap();
        enc.commit(next.clone()).unwrap();
        let implicit = plan(&enc, Some(&prior), V4, 0, 2, 1200).unwrap();
        assert_eq!(implicit.body, b"Z");
        assert_eq!(implicit.delivery, Delivery::Reliable);
        let explicit = plan(&enc, Some(&prior), V4, 2, 1, 1200).unwrap();
        assert_eq!(explicit.body, [0x80 | b'Z', 3]);
        let fallback = plan(&enc, Some(&prior), V4, 1, 1, 1200).unwrap();
        assert_eq!(fallback.delivery, Delivery::Datagram);
        for mut screen in [first.clone(), prior.clone()] {
            assert!(screen.apply(&fallback.body).unwrap());
            assert_eq!(screen, next);
        }
        let repair = plan(&enc, None, V4, 1, 1, 1200).unwrap();
        assert_eq!(repair.delivery, Delivery::Reliable);
        let mut restored = first;
        assert!(restored.apply(&repair.body).unwrap());
        assert_eq!(restored, next);
    }

    #[test]
    fn blank_map_repairs_every_base_and_preserves_styled_spaces() {
        let mut vt = Vt::new(96, 24).unwrap();
        let mut enc = Encoder::default();
        let data = (2..24)
            .filter(|&i| i != 8) // row 8 is nonblank only in the missed middle frame
            .map(|i| format!("\x1b[{i};1H{}", "A".repeat(88)))
            .collect::<String>();
        let first = vt.feed(1, data.as_bytes()).unwrap();
        enc.commit(first.clone()).unwrap();
        let prior = vt.feed(2, b"\x1b[8;5Hhello\x1b[24;1Hfooter").unwrap();
        enc.commit(prior.clone()).unwrap();
        let mut next = prior.clone();
        next.n = 3;
        for row in &mut next.rows[1..23] {
            row.cells = vec![retern::Cell::default(); 96].into();
        }
        std::sync::Arc::make_mut(&mut next.rows[5].cells)[3].style = 1 << 50;
        next.rows[1..23].rotate_left(2);
        enc.commit(next.clone()).unwrap();
        for (prev, base) in [(Some(&prior), 2), (None, 1)] {
            let p = plan(&enc, prev, V4, base, base, 1200).unwrap();
            println!(
                "blank map base={base} reference={} selected={}",
                p.reference_bytes,
                p.body.len()
            );
            assert!(p.body.len() < p.reference_bytes);
            assert!(p.blank_map);
            assert_eq!(
                retern::header(&retern::unpack(&p.body).unwrap()).unwrap(),
                (3, base)
            );
            assert_eq!(
                p.delivery,
                if prev.is_some() {
                    Delivery::Datagram
                } else {
                    Delivery::Reliable
                }
            );
            for s in [&first, &prior].into_iter().filter(|s| s.n >= base) {
                let mut restored = s.clone();
                assert!(restored.apply(&p.body).unwrap());
                assert_eq!(restored, next);
            }
        }
    }
}
