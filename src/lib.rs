//! Experimental lossless visible-grid codec. See PROTOCOL.md §6.8–6.9.
use anyhow::{Result, bail, ensure};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
mod residual;
pub mod template;
mod vt;
pub use vt::Vt;
mod wire;
use wire::*;

// Local raw snapshots: at most 144 bytes per cell, plus row maps and headers.
pub const LOCAL_LIMIT: usize = 20 * 1024 * 1024;
pub const LIMIT: usize = 4 * 1024 * 1024;
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    pub text: String,
    pub width: u8,
    pub style: u64,
    pub line_color: Option<[u8; 3]>,
}
impl Cell {
    pub fn is_default_blank(&self) -> bool {
        self.width == 1 && self.wire_style() == 0 && self.text == " "
    }
    pub fn wire_style(&self) -> u64 {
        self.style | (u64::from(self.line_color.is_some()) << 63)
    }
}
impl From<u8> for Cell {
    fn from(b: u8) -> Self {
        Self {
            text: char::from(b).to_string(),
            width: 1,
            style: 0,
            line_color: None,
        }
    }
}
impl Default for Cell {
    fn default() -> Self {
        Self::from(b' ')
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: u64,
    pub cells: Arc<[Cell]>,
}
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Screen {
    pub n: u64,
    pub cursor: (u16, u16, bool),
    pub alt: bool,
    pub rows: Vec<Row>,
}
fn dims(w: usize, h: usize) -> Result<()> {
    ensure!(
        (1..=512).contains(&w) && (1..=256).contains(&h),
        "unsupported grid {w}x{h}"
    );
    Ok(())
}
impl Screen {
    fn validate(&self) -> Result<()> {
        self.validate_with(None)
    }
    // Only Encoder owns a previously validated, immutable set of rows.
    // Untrusted decodes and public snapshots always use full validation.
    fn validate_with(&self, known: Option<&HashMap<u64, &Row>>) -> Result<()> {
        let w = self.rows.first().map_or(0, |r| r.cells.len());
        dims(w, self.rows.len())?;
        ensure!(
            (self.cursor.0 as usize) < w && (self.cursor.1 as usize) < self.rows.len(),
            "cursor"
        );
        let mut ids = HashSet::new();
        for row in &self.rows {
            ensure!(
                row.id > 0 && ids.insert(row.id) && row.cells.len() == w,
                "row"
            );
            if known
                .and_then(|rows| rows.get(&row.id))
                .is_some_and(|old| Arc::ptr_eq(&old.cells, &row.cells))
            {
                continue;
            }
            Self::validate_row(row)?;
        }
        Ok(())
    }
    fn validate_row(row: &Row) -> Result<()> {
        let mut tail = false;
        for c in row.cells.iter() {
            ensure!(
                c.style >> 58 <= 5
                    && c.width <= 2
                    && (c.width == 0) == tail
                    && (c.width == 0) == c.text.is_empty()
                    && c.text.len() <= 128
                    && !c.text.chars().any(char::is_control),
                "invalid cell"
            );
            tail = c.width == 2;
        }
        ensure!(!tail, "truncated wide character");
        Ok(())
    }
    /// Serialize the current visible screen without keeping an encoder history.
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        ensure!(self.n > 0, "empty cache");
        self.validate()?;
        // A local rejoin can skip span planning and use its own larger limit.
        let mut out = vec![0x31];
        put(&mut out, self.n);
        out.extend([0, 1 | (self.alt as u8) << 1 | (self.cursor.2 as u8) << 2]);
        let w = self.rows[0].cells.len();
        for n in [
            self.cursor.0 as u64,
            self.cursor.1 as u64,
            w as u64,
            self.rows.len() as u64,
        ] {
            put(&mut out, n);
        }
        for r in &self.rows {
            put(&mut out, r.id);
            out.push(3);
        }
        let blank = Cell::default();
        for (i, r) in self.rows.iter().enumerate() {
            if let Some(last) = r.cells.iter().rposition(|c| c != &blank) {
                out.push(RAW);
                put(&mut out, (i * w) as u64);
                put(&mut out, (last + 1) as u64);
                for cell in &r.cells[..=last] {
                    emit(&mut out, cell);
                }
            }
        }
        out.push(0);
        ensure!(out.len() <= LOCAL_LIMIT, "local snapshot too large");
        Ok(out)
    }
    pub fn apply_local(&mut self, bytes: &[u8]) -> Result<bool> {
        if bytes.first() == Some(&0x31) {
            ensure!(bytes.len() <= LOCAL_LIMIT, "local snapshot too large");
            self.apply_raw(bytes)
        } else {
            self.apply(bytes)
        }
    }
    /// Old targets are harmless. Never expose a partially decoded grid.
    pub fn apply(&mut self, bytes: &[u8]) -> Result<bool> {
        self.apply_raw(&unpack(bytes)?)
    }
    fn apply_raw(&mut self, bytes: &[u8]) -> Result<bool> {
        if matches!(bytes[0], 0x40..=0x4f) {
            return self.apply_residual(bytes);
        }
        if matches!(bytes[0], 0xa0..=0xfe) {
            let (target, base) = header(bytes)?;
            if target <= self.n {
                return Ok(false);
            }
            ensure!(self.n == base, "missing echo baseline");
            let (x, y, _) = self.cursor;
            let row = self
                .rows
                .get_mut(y as usize)
                .ok_or_else(|| anyhow::anyhow!("echo row"))?;
            let i = x as usize;
            ensure!(
                i + 1 < row.cells.len() && row.cells[i].width == 1,
                "echo bounds"
            );
            Arc::make_mut(&mut row.cells)[i] = Cell::from(bytes[0] & 0x7f);
            self.cursor.0 += 1;
            self.n = target;
            return Ok(true);
        }
        let mut r = Reader(bytes);
        let kind = r.byte()?;
        let n = r.num()?;
        let base = r.num()?;
        ensure!(
            base < n && matches!((kind, base), (0x31, 0) | (0x30, 1..)),
            "header"
        );
        if n <= self.n {
            return Ok(false);
        }
        ensure!(base <= self.n, "missing baseline");
        let flags = r.byte()?;
        ensure!(flags < 8 && (base != 0 || flags & 1 != 0), "flags");
        let x = r.bounded(511)? as u16;
        let y = r.bounded(255)? as u16;
        let alt = flags & 2 != 0;
        ensure!(base == 0 || alt == self.alt, "screen switch");
        let mut rows = if flags & 1 != 0 {
            let w = r.bounded(512)?;
            let h = r.bounded(256)?;
            dims(w, h)?;
            ensure!(
                base == 0 || (self.rows.len() == h && self.rows[0].cells.len() == w),
                "resize"
            );
            let old: HashMap<_, _> = self.rows.iter().map(|v| (v.id, v)).collect();
            let mut out = Vec::with_capacity(h);
            let mut seen = HashSet::new();
            while out.len() < h {
                let start = r.num()?;
                let tag = r.bounded(h * 2 + 1)?;
                let len = tag >> 1;
                ensure!(
                    len > 0 && len <= h - out.len() && (base != 0 || tag & 1 == 1),
                    "row range"
                );
                for k in 0..len {
                    let id = start
                        .checked_add(k as u64)
                        .ok_or_else(|| anyhow::anyhow!("row overflow"))?;
                    ensure!(seen.insert(id), "duplicate row");
                    out.push(if tag & 1 == 1 {
                        Row {
                            id,
                            cells: vec![Cell::default(); w].into(),
                        }
                    } else {
                        (*old.get(&id).ok_or_else(|| anyhow::anyhow!("missing row"))?).clone()
                    });
                }
            }
            out
        } else {
            self.rows.clone()
        };
        let w = rows[0].cells.len();
        let mut end = 0;
        loop {
            let op = r.byte()?;
            if op == 0 {
                break;
            }
            if (32..127).contains(&op) {
                ensure!(
                    x > 0 && (x as usize) < w && (y as usize) < rows.len(),
                    "inline cursor"
                );
                let pos = y as usize * w + x as usize - 1;
                ensure!(pos >= end, "inline overlap");
                Arc::make_mut(&mut rows[y as usize].cells)[x as usize - 1] = Cell::from(op);
                end = pos + 1;
                continue;
            }
            let pos = r.bounded(w * rows.len() - 1)?;
            let len = r.bounded(w)?;
            ensure!(pos >= end && len > 0 && pos % w + len <= w, "span");
            end = pos + len;
            let cells = &mut Arc::make_mut(&mut rows[pos / w].cells)[pos % w..pos % w + len];
            match op {
                ASCII => {
                    let (style, line_color) = r.style()?;
                    for c in cells {
                        let b = r.byte()?;
                        ensure!((32..127).contains(&b), "ascii");
                        *c = Cell::from(b);
                        c.style = style;
                        c.line_color = line_color;
                    }
                }
                FILL => cells.fill(r.cell()?),
                RAW => {
                    for c in cells {
                        *c = r.cell()?;
                    }
                }
                _ => bail!("opcode"),
            }
        }
        ensure!(r.0.is_empty(), "trailing data");
        let candidate = Self {
            n,
            cursor: (x, y, flags & 4 != 0),
            alt,
            rows,
        };
        candidate.validate()?;
        *self = candidate;
        Ok(true)
    }
}
struct Versions {
    last: u64,
    born: u64,
    changed: Vec<u64>,
}
impl Versions {
    fn revise(&mut self, old: &Row, row: &Row, n: u64) {
        if !Arc::ptr_eq(&old.cells, &row.cells) {
            for ((a, b), stamp) in old
                .cells
                .iter()
                .zip(row.cells.iter())
                .zip(&mut self.changed)
            {
                if a != b {
                    *stamp = n;
                    self.last = n;
                }
            }
        }
    }
}
#[derive(Default)]
pub struct Encoder {
    screen: Screen,
    versions: HashMap<u64, Versions>,
    layout: u64,
    barrier: u64,
    max_id: u64,
    echo_cursor: bool,
}
impl Encoder {
    pub fn screen(&self) -> &Screen {
        &self.screen
    }
    pub fn commit(&mut self, s: Screen) -> Result<()> {
        self.replace(s).map(drop)
    }
    pub fn replace(&mut self, s: Screen) -> Result<Screen> {
        // A stable layout already has unique, live row IDs and a validated
        // shape. Validate every replacement before updating any cell stamp.
        ensure!(
            s.n == self
                .screen
                .n
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("state overflow"))?,
            "nonconsecutive state"
        );
        if !self.screen.rows.is_empty()
            && s.alt == self.screen.alt
            && s.rows.len() == self.screen.rows.len()
            && s.rows
                .iter()
                .zip(&self.screen.rows)
                .all(|(r, o)| r.id == o.id && r.cells.len() == o.cells.len())
        {
            ensure!(
                (s.cursor.0 as usize) < s.rows[0].cells.len()
                    && (s.cursor.1 as usize) < s.rows.len(),
                "cursor"
            );
            for (row, old) in s.rows.iter().zip(&self.screen.rows) {
                if !Arc::ptr_eq(&old.cells, &row.cells) {
                    Screen::validate_row(row)?;
                }
            }
            for (row, old) in s.rows.iter().zip(&self.screen.rows) {
                if !Arc::ptr_eq(&old.cells, &row.cells) {
                    self.versions
                        .get_mut(&row.id)
                        .expect("live row")
                        .revise(old, row, s.n);
                }
            }
            let (x, y, visible) = self.screen.cursor;
            self.echo_cursor = s.cursor == (x + 1, y, visible);
            return Ok(std::mem::replace(&mut self.screen, s));
        }
        let old: HashMap<_, _> = self.screen.rows.iter().map(|r| (r.id, r)).collect();
        s.validate_with(Some(&old))?;
        let reset = self.screen.alt != s.alt
            || self.screen.rows.len() != s.rows.len()
            || self.screen.rows[0].cells.len() != s.rows[0].cells.len();
        for row in &s.rows {
            ensure!(
                row.id > self.max_id || old.contains_key(&row.id),
                "retired row id"
            );
        }
        if reset {
            self.barrier = s.n;
        }
        if reset
            || s.rows
                .iter()
                .map(|r| r.id)
                .ne(self.screen.rows.iter().map(|r| r.id))
        {
            self.layout = s.n;
        }
        let mut versions = HashMap::new();
        for row in &s.rows {
            self.max_id = self.max_id.max(row.id);
            let v = if !reset && let Some(mut v) = self.versions.remove(&row.id) {
                v.revise(old[&row.id], row, s.n);
                v
            } else {
                Versions {
                    born: s.n,
                    last: s.n,
                    changed: vec![s.n; row.cells.len()],
                }
            };
            versions.insert(row.id, v);
        }
        self.versions = versions;
        let (x, y, visible) = self.screen.cursor;
        self.echo_cursor = !reset && s.cursor == (x + 1, y, visible);
        Ok(std::mem::replace(&mut self.screen, s))
    }
    /// V3 can infer position, flags and base from exactly the preceding state.
    pub fn compact(&self, base: u64) -> Vec<u8> {
        let s = &self.screen;
        assert!(base < s.n);
        let b = if base < self.barrier { 0 } else { base };
        Self::encode_frame(
            s,
            b,
            b < self.layout,
            &self.versions,
            self.echo_cursor && b + 1 == s.n && self.layout <= b,
            &[],
        )
    }
    /// Generate an absolute patch from any committed base, including a snapshot for zero.
    pub fn encode(&self, base: u64) -> Vec<u8> {
        let s = &self.screen;
        assert!(base < s.n);
        let b = if base < self.barrier { 0 } else { base };
        Self::encode_frame(s, b, b < self.layout, &self.versions, false, &[])
    }
    /// An alternative interval patch. Explicitly reset changed rows whose
    /// *target* is blank. This is valid from every intermediate state, even
    /// if the row was nonblank only in the middle of the interval.
    pub fn blank_map(&self, base: u64) -> Option<Vec<u8>> {
        if base == 0 || base < self.barrier || base >= self.screen.n {
            return None;
        }
        let mut reset = [false; 256];
        let mut any = false;
        for (i, row) in self.screen.rows.iter().enumerate() {
            let v = &self.versions[&row.id];
            if v.born <= base && v.last > base && row.cells.iter().all(Cell::is_default_blank) {
                reset[i] = true;
                any = true;
            }
        }
        any.then(|| Self::encode_frame(&self.screen, base, true, &self.versions, false, &reset))
    }
    fn encode_frame(
        s: &Screen,
        b: u64,
        map: bool,
        versions: &HashMap<u64, Versions>,
        echo: bool,
        reset: &[bool],
    ) -> Vec<u8> {
        let mut out = vec![if b == 0 { 0x31 } else { 0x30 }];
        put(&mut out, s.n);
        put(&mut out, b);
        out.push(map as u8 | (s.alt as u8) << 1 | (s.cursor.2 as u8) << 2);
        put(&mut out, s.cursor.0.into());
        put(&mut out, s.cursor.1.into());
        let w = s.rows[0].cells.len();
        if map {
            put(&mut out, w as u64);
            put(&mut out, s.rows.len() as u64);
            let clears = |i: usize| {
                b == 0 || reset.get(i) == Some(&true) || versions[&s.rows[i].id].born > b
            };
            let mut i = 0;
            while i < s.rows.len() {
                let id = s.rows[i].id;
                let clear = clears(i);
                let mut j = i + 1;
                while j < s.rows.len()
                    && s.rows[j - 1].id.checked_add(1) == Some(s.rows[j].id)
                    && clears(j) == clear
                {
                    j += 1;
                }
                put(&mut out, id);
                put(&mut out, ((j - i) as u64) * 2 + clear as u64);
                i = j;
            }
        }
        let start = out.len();
        let mut dirty = [false; 512];
        for (i, row) in s.rows.iter().enumerate() {
            let v = (b != 0).then(|| &versions[&row.id]);
            if reset.get(i) == Some(&true) || v.is_some_and(|v| v.last <= b) {
                continue;
            }
            for (j, c) in row.cells.iter().enumerate() {
                dirty[j] = match v {
                    Some(v) if v.born <= b => v.changed[j] > b,
                    _ => !c.is_default_blank(),
                };
            }
            let before_cursor = if i == s.cursor.1 as usize {
                (s.cursor.0 as usize).checked_sub(1)
            } else {
                None
            };
            spans(&mut out, i * w, &row.cells, &dirty[..w], before_cursor);
        }
        if echo && let [ch @ 32..=126] = out[start..] {
            out.clear();
            out.push(0x80 | ch);
            put(&mut out, s.n);
        } else {
            out.push(0);
        }
        out
    }
}

