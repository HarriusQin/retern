//! Shortest path over a single row. Only absolute writes; no decoder history.
use super::*;
pub const ASCII: u8 = 1;
pub const FILL: u8 = 2;
pub const RAW: u8 = 3;
pub fn put(out: &mut Vec<u8>, mut v: u64) {
    while v >= 128 {
        out.push((v as u8) | 128);
        v >>= 7;
    }
    out.push(v as u8)
}
fn size(v: u64) -> usize {
    ((64 - v.leading_zeros() as usize).max(1)).div_ceil(7)
}
fn style_size(c: &Cell) -> usize {
    size(c.wire_style()) + if c.line_color.is_some() { 3 } else { 0 }
}
fn emit_style(out: &mut Vec<u8>, c: &Cell) {
    put(out, c.wire_style());
    if let Some(rgb) = c.line_color {
        out.extend(rgb);
    }
}
fn cell_size(c: &Cell) -> usize {
    style_size(c) + 1 + size(c.text.len() as u64) + c.text.len()
}
pub(super) fn emit(out: &mut Vec<u8>, c: &Cell) {
    emit_style(out, c);
    out.push(c.width);
    put(out, c.text.len() as u64);
    out.extend_from_slice(c.text.as_bytes())
}
pub struct Reader<'a>(pub &'a [u8]);
impl Reader<'_> {
    pub fn byte(&mut self) -> Result<u8> {
        let Some((&v, rest)) = self.0.split_first() else {
            bail!("short packet")
        };
        self.0 = rest;
        Ok(v)
    }
    pub fn num(&mut self) -> Result<u64> {
        let mut value = 0;
        for i in 0..10 {
            let b = self.byte()?;
            ensure!(i < 9 || b <= 1, "varint overflow");
            value |= ((b & 127) as u64) << (7 * i);
            if b < 128 {
                ensure!(i == 0 || b > 0, "noncanonical varint");
                return Ok(value);
            }
        }
        bail!("varint")
    }
    pub fn bounded(&mut self, max: usize) -> Result<usize> {
        let n = self.num()?;
        ensure!(n <= max as u64, "bound");
        Ok(n as usize)
    }
    pub fn style(&mut self) -> Result<(u64, Option<[u8; 3]>)> {
        let v = self.num()?;
        let rgb = if v >> 63 != 0 {
            Some([self.byte()?, self.byte()?, self.byte()?])
        } else {
            None
        };
        Ok((v & !(1 << 63), rgb))
    }
    pub fn cell(&mut self) -> Result<Cell> {
        let (style, line_color) = self.style()?;
        let width = self.byte()?;
        let len = self.bounded(128)?;
        ensure!(len <= self.0.len(), "text length");
        let (bytes, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(Cell {
            style,
            line_color,
            width,
            text: std::str::from_utf8(bytes)?.into(),
        })
    }
}
type Step = (usize, u8, usize);
type End = (usize, usize);

/// Candidate (cost independent of start, exclusive end). Ends arrive in
/// descending order. The only length-varint boundary in a 512-column row
/// is 128. An earlier, cheaper end dominates a later end forever, since
/// it can never pay a larger length varint. Each end enters/leaves once.
#[derive(Default)]
struct Ends {
    short: std::collections::VecDeque<End>,
    best: Option<End>,
}
impl Ends {
    fn reset(&mut self) {
        self.best = None;
        self.short.clear();
    }
    fn offer<const WIDE: bool>(&mut self, i: usize, key: usize) -> End {
        let new = (key + 1, i + 1); // includes the one-byte length
        if !WIDE {
            return *self.best.insert(self.best.map_or(new, |old| old.min(new)));
        }
        while self.short.back().is_some_and(|&e| e >= new) {
            self.short.pop_back();
        }
        self.short.push_back(new);
        while self.short[0].1 - i >= 128 {
            let (cost, j) = self.short.pop_front().unwrap();
            let long = (cost + 1, j);
            self.best = Some(self.best.map_or(long, |old| old.min(long)));
        }
        let first = self.short[0];
        self.best.map_or(first, |long| first.min(long))
    }
}

fn ascii(c: &Cell) -> bool {
    c.width == 1 && matches!(c.text.as_bytes(), [32..=126])
}

fn single(out: &mut Vec<u8>, at: usize, c: &Cell, literal: bool) {
    if literal && ascii(c) && c.wire_style() == 0 {
        out.push(c.text.as_bytes()[0]);
    } else {
        write_span(
            out,
            at,
            std::slice::from_ref(c),
            if ascii(c) { ASCII } else { FILL },
        );
    }
}

/// A span ending at j can be split just before the last dirty cell.
/// Splitting saves at least one byte per bridged column in ASCII or RAW.
/// The new singleton header costs opcode + position + length + style at
/// most. Require a strict win and rule out a FILL across each gap.
fn isolated(offset: usize, cells: &[Cell], dirty: &[bool]) -> bool {
    let mut prev = 0;
    for j in 1..dirty.len() {
        if !dirty[j] {
            continue;
        }
        let header = 2 + size((offset + j) as u64) + style_size(&cells[j]);
        if j - prev - 1 <= header
            || (cells[prev] == cells[j] && cells[prev + 1..j].iter().all(|c| c == &cells[j]))
        {
            return false;
        }
        prev = j;
    }
    true
}

