//! Optional sender-side measurements. No history is shared with the codec.
//! Only aggregate counts leave the process. Never log inputs, templates or row hashes.
use crate::{GridDigest, Result, Screen, sender::Plan};
use std::collections::{HashMap, VecDeque};

const AGE: u64 = 8;

#[derive(Default)]
struct Record {
    n: u64,
    acked: bool,
    template: Option<Vec<u8>>,
    rows: Vec<[u8; 32]>,
}

#[derive(Default)]
pub(crate) struct Audit {
    history: VecDeque<Record>,
    key: Option<u8>,
    have_input: bool,
    frames: usize,
    comparable: usize,
    cells: usize,
    same: usize,
    moved: usize,
    paint: usize,
    text: usize,
    both: usize,
    cursor_same: usize,
    changed_rows: usize,
    returning_rows: usize,
    keys: usize,
    key_visible: usize,
    echoes: usize,
    echo_match: usize,
    eligible: usize,
    eligible_bytes: usize,
    exact: usize,
    patches: usize,
    saved: usize,
}

fn size(n: u64) -> usize {
    ((64 - n.leading_zeros() as usize).max(1)).div_ceil(7)
}

use retern::template::normalize;

// One opcode with age 1..8 and a patch flag, followed by the target.
// A patch adds a count and up to four (skipped bytes, replacement byte) pairs.
fn patch_cost(old: &[u8], new: &[u8]) -> Option<usize> {
    if old.len() != new.len() {
        return None;
    }
    let (mut count, mut cursor, mut cost) = (0, 0, 0);
    for (i, (a, b)) in old.iter().zip(new).enumerate() {
        if a != b {
            count += 1;
            if count > 4 {
                return None;
            }
            cost += size((i - cursor) as u64) + 1;
            cursor = i + 1;
        }
    }
    Some(cost + usize::from(count != 0))
}