/// Compress exactly one state, without using history or other connections.
pub fn pack(raw: &[u8]) -> Result<Vec<u8>> {
    ensure!(!raw.is_empty() && raw.len() <= LIMIT, "packet length");
    if raw.len() >= 96 {
        let z = zstd::bulk::compress(raw, 1)?;
        if z.len() + 1 < raw.len() {
            let mut wire = vec![0x32];
            wire.extend(z);
            return Ok(wire);
        }
    }
    Ok(raw.to_vec())
}
pub fn unpack(data: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>> {
    ensure!(!data.is_empty() && data.len() <= LIMIT, "packet length");
    if data[0] != 0x32 {
        return Ok(data.into());
    }
    let decoded = zstd::bulk::decompress(&data[1..], LIMIT)?;
    ensure!(
        matches!(decoded.first(), Some(0x30 | 0x31)),
        "compressed header"
    );
    Ok(decoded.into())
}
pub fn header(data: &[u8]) -> Result<(u64, u64)> {
    let mut r = Reader(data);
    let kind = r.byte()?;
    if matches!(kind, 0x40..=0x4f) {
        let n = r.num()?;
        ensure!(n > 1 && kind & 3 != 3, "predictive header");
        return Ok((n, n - 1));
    }
    if matches!(kind, 0xa0..=0xfe) {
        let n = r.num()?;
        ensure!(r.0.is_empty() && n > 1, "echo frame");
        return Ok((n, n - 1));
    }
    ensure!(matches!(kind, 0x30 | 0x31), "frame kind");
    Ok((r.num()?, r.num()?))
}

/// Expand one v4 stream symbol before mixing reliable frames with datagrams.
pub fn expand_echo(anchor: u64, ch: u8) -> Result<Vec<u8>> {
    ensure!(
        anchor > 0 && (32..=126).contains(&ch),
        "invalid implicit echo"
    );
    let n = anchor
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("echo overflow"))?;
    let mut packet = vec![0x80 | ch];
    put(&mut packet, n);
    Ok(packet)
}

