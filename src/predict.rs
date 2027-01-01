//! Ephemeral local ANSI only. No guessed cell is ever inserted into a Screen.
//! Only predict over a known, restorable run of blanks. Restore that
//! invariant before applying a normal diff, then re-append any unconfirmed tail.
use retern::{Cell, Screen};
use std::{io::Write, time::Duration};
use tokio::time::Instant;
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Standard,
    Fast,
}
impl Mode {
    pub fn parse(flag: Option<&String>) -> anyhow::Result<Option<Self>> {
        Ok(match flag.map(String::as_str) {
            None => None,
            Some("--predict") => Some(Self::Standard),
            Some("--predict-fast") => Some(Self::Fast),
            _ => anyhow::bail!("expected --predict or --predict-fast"),
        })
    }
}

const FAST_WINDOW: Duration = Duration::from_millis(250);
const MAX: usize = 8;
const TTL: Duration = Duration::from_millis(150);
const IDLE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Stats {
    pub predicted: u64,
    pub confirmed: u64,
    pub corrected: u64,
    pub expired: u64,
    pub cancelled: u64,
}

#[derive(Default)]
pub struct Predictor {
    fast: bool,
    single_match: bool,
    hint: bool,
    multiple: bool,
    pending: Zeroizing<[u8; MAX]>,
    len: usize,
    visible: bool,
    surface: Surface,
    due: [Option<Instant>; MAX],
    matches: u8,
    last_match: Option<Instant>,
    pub stats: Stats,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Surface {
    #[default]
    Plain,
    Background(u32),
    InverseCursor,
}

impl Surface {
    fn at(s: &Screen, len: usize) -> Option<Self> {
        let (x, y, visible) = s.cursor;
        let cells = s.rows.get(y as usize)?.cells.get(x as usize..)?;
        if cells.len() <= len {
            return None;
        }
        let first = &cells[0];
        if !visible {
            // Some TUIs draw a software cursor. Require this exact marker to
            // move with both confirmed echoes. Never infer a cursor from text.
            return (cells.len() > len + 1
                && first.wire_style() == 1 << 54
                && first.width == 1
                && first.text == " "
                && cells[1..].iter().all(Cell::is_default_blank))
            .then_some(Self::InverseCursor);
        }
        if first.is_default_blank() && cells.iter().all(Cell::is_default_blank) {
            return Some(Self::Plain);
        }
        let bg = first.wire_style() >> 25;
        (bg >> 24 == 1
            && first.wire_style() == bg << 25
            && first.width == 1
            && first.text == " "
            && cells.iter().all(|c| c == first))
        .then_some(Self::Background(bg as u32))
    }
    fn background(self, out: &mut Vec<u8>) {
        if let Self::Background(rgb) = self {
            write!(
                out,
                "\x1b[48;2;{};{};{}m",
                rgb >> 16 & 255,
                rgb >> 8 & 255,
                rgb & 255
            )
            .unwrap();
        }
    }
    fn underline(self, out: &mut Vec<u8>, bytes: &[u8]) {
        self.background(out);
        out.extend_from_slice(b"\x1b[4m");
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\x1b[0m");
        if self == Self::InverseCursor {
            out.extend_from_slice(b"\x1b[7m \x1b[0m\x1b[D");
        }
    }
    fn erase(self, out: &mut Vec<u8>, len: usize) {
        write!(out, "\x1b[{len}D").unwrap();
        if self == Self::Plain {
            out.extend_from_slice(b"\x1b[K");
        } else {
            if self == Self::InverseCursor {
                out.extend_from_slice(b"\x1b[7m \x1b[0m");
            }
            self.background(out);
            out.extend_from_slice(&[b' '; MAX][..len]);
            let n = len + usize::from(self == Self::InverseCursor);
            write!(out, "\x1b[0m\x1b[{n}D").unwrap();
        }
    }
}

// Some prompt editors paint a faint hint under the visible cursor. This is
// evidence only after the hint has gone. Never paint over the hint itself.
fn faint_hint(s: &Screen, key: u8) -> bool {
    let (x, y, visible) = s.cursor;
    if !visible {
        return false;
    }
    let Some(cells) = s
        .rows
        .get(y as usize)
        .and_then(|r| r.cells.get(x as usize..))
    else {
        return false;
    };
    cells.len() > 1
        && cells[0].text != " "
        && cells[0].text.as_bytes() != [key]
        && cells
            .iter()
            .all(|c| c.is_default_blank() || (c.wire_style() == 1 << 51 && c.width == 1))
}

impl Predictor {
    pub fn new(mode: Mode) -> Self {
        Self {
            fast: mode == Mode::Fast,
            ..Self::default()
        }
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.due[0]
    }

