//! Sparse edits whose decoder side information is exactly frame n-1.
//! Every prediction refers to the immutable old screen, never to a partial update.
use super::*;

const RAW_CELL: u8 = 0x7f;
const LEFT: u8 = 0x80;
const RIGHT: u8 = 0x81;
const TEXT: u8 = 0x82;
const MAX_EDITS: usize = 256;

fn same_paint(a: &Cell, b: &Cell) -> bool {
    (a.style, a.line_color) == (b.style, b.line_color)
}
fn symbol(out: &mut Vec<u8>, old: &[Cell], col: usize, new: &Cell) {
    let prev = &old[col];
    if new.width == 1
        && let [ch @ 32..=126] = new.text.as_bytes()
    {
        if same_paint(new, prev) {
            out.push(*ch);
            return;
        }
        if new.wire_style() == 0 {
            out.push(0x80 | ch);
            return;
        }
        for (tag, other) in [(LEFT, col.wrapping_sub(1)), (RIGHT, col + 1)] {
            if old.get(other).is_some_and(|c| same_paint(c, new)) {
                out.extend([tag, *ch]);
                return;
            }
        }
    }
    if same_paint(new, prev) && new.width == prev.width && !new.text.is_empty() {
        out.push(TEXT);
        out.push(new.text.len() as u8);
        out.extend(new.text.as_bytes());
    } else {
        out.push(RAW_CELL);
        emit(out, new);
    }
}
impl Screen {
    /// Both screens are validated before commit. Stop as soon as the existing
    /// packed candidate cannot be beaten. Work is bounded even on dense updates.
    pub fn residual(&self, old: &Screen, budget: usize) -> Option<Vec<u8>> {
        if budget <= 3
            || old.n == 0
            || old.n.checked_add(1) != Some(self.n)
            || old.alt != self.alt
            || old.rows.len() != self.rows.len()
        {
            return None;
        }
        let w = old.rows.first()?.cells.len();
        let (x, y, visible) = old.cursor;
        let mut mode = if self.cursor.1 == y && self.cursor.0 == x {
            0
        } else if self.cursor.1 == y && x.checked_add(1) == Some(self.cursor.0) {
            1
        } else {
            2
        };
        if visible != self.cursor.2 {
            mode |= 4;
        }
        let mut out = vec![0x40 | mode];
        put(&mut out, self.n);
        if mode & 3 == 2 {
            put(&mut out, self.cursor.0.into());
            put(&mut out, self.cursor.1.into());
        }
        let cursor = y as usize * w + x as usize;
        let mut pos = 0;
        let mut edits = 0;
        for (i, (a, b)) in old.rows.iter().zip(&self.rows).enumerate() {
            if a.id != b.id || a.cells.len() != w || b.cells.len() != w {
                return None;
            }
            if Arc::ptr_eq(&a.cells, &b.cells) {
                continue;
            }
            for (j, (prev, new)) in a.cells.iter().zip(b.cells.iter()).enumerate() {
                if prev == new {
                    continue;
                }
                let index = i * w + j;
                if edits == 0 && index == cursor && cursor != 0 {
                    out[0] |= 8;
                    pos = cursor;
                }
                let gap = index - pos;
                match gap {
                    0 => {}
                    1..=30 => out.push(gap as u8),
                    _ => {
                        out.push(31);
                        put(&mut out, gap as u64);
                    }
                }
                symbol(&mut out, &a.cells, j, new);
                edits += 1;
                if edits > MAX_EDITS || out.len() + 1 >= budget {
                    return None;
                }
                pos = index + 1;
            }
        }
        out.push(0);
        (out.len() < budget).then_some(out)
    }
    pub(super) fn apply_residual(&mut self, bytes: &[u8]) -> Result<bool> {
        let mut r = Reader(bytes);
        let flags = r.byte()? & 15;
        let n = r.num()?;
        ensure!(n > 1 && flags & 3 != 3, "invalid predictive header");
        if n <= self.n {
            return Ok(false);
        }
        ensure!(
            self.n == n - 1 && !self.rows.is_empty(),
            "missing predictive baseline"
        );
        let mut next = self.clone();
        next.n = n;
        match flags & 3 {
            0 => {}
            1 => {
                next.cursor.0 = next
                    .cursor
                    .0
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("cursor overflow"))?
            }
            2 => {
                next.cursor.0 = r.bounded(511)? as u16;
                next.cursor.1 = r.bounded(255)? as u16;
            }
            _ => unreachable!(),
        }
        next.cursor.2 ^= flags & 4 != 0;
        let w = self.rows[0].cells.len();
        dims(w, self.rows.len())?;
        let limit = w * self.rows.len();
        let mut pos = if flags & 8 != 0 {
            self.cursor.1 as usize * w + self.cursor.0 as usize
        } else {
            0
        };
        let mut edits = 0;
        loop {
            let mut tag = r.byte()?;
            if tag == 0 {
                break;
            }
            if tag <= 31 {
                let gap = if tag == 31 {
                    r.bounded(limit)?
                } else {
                    tag as usize
                };
                pos += gap;
                tag = r.byte()?;
            }
            edits += 1;
            ensure!(pos < limit && edits <= MAX_EDITS, "predictive edit bounds");
            let old = &self.rows[pos / w].cells;
            let j = pos % w;
            ensure!(old.len() == w, "invalid baseline");
            let cell = match tag {
                32..=126 | LEFT | RIGHT => {
                    let (from, ch) = match tag {
                        LEFT => (j.wrapping_sub(1), r.byte()?),
                        RIGHT => (j + 1, r.byte()?),
                        _ => (j, tag),
                    };
                    ensure!(
                        (32..=126).contains(&ch) && from < w,
                        "invalid paint reference"
                    );
                    Cell {
                        style: old[from].style,
                        line_color: old[from].line_color,
                        ..Cell::from(ch)
                    }
                }
                0xa0..=0xfe => Cell::from(tag & 0x7f),
                RAW_CELL => r.cell()?,
                TEXT => {
                    let len = r.byte()? as usize;
                    ensure!(
                        (1..=128).contains(&len) && r.0.len() >= len,
                        "predictive text length"
                    );
                    let (text, rest) = r.0.split_at(len);
                    r.0 = rest;
                    Cell {
                        text: std::str::from_utf8(text)?.to_owned(),
                        ..old[j].clone()
                    }
                }
                _ => bail!("predictive opcode"),
            };
            Arc::make_mut(&mut next.rows[pos / w].cells)[j] = cell;
            pos += 1;
        }
        ensure!(r.0.is_empty(), "trailing predictive data");
        next.validate()?;
        *self = next;
        Ok(true)
    }
}
