use super::*;
use ghostty_vt::{
    RenderState, Terminal, TerminalOptions,
    render::{CellIterator, RowId, RowIterator},
    screen::{CellWide, Screen as Active},
    style::RgbColor,
};

/// Translate Ghostty's opaque row identities into monotonically allocated wire IDs.
/// Only continuously visible IDs survive. A reappearing row is defined from scratch.
pub struct Vt {
    term: Terminal,
    render: RenderState,
    ids: HashMap<RowId, Row>,
    spare: HashMap<RowId, Row>,
    row_iter: RowIterator,
    cell_iter: CellIterator,
    next: u64,
}
fn rgb(v: Option<RgbColor>) -> u64 {
    v.map_or(0, |c| {
        1 << 24 | (c.r as u64) << 16 | (c.g as u64) << 8 | c.b as u64
    })
}
impl Vt {
    pub fn new(cols: u16, rows: u16) -> Result<Self> {
        dims(cols.into(), rows.into())?;
        Ok(Self {
            term: Terminal::new(TerminalOptions {
                cols,
                rows,
                max_scrollback: 1024 * 1024,
            })?,
            render: RenderState::new()?,
            ids: HashMap::new(),
            spare: HashMap::new(),
            row_iter: RowIterator::new()?,
            cell_iter: CellIterator::new()?,
            next: 0,
        })
    }
    pub fn resize(&mut self, w: u16, h: u16) -> Result<()> {
        dims(w.into(), h.into())?;
        self.term.resize(w, h, 8, 16)?;
        self.ids.clear();
        Ok(())
    }
    pub fn write(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.term.vt_write(bytes);
        self.term
            .events()
            .filter_map(|e| {
                if let ghostty_vt::Event::PtyWrite(data) = e {
                    Some(data)
                } else {
                    None
                }
            })
            .flatten()
            .collect()
    }
    pub fn feed(&mut self, n: u64, bytes: &[u8]) -> Result<Screen> {
        if !bytes.is_empty() {
            self.write(bytes);
        }
        let snapshot = self.render.update(&self.term)?;
        let mut rows = Vec::with_capacity(snapshot.rows()? as usize);
        let mut ids = std::mem::take(&mut self.spare);
        ids.reserve(snapshot.rows()? as usize);
        let cols = snapshot.cols()? as usize;
        let palette = snapshot.colors()?.palette;
        let full = snapshot.dirty()? == ghostty_vt::render::Dirty::Full;
        let mut iter = self.row_iter.update(&snapshot)?;
        while let Some(row) = iter.next() {
            let key = row.id()?;
            let prev = self.ids.remove(&key);
            if !full
                && !row.dirty()?
                && let Some(ref clean) = prev
            {
                ids.insert(key, clean.clone());
                rows.push(clean.clone());
                continue;
            }
            let id = prev.as_ref().map(|r| r.id).unwrap_or_else(|| {
                self.next += 1;
                self.next
            });
            let mut cells = Vec::with_capacity(cols);
            let mut it = self.cell_iter.update(row)?;
            while let Some(c) = it.next() {
                let width = match c.raw_cell()?.wide()? {
                    CellWide::Wide => 2,
                    CellWide::SpacerTail => 0,
                    _ => 1,
                };
                let mut text = String::new();
                if width != 0 {
                    c.graphemes_utf8(&mut text)?;
                    if text.is_empty() {
                        text.push(' ')
                    }
                }
                let s = c.style()?;
                let flags = [
                    s.bold,
                    s.faint,
                    s.italic,
                    s.blink,
                    s.inverse,
                    s.invisible,
                    s.strikethrough,
                    s.overline,
                ]
                .into_iter()
                .enumerate()
                .fold(0u64, |a, (i, b)| a | ((b as u64) << i));
                let style = rgb(c.fg_color()?)
                    | rgb(c.bg_color()?) << 25
                    | flags << 50
                    | (s.underline as u64) << 58;
                use ghostty_vt::style::StyleColor;
                let line_color = match s.underline_color {
                    StyleColor::Rgb(rgb) => Some(rgb),
                    StyleColor::Palette(index) => Some(palette[index.0 as usize]),
                    _ => None,
                }
                .map(|c| [c.r, c.g, c.b]);
                cells.push(Cell {
                    text,
                    width,
                    style,
                    line_color,
                });
            }
            let line = match prev {
                Some(r) if *r.cells == cells[..] => r,
                _ => Row {
                    id,
                    cells: cells.into(),
                },
            };
            if !key.is_none() {
                ids.insert(key, line.clone());
            }
            rows.push(line);
        }
        snapshot.clean()?;
        self.ids.clear();
        self.spare = std::mem::replace(&mut self.ids, ids);
        let cursor = (
            self.term.cursor_x()?,
            self.term.cursor_y()?,
            self.term.is_cursor_visible()?,
        );
        Ok(Screen {
            n,
            cursor,
            alt: self.term.active_screen()? == Active::Alternate,
            rows,
        })
    }
}