#[cfg(test)]
mod stable_layout {
    use super::*;
    #[test]
    fn reuse_validated_layout_but_never_a_changed_invalid_row() {
        let mut e = Encoder::default();
        let mut vt = Vt::new(96, 24).unwrap();
        let mut view = vt.feed(1, b"hello").unwrap();
        e.commit(view.clone()).unwrap();
        let first = std::ptr::from_ref(&e.versions[&view.rows[0].id]);
        for i in 2..30 {
            let s = vt.feed(i, b"a").unwrap();
            let mut invalid = s.clone();
            Arc::make_mut(&mut invalid.rows[10].cells)[0].width = 0;
            assert!(e.replace(invalid).is_err());
            assert_eq!(&view, e.screen());
            e.commit(s).unwrap();
            view.apply(&e.compact(i - 1)).unwrap();
            assert_eq!(&view, e.screen());
            assert_eq!(first, std::ptr::from_ref(&e.versions[&view.rows[0].id]));
        }
    }

    #[test]
    fn identical_repaint_keeps_the_immutable_cells() {
        let mut vt = Vt::new(80, 24).unwrap();
        let a = vt.feed(1, b"hello").unwrap();
        let b = vt.feed(2, b"\rworld\rhello").unwrap();
        assert_eq!(a.rows[0], b.rows[0]);
        assert!(Arc::ptr_eq(&a.rows[0].cells, &b.rows[0].cells));
        let c = vt.feed(3, b"\rhello!").unwrap();
        assert!(!Arc::ptr_eq(&b.rows[0].cells, &c.rows[0].cells));
    }
}