pub fn spans(
    out: &mut Vec<u8>,
    offset: usize,
    cells: &[Cell],
    dirty: &[bool],
    before_cursor: Option<usize>,
) {
    let Some(start) = dirty.iter().position(|&x| x) else {
        return;
    };
    let stop = dirty.iter().rposition(|&x| x).unwrap() + 1;
    let cells = &cells[start..stop];
    let dirty = &dirty[start..stop];
    let cursor = before_cursor.and_then(|x| x.checked_sub(start));
    let offset = offset + start;
    let n = cells.len();
    if n == 1 {
        single(out, offset, &cells[0], cursor == Some(0));
        return;
    }
    // Max singleton header is 18 bytes (1+3+1+10+3). A pair can
    // bypass both sparse scans with one vectorizable interior test.
    if n > 20 && cells[0] != cells[n - 1] && !dirty[1..n - 1].contains(&true) {
        single(out, offset, &cells[0], cursor == Some(0));
        single(out, offset + n - 1, &cells[n - 1], cursor == Some(n - 1));
        return;
    }
    if n > 6 && !dirty[1] && isolated(offset, cells, dirty) {
        for (i, &changed) in dirty.iter().enumerate() {
            if changed {
                single(out, offset + i, &cells[i], cursor == Some(i));
            }
        }
        return;
    }
    // Dense uniform runs favor FILL. At length 128, splitting off a
    // cursor literal can tie, so keep the canonical planner for that edge.
    if n >= 5
        && n != 128
        && cells[0] == cells[n - 1]
        && !dirty.contains(&false)
        && cells.iter().all(|c| c == &cells[0])
    {
        write_span(out, offset, cells, FILL);
        return;
    }
    let mut dp = vec![(0, 0, 0); cells.len() + 1];
    if cells.len() < 128 {
        plan::<false>(&mut dp, offset, cells, dirty, cursor);
    } else {
        plan::<true>(&mut dp, offset, cells, dirty, cursor);
    }
    write_path(out, offset, cells, &dp, 0, cells.len());
}

/// For a span i..j only the following terms depend on its end j:
/// RAW = wire_prefix[j]+dp[j], ASCII = j+dp[j], FILL = dp[j].
/// Reset a run even on a clean cell if it cannot be bridged. Ties use
/// exactly the original (bytes, opcode, end) order.
fn plan<const WIDE: bool>(
    dp: &mut [Step],
    offset: usize,
    cells: &[Cell],
    dirty: &[bool],
    cursor: Option<usize>,
) {
    let (mut raw, mut text, mut fill) = (Ends::default(), Ends::default(), Ends::default());
    let mut prefix: usize = cells.iter().map(cell_size).sum();
    for i in (0..cells.len()).rev() {
        let c = &cells[i];
        let len = cell_size(c);
        let next = dp[i + 1].0;
        let printable = ascii(c);
        if let Some(right) = cells.get(i + 1) {
            if c != right {
                fill.reset();
            }
            if !printable
                || !ascii(right)
                || c.style != right.style
                || c.line_color != right.line_color
            {
                text.reset();
            }
        }
        let end_prefix = prefix;
        prefix -= len;
        if !dirty[i] {
            dp[i] = (next, 0, i + 1);
            continue;
        }
        let head = 1 + size((offset + i) as u64);
        let (n, j) = raw.offer::<WIDE>(i, end_prefix + next);
        let mut best = (head + n - prefix, RAW, j);
        let (n, j) = fill.offer::<WIDE>(i, next);
        best = best.min((head + n + len, FILL, j));
        if printable {
            let (n, j) = text.offer::<WIDE>(i, i + 1 + next);
            best = best.min((head + n - i + style_size(c), ASCII, j));
            if Some(i) == cursor && c.wire_style() == 0 {
                best = best.min((1 + next, c.text.as_bytes()[0], i + 1));
            }
        }
        dp[i] = best;
    }
}
fn write_path(
    out: &mut Vec<u8>,
    offset: usize,
    cells: &[Cell],
    dp: &[Step],
    mut start: usize,
    stop: usize,
) {
    while start < stop {
        let (_, op, end) = dp[start];
        if op >= 32 {
            out.push(op);
        } else if op != 0 {
            write_span(out, offset + start, &cells[start..end], op);
        }
        start = end;
    }
}
fn write_span(out: &mut Vec<u8>, at: usize, slice: &[Cell], op: u8) {
    out.push(op);
    put(out, at as u64);
    put(out, slice.len() as u64);
    match op {
        ASCII => {
            emit_style(out, &slice[0]);
            out.extend(slice.iter().map(|c| c.text.as_bytes()[0]));
        }
        FILL => emit(out, &slice[0]),
        RAW => {
            for c in slice {
                emit(out, c)
            }
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests;