impl Vt {
    pub fn held(&self) -> Result<bool> {
        Ok(self.term.mode(ghostty_vt::terminal::Mode::SYNC_OUTPUT)?)
    }
    pub fn release(&mut self) -> Result<()> {
        self.term
            .set_mode(ghostty_vt::terminal::Mode::SYNC_OUTPUT, false)?;
        Ok(())
    }
}

impl Vt {
    /// Detect rows shifted by absolute repaint, not by a terminal scroll command.
    /// Ghostty already preserves identity for actual scrolls. Never reuse across
    /// a layout barrier, or based solely on a hash or partial text match.
    pub fn motion(&mut self, s: &mut Screen, old: &Screen) -> usize {
        let h = s.rows.len();
        if h < 4
            || h != old.rows.len()
            || s.alt != old.alt
            || s.rows.iter().zip(&old.rows).any(|(a, b)| a.id != b.id)
        {
            return 0;
        }
        let changed: Vec<_> = s
            .rows
            .iter()
            .zip(&old.rows)
            .enumerate()
            .filter_map(|(i, (a, b))| {
                (!Arc::ptr_eq(&a.cells, &b.cells) && a.cells != b.cells).then_some(i)
            })
            .collect();
        if changed.len() < 4 {
            return 0;
        }
        let mut index: HashMap<&[Cell], Option<usize>> = HashMap::with_capacity(changed.len());
        for &i in &changed {
            index
                .entry(&old.rows[i].cells)
                .and_modify(|p| *p = None)
                .or_insert(Some(i));
        }
        let mut src = vec![None; h];
        for &i in &changed {
            src[i] = index.remove(&*s.rows[i].cells).flatten();
        }
        // Keep runs of at least three, so isolated matches cannot churn row IDs.
        let mut i = 0;
        let mut used = vec![false; h];
        let mut moved = 0;
        while i < h {
            let Some(start) = src[i] else {
                i += 1;
                continue;
            };
            let mut end = i + 1;
            while end < h && src[end] == Some(start + (end - i)) {
                end += 1;
            }
            if end - i < 3 {
                src[i..end].fill(None);
            } else {
                used[start..start + end - i].fill(true);
                moved += end - i;
            }
            i = end;
        }
        if moved == 0 {
            return 0;
        }
        let mut replace = HashMap::new();
        for &i in &changed {
            let row = &mut s.rows[i];
            let physical = row.id;
            if let Some(j) = src[i] {
                *row = old.rows[j].clone();
            } else if used[i] {
                self.next += 1;
                row.id = self.next;
            } else {
                continue;
            }
            replace.insert(physical, row.clone());
        }
        // Subsequent clean samples must see the reassigned identities as well.
        for row in self.ids.values_mut() {
            if let Some(new) = replace.get(&row.id) {
                *row = new.clone();
            }
        }
        moved
    }
}