    fn erase(&self, out: &mut Vec<u8>) {
        if self.visible {
            self.surface.erase(out, self.len);
        }
    }
    pub fn overlay(&self, out: &mut Vec<u8>) {
        if self.visible {
            self.surface.underline(out, &self.pending[..self.len]);
        }
    }
    fn count(&self) -> u64 {
        if self.visible { self.len as u64 } else { 0 }
    }

    fn reset(&mut self) {
        self.pending.zeroize();
        self.len = 0;
        self.due.fill(None);
        self.matches = 0;
        self.single_match = false;
        self.hint = false;
        self.last_match = None;
        self.visible = false;
    }
    pub fn cancel(&mut self, out: &mut Vec<u8>) {
        self.erase(out);
        self.stats.cancelled += self.count();
        self.reset();
    }
    pub fn expire(&mut self, now: Instant, out: &mut Vec<u8>) {
        if self.deadline().is_some_and(|due| now >= due) {
            self.erase(out);
            self.stats.expired += self.count();
            if self.visible {
                self.fast = false;
            }
            self.reset();
        }
    }
    pub fn key(&mut self, s: &Screen, bytes: &[u8], now: Instant, out: &mut Vec<u8>) {
        self.expire(now, out);
        if self.len == 0 && self.last_match.is_some_and(|last| now - last >= IDLE) {
            self.reset();
        }
        let [ch @ 32..=126] = bytes else {
            return self.cancel(out);
        };
        // Cold samples must be literal letters or digits, never password masks.
        if self.len == MAX || (self.matches < 2 && !ch.is_ascii_alphanumeric()) {
            return self.cancel(out);
        }
        // One observation grants at most two outstanding alphanumerics.
        // Check the entire burst, even if its first key was within the window.
        if self.visible
            && self.matches == 1
            && (self.len >= 2 || self.last_match.is_none_or(|at| now - at >= FAST_WINDOW))
        {
            return self.cancel(out);
        }
        let surface = match Surface::at(s, self.len + 1) {
            Some(surface) => surface,
            None if self.fast
                && self.len == 0
                && self.matches == 0
                && ch.is_ascii_alphabetic()
                && faint_hint(s, *ch) =>
            {
                self.hint = true;
                Surface::Plain
            }
            None => return self.cancel(out),
        };
        if self.len == 0 {
            self.surface = surface;
            let quick = self.fast
                && self.matches == 1
                && self.single_match
                && self.last_match.is_some_and(|at| now - at < FAST_WINDOW);
            self.visible = self.matches >= 2 || quick;
        }
        self.multiple = self.len != 0;
        self.due[self.len] = Some(now + TTL);
        self.pending[self.len] = *ch;
        self.len += 1;
        if self.visible {
            self.surface.underline(out, bytes);
            self.stats.predicted += 1;
        }
    }
    pub fn before_paint(
        &mut self,
        old: &Screen,
        new: &Screen,
        now: Instant,
        paint: &[u8],
        out: &mut Vec<u8>,
    ) {
        // local_append proves a single default literal will replace the
        // entire speculative region. BS rewinds without clearing the line.
        let replace = self.visible
            && self.surface == Surface::Plain
            && self.len == 1
            && matches!(paint, [32..=126]);
        let start = out.len();
        self.receive(old, new, now, out);
        if replace {
            out.truncate(start);
            out.push(8);
        }
    }
    fn receive(&mut self, old: &Screen, new: &Screen, now: Instant, out: &mut Vec<u8>) {
        self.expire(now, out);
        self.erase(out);
        // Background repaints do not acknowledge keystrokes. Retain exactly
        // the original timeout while the entire input row is unchanged.
        let y = old.cursor.1 as usize;
        if (self.len > 0 || self.matches > 0)
            && old.cursor == new.cursor
            && old.alt == new.alt
            && old.rows.len() == new.rows.len()
            && old.rows[y] == new.rows[y]
        {
            return;
        }
        if self.len == 0 {
            self.reset();
            return;
        }
        let (x, y, _) = old.cursor;
        let (end, line, _) = new.cursor;
        let n = end.saturating_sub(x) as usize;
        let x = x as usize;
        let row = &old.rows[y as usize];
        let matches = line == y
            && old.alt == new.alt
            && old.rows.len() == new.rows.len()
            && (1..=self.len).contains(&n)
            && Surface::at(new, self.len - n) == Some(self.surface)
            && {
                let next = &new.rows[y as usize];
                next.id == row.id
                    && row.cells.len() == next.cells.len()
                    && row.cells[..x] == next.cells[..x]
                    && next.cells[x..x + n]
                        .iter()
                        .zip(&*self.pending)
                        .all(|(c, b)| {
                            let fg = c.style & 0x1ff_ffff;
                            let bg = (c.style >> 25) & 0x1ff_ffff;
                            c.width == 1
                                && c.style & (1 << 55) == 0
                                && (fg == 0 || fg != bg)
                                && c.text.as_bytes() == [*b]
                        })
            };
        if !matches {
            self.stats.corrected += self.count();
            if self.visible {
                self.fast = false;
            }
            self.reset();
            return;
        }
        if self.visible {
            self.stats.confirmed += n as u64;
            // After a second distinct echo even a partially drained burst
            // now has the same evidence as the normal two-step policy.
            self.matches = 2;
        }
        self.single_match = self.fast
            && !self.multiple
            && n == 1
            && self.len == 1
            && self.pending[0].is_ascii_alphabetic()
            && (!self.hint || new.rows[y as usize].cells[x].wire_style() == 0);
        self.hint = false;
        self.pending.copy_within(n..self.len, 0);
        self.due.copy_within(n..self.len, 0);
        self.len -= n;
        self.due[self.len..].fill(None);
        self.pending[self.len..].zeroize();
        // A merged batch supplies one observation. Partial confirmation never
        // extends the timeout of bytes still queued behind the first one.
        if self.len == 0 {
            self.visible = false;
            self.matches = (self.matches + 1).min(2);
            self.last_match = Some(now);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use retern::{Row, Vt};
    fn screen(text: &[u8]) -> Screen {
        let mut row = vec![Cell::default(); 24];
        for (dst, src) in row.iter_mut().zip(text) {
            *dst = (*src).into();
        }
        Screen {
            n: 1 + text.len() as u64,
            cursor: (text.len() as u16, 0, true),
            rows: vec![Row {
                id: 1,
                cells: row.into(),
            }],
            alt: false,
        }
    }
    fn warm(now: Instant) -> Predictor {
        let mut p = Predictor::default();
        for (i, b) in b"ab".iter().enumerate() {
            let s = screen(&b"ab"[..i]);
            let mut out = Vec::new();
            p.key(&s, &[*b], now, &mut out);
            p.receive(&s, &screen(&b"ab"[..=i]), now, &mut out);
            assert!(out.is_empty());
        }
        p
    }
    #[test]
    fn partial_and_merged_echo_replay_without_changing_the_grid() {
        let now = Instant::now();
        let mut p = warm(now);
        let s = screen(b"ab");
        let mut terminal = Vt::new(24, 1).unwrap();
        terminal.write(b"ab");
        let mut out = vec![];
        for b in b"cde" {
            p.key(&s, &[*b], now, &mut out);
        }
        assert_eq!(s, screen(b"ab"));
        let temp = terminal.feed(1, &out).unwrap();
        assert_eq!(temp.cursor, (5, 0, true));
        assert_ne!(temp.rows[0].cells[4].style >> 58, 0);
        let mut old = s;
        for (i, text) in [b"abc".as_slice(), b"abcde"].into_iter().enumerate() {
            out.clear();
            let new = screen(text);
            p.receive(&old, &new, now, &mut out);
            out.extend_from_slice(&text[old.cursor.0 as usize..]);
            p.overlay(&mut out);
            let got = terminal.feed(2 + i as u64, &out).unwrap();
            assert_eq!(got.cursor, (5, 0, true));
            assert_eq!(
                got.rows[0].cells[..text.len()],
                new.rows[0].cells[..text.len()]
            );
            assert_eq!(got.rows[0].cells[4].text, "e");
            old = new;
        }
        assert_eq!(p.stats.confirmed, 3);
        assert!(p.deadline().is_none());
    }
    #[test]
    fn no_response_expires_even_during_typing() {
        let now = Instant::now();
        let mut p = warm(now);
        let s = screen(b"ab");
        let mut out = vec![];
        p.key(&s, b"c", now, &mut out);
        let due = p.deadline().unwrap();
        p.key(&s, b"d", due - Duration::from_millis(2), &mut out);
        assert_eq!(p.deadline(), Some(due));
        p.expire(due, &mut out);
        p.key(&s, b"e", due, &mut out);
        let mut vt = Vt::new(24, 1).unwrap();
        vt.write(b"ab");
        let got = vt.feed(1, &out).unwrap();
        assert_eq!(got.cursor, s.cursor);
        assert_eq!(got.rows[0].cells, s.rows[0].cells);
        assert_eq!(p.stats.expired, 2);
        assert_eq!(p.stats.predicted, 2);
    }
    #[test]
    fn mismatch_or_layout_change_revokes_trust() {
        let t = Instant::now();
        let s = screen(b"ab");
        for k in 0..8 {
            let mut new = screen(b"abc");
            match k {
                0 => new = screen(b"ab*"),
                1 => new.cursor.2 = false,
                2 => new.alt = true,
                3 => new.rows[0].id += 1,
                4 => new = screen(b"xbc"),
                5 => std::sync::Arc::make_mut(&mut new.rows[0].cells)[2].style = 1 << 55,
                6 => {
                    std::sync::Arc::make_mut(&mut new.rows[0].cells)[2].style =
                        (1 << 24) | (1 << 49)
                }
                _ => new.cursor.0 = 1,
            }
            let mut p = warm(t);
            p.key(&s, b"c", t, &mut vec![]);
            let mut out = vec![];
            p.receive(&s, &new, t, &mut out);
            assert!(!out.is_empty());
            assert_eq!(p.stats.corrected, 1);
            out.clear();
            p.key(&new, b"d", t, &mut out);
            assert!(out.is_empty());
        }
    }
    #[test]
    fn controls_paste_overwrite_wrap_and_idle_do_not_speculate() {
        let t = Instant::now();
        for b in [
            b"\r".as_slice(),
            b"\x1b",
            b"\x7f",
            b"paste",
            "界".as_bytes(),
            b"\t",
        ] {
            let mut p = warm(t);
            let mut out = vec![];
            p.key(&screen(b"ab"), b, t, &mut out);
            p.key(&screen(b"ab"), b"c", t, &mut out);
            assert!(out.is_empty());
        }
        for k in 0..4 {
            let mut p = warm(t);
            let mut s = screen(b"ab");
            let mut at = t;
            match k {
                0 => s.cursor.2 = false,
                1 => s.cursor.0 = 1,
                2 => s.cursor.0 = 23,
                _ => at += Duration::from_secs(3),
            }
            let mut out = vec![];
            p.key(&s, b"c", at, &mut out);
            assert!(out.is_empty());
        }
    }
    #[test]
    fn each_pending_byte_retains_its_own_deadline() {
        let t = Instant::now();
        let mut p = warm(t);
        let mut out = vec![];
        let first = t + Duration::from_millis(95);
        p.key(&screen(b"ab"), b"c", t, &mut out);
        p.key(&screen(b"ab"), b"d", first, &mut out);
        p.receive(&screen(b"ab"), &screen(b"abc"), first, &mut out);
        p.expire(t + TTL, &mut out);
        assert_eq!(p.stats.expired, 0);
        assert_eq!(p.deadline(), Some(first + TTL));
        p.expire(first + TTL, &mut out);
        assert_eq!(p.stats.expired, 1);
    }

    fn styled(text: &[u8], block: bool) -> Screen {
        let mut s = screen(text);
        let cells = std::sync::Arc::make_mut(&mut s.rows[0].cells);
        if block {
            s.cursor.2 = false;
            cells[text.len()].style = 1 << 54;
        } else {
            for cell in cells {
                cell.style = 0x1123456 << 25;
            }
        }
        s
    }
    #[test]
    fn inverse_cursor_and_colored_blanks_restore_exactly() {
        for block in [false, true] {
            let t = Instant::now();
            let mut p = Predictor::default();
            for (i, b) in b"ab".iter().enumerate() {
                let s = styled(&b"ab"[..i], block);
                p.key(&s, &[*b], t, &mut vec![]);
                p.receive(&s, &styled(&b"ab"[..=i], block), t, &mut vec![]);
            }
            let s = styled(b"ab", block);
            let mut vt = Vt::new(24, 1).unwrap();
            vt.write(if block {
                b"\x1b[?25lab\x1b[7m \x1b[0m\x1b[D"
            } else {
                b"\x1b[48;2;18;52;86mab\x1b[K\x1b[0m"
            });
            let mut out = vec![];
            p.key(&s, b"c", t, &mut out);
            p.key(&s, b"d", t, &mut out);
            assert_eq!(p.stats.predicted, 2);
            let preview = vt.feed(1, &out).unwrap();
            assert_eq!(preview.cursor, (4, 0, !block));
            assert_eq!(preview.rows[0].cells[4].style, s.rows[0].cells[2].style);
            assert_ne!(preview.rows[0].cells[3].style >> 58, 0);
            out.clear();
            p.cancel(&mut out);
            let restored = vt.feed(2, &out).unwrap();
            assert_eq!(restored.cursor, s.cursor);
            assert_eq!(restored.rows[0].cells, s.rows[0].cells);
        }
    }
    #[test]
    fn unrelated_status_updates_neither_confirm_nor_cancel_input() {
        let t = Instant::now();
        let mut p = warm(t);
        let mut out = vec![];
        let mut old = screen(b"ab");
        old.rows.push(Row {
            id: 2,
            cells: screen(b"status").rows.remove(0).cells,
        });
        let mut new = old.clone();
        new.n += 1;
        new.rows[1].cells = screen(b"background").rows.remove(0).cells;
        p.receive(&old, &new, t, &mut out);
        p.key(&new, b"c", t, &mut out);
        assert_eq!(p.stats.predicted, 1);
        old = new.clone();
        new.n += 1;
        new.rows[1].cells = screen(b"update").rows.remove(0).cells;
        p.receive(&old, &new, t + Duration::from_millis(80), &mut out);
        assert_eq!(p.stats.confirmed + p.stats.corrected, 0);
        assert_eq!(p.deadline(), Some(t + TTL));
        p.expire(t + TTL, &mut out);
        assert_eq!(p.stats.expired, 1);
    }

    fn first_trial(old: &Screen, new: &Screen, key: u8, at: Instant) -> Predictor {
        let mut p = Predictor::new(Mode::Fast);
        let mut out = vec![];
        p.key(old, &[key], at, &mut out);
        p.receive(old, new, at, &mut out);
        assert!(out.is_empty());
        p
    }
    #[test]
    fn fast_is_explicit_and_never_guesses_the_first_key() {
        let t = Instant::now();
        let old = screen(b"");
        let new = screen(b"a");
        let mut out = vec![];
        let mut strict = Predictor::default();
        strict.key(&old, b"a", t, &mut out);
        strict.receive(&old, &new, t, &mut out);
        strict.key(&new, b"b", t, &mut out);
        assert!(out.is_empty());
        let mut p = first_trial(&old, &new, b'a', t);
        p.key(&new, b"b", t + Duration::from_millis(90), &mut out);
        assert_eq!(out, b"\x1b[4mb\x1b[0m");
        for (s, b) in [
            (screen(b"1"), b'1'),
            (screen(b"*"), b'a'),
            (new.clone(), b'a'),
        ] {
            let mut p = first_trial(&old, &s, b, t);
            out.clear();
            let dt = if b == b'a' && s == new { 250 } else { 50 };
            p.key(&s, b"c", t + Duration::from_millis(dt), &mut out);
            assert!(out.is_empty());
        }
    }
    #[test]
    fn fast_ignores_overwrite_but_observes_dismissed_faint_hint() {
        let t = Instant::now();
        let mut hint = screen(b"> suggestion");
        hint.cursor.0 = 2;
        let next = screen(b"> a");
        for faint in [false, true] {
            if faint {
                for c in &mut std::sync::Arc::make_mut(&mut hint.rows[0].cells)[2..12] {
                    c.style = 1 << 51;
                }
            }
            let mut p = first_trial(&hint, &next, b'a', t);
            p.key(&next, b"b", t, &mut vec![]);
            assert_eq!(p.stats.predicted, u64::from(faint));
        }
    }
    #[test]
    fn a_withdrawn_prediction_disables_fast_learning_for_the_session() {
        let t = Instant::now();
        for expired in [false, true] {
            let mut p = first_trial(&screen(b""), &screen(b"a"), b'a', t);
            let mut out = vec![];
            p.key(&screen(b"a"), b"b", t, &mut out);
            assert_eq!(p.stats.predicted, 1);
            if expired {
                p.expire(t + TTL, &mut out);
            } else {
                p.receive(&screen(b"a"), &screen(b"a*"), t, &mut out);
            }
            let now = t + TTL;
            out.clear();
            p.key(&screen(b""), b"c", now, &mut out);
            p.receive(&screen(b""), &screen(b"c"), now, &mut out);
            p.key(&screen(b"c"), b"d", now, &mut out);
            assert!(out.is_empty());
            p.receive(&screen(b"c"), &screen(b"cd"), now, &mut out);
            p.key(&screen(b"cd"), b"e", now, &mut out);
            assert!(!out.is_empty());
        }
    }
    #[test]
    fn one_literal_can_replace_the_underline_in_place() {
        let t = Instant::now();
        for byte in *b"c* " {
            let mut p = warm(t);
            let s = screen(b"ab");
            let mut vt = Vt::new(24, 1).unwrap();
            let mut out = vec![];
            p.key(&s, b"c", t, &mut out);
            vt.write(b"ab");
            vt.write(&out);
            out.clear();
            let new = screen(&[b'a', b'b', byte]);
            p.before_paint(&s, &new, t, &[byte], &mut out);
            assert_eq!(out, b"\x08");
            out.push(byte);
            p.overlay(&mut out);
            let restored = vt.feed(1, &out).unwrap();
            assert_eq!(restored.cursor, new.cursor);
            assert_eq!(restored.rows[0].cells, new.rows[0].cells);
        }
    }
    #[test]
    fn split_confirmation_of_a_batch_does_not_fast_start() {
        let t = Instant::now();
        let mut p = Predictor::new(Mode::Fast);
        let mut out = vec![];
        for b in b"ab" {
            p.key(&screen(b""), &[*b], t, &mut out);
        }
        p.receive(&screen(b""), &screen(b"a"), t, &mut out);
        p.receive(&screen(b"a"), &screen(b"ab"), t, &mut out);
        p.key(&screen(b"ab"), b"c", t, &mut out);
        assert!(out.is_empty());
    }
    #[test]
    fn a_single_match_cannot_open_a_long_speculative_burst() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let a = screen(b"a");
        let mut p = first_trial(&screen(b""), &a, b'a', t);
        let mut out = vec![];
        p.key(&a, b"b", t + ms(240), &mut out);
        p.key(&a, b"c", t + ms(300), &mut out);
        assert_eq!(p.stats.predicted, 1);
        assert_eq!(p.stats.cancelled, 1);
        let mut p = first_trial(&screen(b""), &a, b'a', t);
        for byte in b"bcd" {
            p.key(&a, &[*byte], t + ms(20), &mut out);
        }
        assert_eq!(p.stats.predicted, 2);
        assert_eq!(p.stats.cancelled, 2);
        let mut p = first_trial(&screen(b""), &a, b'a', t);
        p.key(&a, b"b", t + ms(10), &mut out);
        p.key(&a, b"c", t + ms(20), &mut out);
        p.receive(&a, &screen(b"ab"), t + ms(40), &mut out);
        p.key(&screen(b"ab"), b"d", t + ms(50), &mut out);
        p.key(&screen(b"ab"), b"e", t + ms(60), &mut out);
        assert_eq!(p.stats.predicted, 4);
        assert_eq!(p.stats.confirmed, 1);
    }
}