impl Audit {
    pub(crate) fn ack(&mut self, n: u64) {
        if let Some(r) = self.history.iter_mut().find(|r| r.n == n) {
            r.acked = true;
        }
    }
    pub(crate) fn repair(&mut self, n: u64) {
        // An ACK may refer to a different representation of this same state.
        if let Some(r) = self.history.iter_mut().find(|r| r.n == n) {
            r.template = None;
        }
    }
    pub(crate) fn input(&mut self, bytes: &[u8]) {
        self.key = match bytes {
            [ch @ 32..=126] if !self.have_input => Some(*ch),
            _ => None,
        };
        self.have_input = true;
    }
    fn take_key(&mut self) -> Option<u8> {
        self.have_input = false;
        self.key.take()
    }
    fn compare(&mut self, old: &Screen, new: &Screen, key: Option<u8>) {
        self.comparable += 1;
        self.cursor_same += usize::from(new.cursor == old.cursor);
        let rows: HashMap<_, _> = old.rows.iter().map(|r| (r.id, &r.cells)).collect();
        let mut found = false;
        for (o, r) in old.rows.iter().zip(&new.rows) {
            let source = rows.get(&r.id);
            self.cells += r.cells.len();
            for (x, (a, b)) in o.cells.iter().zip(r.cells.iter()).enumerate() {
                if a == b {
                    self.same += 1;
                    continue;
                }
                if o.id != r.id && source.is_some_and(|t| &t[x] == b) {
                    self.moved += 1;
                    continue;
                }
                if (a.width, &a.text) == (b.width, &b.text) {
                    self.paint += 1;
                } else {
                    found |= key.is_some_and(|ch| b.text.as_bytes() == [ch]);
                    if (a.style, a.line_color) == (b.style, b.line_color) {
                        self.text += 1;
                    } else {
                        self.both += 1;
                    }
                }
            }
        }
        self.key_visible += usize::from(found);
    }
    fn template(&mut self, n: u64, body: &[u8], wire: usize) {
        self.eligible += 1;
        self.eligible_bytes += wire;
        let best = self
            .history
            .iter()
            .filter(|r| r.acked && n - r.n <= AGE)
            .filter_map(|r| patch_cost(r.template.as_deref()?, body))
            .min();
        if let Some(extra) = best {
            let bytes = 1 + size(n) + extra;
            if bytes < wire {
                self.saved += wire - bytes;
                self.exact += usize::from(extra == 0);
                self.patches += usize::from(extra != 0);
            }
        }
        self.history.push_back(Record {
            n,
            template: Some(body.to_vec()),
            ..Record::default()
        });
    }
    pub(crate) fn frame(
        &mut self,
        old: &Screen,
        new: &Screen,
        grid: &GridDigest,
        plan: &Plan,
    ) -> Result<()> {
        self.frames += 1;
        let n = new.n;
        let key = self.take_key();
        self.keys += usize::from(key.is_some());
        let comparable = old.n != 0
            && old.alt == new.alt
            && old.rows.len() == new.rows.len()
            && old.rows[0].cells.len() == new.rows[0].cells.len();
        if comparable {
            self.compare(old, new, key);
        }
        if !comparable || plan.snapshot {
            self.history.clear();
        }
        if plan.echo {
            self.echoes += 1;
            self.echo_match += usize::from(key == Some(plan.body[0] & 0x7f));
        }
        let rows: Vec<_> = grid.rows.iter().map(|row| row.1).collect();
        if comparable {
            for (i, hash) in rows.iter().enumerate() {
                if new.rows[i].cells != old.rows[i].cells {
                    self.changed_rows += 1;
                    self.returning_rows += usize::from(
                        self.history
                            .iter()
                            .any(|r| r.acked && r.rows.get(i) == Some(hash)),
                    );
                }
            }
        }
        if comparable
            && !plan.echo
            && !plan.repair
            && !plan.snapshot
            && let Some(body) = normalize(&retern::unpack(&plan.body)?)?
        {
            self.template(n, &body, plan.body.len());
            self.history.back_mut().unwrap().rows = rows;
        } else {
            self.history.push_back(Record {
                n,
                rows,
                ..Record::default()
            });
        }
        while self.history.front().is_some_and(|r| n - r.n >= AGE) {
            self.history.pop_front();
        }
        Ok(())
    }
    pub(crate) fn report(&self) {
        println!(
            "audit_frames={} audit_comparable={} audit_cells={} audit_same={} audit_moved={} audit_style_only={} audit_text_only={} audit_both={} audit_cursor_same={} audit_rows_changed={} audit_rows_returned={}",
            self.frames,
            self.comparable,
            self.cells,
            self.same,
            self.moved,
            self.paint,
            self.text,
            self.both,
            self.cursor_same,
            self.changed_rows,
            self.returning_rows
        );
        println!(
            "audit_keys={} audit_key_visible={} audit_echoes={} audit_echo_match={} audit_eligible={} audit_eligible_bytes={} audit_exact={} audit_patches={} audit_saved={}",
            self.keys,
            self.key_visible,
            self.echoes,
            self.echo_match,
            self.eligible,
            self.eligible_bytes,
            self.exact,
            self.patches,
            self.saved
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use retern::{Cell, Row};

    #[test]
    fn strip_only_sequence_numbers() {
        assert_eq!(
            normalize(&[0x30, 128, 1, 127, 9]).unwrap(),
            Some(vec![0x30, 9])
        );
        assert_eq!(
            normalize(&[0x41, 128, 1, 99, 0]).unwrap(),
            Some(vec![0x41, 99, 0])
        );
        assert_eq!(normalize(&[0x30, 9, 7, 1]).unwrap(), None);
        assert_eq!(normalize(&[0x31, 9, 0, 4]).unwrap(), None);
        assert_eq!(normalize(&[0x41; 4097]).unwrap(), None);
        assert!(normalize(&[0x41, 0x80]).is_err());
    }

    #[test]
    fn count_net_savings_only_after_exact_ack() {
        let mut a = Audit::default();
        let body = vec![42; 288];
        a.template(3, &body, 16);
        a.template(4, &body, 16);
        a.ack(4);
        a.repair(4);
        a.template(5, &body, 16);
        assert_eq!(a.saved, 0);
        a.ack(5);
        a.template(6, &body, 16);
        assert_eq!(a.saved, 14);
        assert_eq!(a.exact, 1);
        let mut changed = body.clone();
        changed[21] += 1;
        changed[285] += 1;
        a.template(7, &changed, 16);
        assert_eq!(a.patches, 1);
        assert_eq!(a.saved, 14 + (16 - (2 + 1 + 2 + 3)));
        a.template(8, &changed, 6);
        a.template(14, &body, 16);
        assert_eq!(a.saved, 22);
        assert_eq!(a.exact, 1);
        assert_eq!(a.patches, 1);
    }

    #[test]
    fn categories_partition_the_grid() {
        let mut a = Audit::default();
        let mut old = Screen {
            n: 1,
            ..Screen::default()
        };
        for (id, b) in [(1, b'a'), (2, b'b')] {
            old.rows.push(Row {
                id,
                cells: vec![Cell::from(b); 4].into(),
            });
        }
        let mut new = old.clone();
        new.n = 2;
        new.rows.swap(0, 1);
        let top = std::sync::Arc::make_mut(&mut new.rows[0].cells);
        top[0] = Cell::from(b'a');
        top[1].style = 1;
        top[1].text = "a".into();
        top[2].text = "c".into();
        top[3].style = 1;
        a.compare(&old, &new, Some(b'c'));
        assert_eq!([a.same, a.moved, a.paint, a.text, a.both], [1, 4, 1, 1, 1]);
        assert_eq!(a.key_visible, 1);
        assert_eq!(a.cells, 8);
        assert_eq!(a.cursor_same, 1);
    }

    #[test]
    fn count_only_unambiguous_input_batches() {
        let mut a = Audit::default();
        a.input(b"A");
        a.input(b"Z");
        assert_eq!(a.take_key(), None);
        a.input(b"AB");
        assert_eq!(a.take_key(), None);
        a.input(b"0");
        assert_eq!(a.take_key(), Some(b'0'));
        assert_eq!(a.take_key(), None);
    }
}
