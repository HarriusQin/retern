use super::*;
use std::{fs::File, io, os::fd::AsRawFd};

pub struct Display {
    tty: File,
    previous: Screen,
    prior: libc::termios,
    size: (u16, u16),
    scroll: bool,
    title_saved: bool,
    predictor: Option<predict::Predictor>,
}
/// Keep one pinned write alive across the timeout. Restarting a partially
/// completed write_all would duplicate key bytes on a congested connection.
pub async fn send<F, E>(tty: &mut Option<Display>, op: F) -> Result<()>
where
    F: Future<Output = std::result::Result<(), E>>,
    E: Into<anyhow::Error>,
{
    tokio::pin!(op);
    if let Some(d) = tty
        && let Some(due) = d.deadline()
    {
        tokio::select! {
            result=&mut op=>return result.map_err(Into::into),
            _=tokio::time::sleep_until(due)=>d.expire()?,
        }
    }
    op.await.map_err(Into::into)
}
fn check(code: i32) -> Result<()> {
    if code < 0 {
        Err(io::Error::last_os_error().into())
    } else {
        Ok(())
    }
}
impl Display {
    pub fn new(predict: Option<crate::predict::Mode>) -> Result<Self> {
        let tty = File::options().read(true).write(true).open("/dev/tty")?;
        // SAFETY: valid tty fd, termios buffers live through the calls.
        let prior = unsafe {
            let mut t = std::mem::zeroed();
            check(libc::tcgetattr(tty.as_raw_fd(), &mut t))?;
            let mut raw = t;
            libc::cfmakeraw(&mut raw);
            check(libc::tcsetattr(tty.as_raw_fd(), libc::TCSANOW, &raw))?;
            t
        };
        let mut d = Self {
            tty,
            prior,
            predictor: predict.map(predict::Predictor::new),
            previous: Screen::default(),
            size: (0, 0),
            title_saved: false,
            scroll: std::env::var("TERM").is_ok_and(|term| {
                term == "xterm"
                    || term.starts_with("xterm-")
                    || matches!(term.as_str(), "foot" | "alacritty" | "wezterm")
            }) && crate::config::var_os("NO_SCROLL").is_none(),
        };
        d.changed()?;
        d.tty.write_all(b"\x1b[?1049h\x1b[?7l")?;
        Ok(d)
    }
    pub fn changed(&mut self) -> Result<bool> {
        // SAFETY: TIOCGWINSZ fills the winsize structure supplied by pointer.
        let sz = unsafe {
            let mut s: libc::winsize = std::mem::zeroed();
            check(libc::ioctl(self.tty.as_raw_fd(), libc::TIOCGWINSZ, &mut s))?;
            s
        };
        let new = (sz.ws_col.clamp(1, 512), sz.ws_row.clamp(1, 256));
        let changed = self.size != new;
        self.size = new;
        if changed {
            // The next draw repaints the whole grid at its new dimensions.
            if let Some(p) = &mut self.predictor {
                p.cancel(&mut Vec::new());
            }
            self.previous = Screen::default();
        }
        Ok(changed)
    }
    pub fn dimensions(&self) -> (u16, u16) {
        self.size
    }
    pub fn workspace_role(&mut self, writer: bool) -> Result<()> {
        if !self.title_saved {
            self.tty.write_all(b"\x1b[22;0t")?;
            self.title_saved = true;
        } else if !writer {
            self.tty.write_all(b"\x07")?;
        }
        let label = if writer { "writer" } else { "readonly" };
        write!(self.tty, "\x1b]0;ReTern [{label}]\x07")?;
        Ok(())
    }
    pub fn resize(&self) -> [u8; 5] {
        let [a, b] = self.size.0.to_be_bytes();
        let [c, d] = self.size.1.to_be_bytes();
        [3, a, b, c, d]
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.predictor
            .as_ref()
            .and_then(predict::Predictor::deadline)
    }
    pub fn input(&mut self, bytes: &[u8]) -> Result<()> {
        if let Some(p) = &mut self.predictor {
            let mut out = zeroize::Zeroizing::new(Vec::new());
            p.key(&self.previous, bytes, Instant::now(), &mut out);
            self.tty.write_all(&out)?;
        }
        Ok(())
    }
    pub fn expire(&mut self) -> Result<()> {
        if let Some(p) = &mut self.predictor {
            let mut out = Vec::new();
            p.expire(Instant::now(), &mut out);
            self.tty.write_all(&out)?;
        }
        Ok(())
    }
    pub fn cancel(&mut self) -> Result<()> {
        if let Some(p) = &mut self.predictor {
            let mut out = Vec::new();
            p.cancel(&mut out);
            self.tty.write_all(&out)?;
        }
        Ok(())
    }
    pub fn draw(&mut self, s: &Screen, full: bool) -> Result<()> {
        // An old-size cached frame may be visible during a resize. Do not
        // assume its cursor can be addressed on the new local grid.
        let same_size =
            s.rows.len() == self.size.1 as usize && s.rows[0].cells.len() == self.size.0 as usize;
        let buf = if same_size && self.scroll {
            render_with_scroll(&self.previous, s)?
        } else if same_size {
            render(&self.previous, s)?
        } else {
            render(&Screen::default(), s)?
        };
        if let Some(p) = &mut self.predictor {
            let mut out = zeroize::Zeroizing::new(Vec::new());
            if full || !same_size {
                p.cancel(&mut out);
            } else {
                p.before_paint(&self.previous, s, Instant::now(), &buf, &mut out);
            }
            if out.is_empty() {
                self.tty.write_all(&buf)?;
            } else {
                out.extend_from_slice(&buf);
                p.overlay(&mut out);
                self.tty.write_all(&out)?;
            }
        } else {
            self.tty.write_all(&buf)?;
        }
        self.previous = if same_size {
            s.clone()
        } else {
            Screen::default()
        };
        Ok(())
    }
}

/// A normal paint restores SGR and the requested cursor. A following confirmed
/// default-style ASCII append can therefore be emitted as a single literal.
fn local_append(previous: &Screen, s: &Screen) -> Option<u8> {
    let (x, y, visible) = previous.cursor;
    if previous.alt != s.alt
        || previous.rows.len() != s.rows.len()
        || s.cursor != (x + 1, y, visible)
    {
        return None;
    }
    let i = x as usize;
    let row = s.rows.get(y as usize)?;
    let old = &previous.rows[y as usize];
    if row.cells.len() != old.cells.len() || i + 1 >= row.cells.len() {
        return None;
    }
    let cell = &row.cells[i];
    let [ch @ 32..=126] = cell.text.as_bytes() else {
        return None;
    };
    if cell.width != 1 || old.cells[i].width != 1 || cell.wire_style() != 0 {
        return None;
    }
    for (k, (a, b)) in previous.rows.iter().zip(&s.rows).enumerate() {
        if k == y as usize {
            if a.cells[..i] != b.cells[..i] || a.cells[i + 1..] != b.cells[i + 1..] {
                return None;
            }
        } else if !std::sync::Arc::ptr_eq(&a.cells, &b.cells) && a.cells != b.cells {
            return None;
        }
    }
    Some(*ch)
}
#[derive(Clone, Copy)]
struct Scroll {
    src: usize,
    dst: usize,
    len: usize,
}
impl Scroll {
    /// Match a contiguous translation. IDs only nominate a candidate, and
    /// the final patch always compares the actual cells against its result.
    fn find(old: &Screen, s: &Screen) -> Option<Self> {
        if old.alt != s.alt
            || old.rows.len() != s.rows.len()
            || s.rows.len() < 4
            || old.rows[0].cells.len() != s.rows[0].cells.len()
            || old.rows.iter().zip(&s.rows).all(|(a, b)| a.id == b.id)
        {
            return None;
        }
        let index: std::collections::HashMap<_, _> = old
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.id, i))
            .collect();
        let mut best = Self {
            src: 0,
            dst: 0,
            len: 0,
        };
        let mut dst = 0;
        while dst < s.rows.len() {
            let Some(&src) = index.get(&s.rows[dst].id) else {
                dst += 1;
                continue;
            };
            if src == dst {
                dst += 1;
                continue;
            }
            let mut len = 0;
            while let (Some(a), Some(b)) = (old.rows.get(src + len), s.rows.get(dst + len)) {
                if a.id != b.id
                    || (!std::sync::Arc::ptr_eq(&a.cells, &b.cells) && a.cells != b.cells)
                {
                    break;
                }
                len += 1;
            }
            if len > best.len {
                best = Self { src, dst, len };
            }
            dst += len.max(1);
        }
        (best.len >= 3).then_some(best)
    }

    fn region(self) -> std::ops::Range<usize> {
        self.src.min(self.dst)..self.src.max(self.dst) + self.len
    }
    // Exposed lines are blank after scrolling with default SGR.
    fn prior(self, y: usize) -> Option<usize> {
        if self.region().contains(&y) {
            (self.dst..self.dst + self.len)
                .contains(&y)
                .then(|| self.src + (y - self.dst))
        } else {
            Some(y)
        }
    }
    fn emit(self, out: &mut Vec<u8>) -> Result<()> {
        let r = self.region();
        let dir = if self.src > self.dst { 'S' } else { 'T' };
        write!(
            out,
            "\x1b[{};{}r\x1b[{}{dir}\x1b[r",
            r.start + 1,
            r.end,
            self.src.abs_diff(self.dst)
        )?;
        Ok(())
    }
}

fn render_with_scroll(previous: &Screen, s: &Screen) -> Result<Vec<u8>> {
    let Some(motion) = Scroll::find(previous, s) else {
        return render(previous, s);
    };
    if let Some(ch) = local_append(previous, s) {
        return Ok(vec![ch]);
    }
    let candidate = paint(previous, s, Some(motion), usize::MAX)?.unwrap();
    // The direct painter can stop as soon as it cannot win.
    Ok(paint(previous, s, None, candidate.len())?.unwrap_or(candidate))
}

fn render(previous: &Screen, s: &Screen) -> Result<Vec<u8>> {
    if let Some(ch) = local_append(previous, s) {
        return Ok(vec![ch]);
    }
    Ok(paint(previous, s, None, usize::MAX)?.unwrap())
}

fn paint(
    previous: &Screen,
    s: &Screen,
    scroll: Option<Scroll>,
    budget: usize,
) -> Result<Option<Vec<u8>>> {
    let mut buf = Vec::from(&b"\x1b[?25l\x1b[0m"[..]);
    if let Some(motion) = scroll {
        motion.emit(&mut buf)?;
    }
    let mut prev = (0, None);
    for (i, row) in s.rows.iter().enumerate() {
        let (mut start, mut stop) = (0, row.cells.len());
        if buf.len() >= budget {
            return Ok(None);
        }
        let source = scroll.map_or(Some(i), |motion| motion.prior(i));
        if source.is_none() {
            while stop > 0 {
                let c = &row.cells[stop - 1];
                if !c.is_default_blank() {
                    break;
                }
                stop -= 1;
            }
            if stop == 0 {
                continue;
            }
            while start < stop && row.cells[start].is_default_blank() {
                start += 1;
            }
        }
        if let Some(old) = source
            .and_then(|y| previous.rows.get(y))
            .filter(|r| r.cells.len() == stop && previous.alt == s.alt)
        {
            if std::sync::Arc::ptr_eq(&old.cells, &row.cells) {
                continue;
            }
            while start < stop && old.cells[start] == row.cells[start] {
                start += 1;
            }
            if start == stop {
                continue;
            }
            while stop > start && old.cells[stop - 1] == row.cells[stop - 1] {
                stop -= 1;
            }
            // A wide glyph occupies its lead and tail in both renderings.
            while start > 0 && (old.cells[start].width == 0 || row.cells[start].width == 0) {
                start -= 1;
            }
            while stop < row.cells.len()
                && (old.cells[stop].width == 0 || row.cells[stop].width == 0)
            {
                stop += 1;
            }
        }
        write!(buf, "\x1b[{};{}H", i + 1, start + 1)?;
        // EL affects the whole suffix, including unchanged styled blanks.
        if stop - start > 3
            && row.cells[start..]
                .iter()
                .all(retern::Cell::is_default_blank)
        {
            if prev != (0, None) {
                buf.extend_from_slice(b"\x1b[0m");
                prev = (0, None);
            }
            buf.extend_from_slice(b"\x1b[K");
            continue;
        }
        for c in &row.cells[start..stop] {
            if c.width == 0 {
                continue;
            }
            let st = c.style;
            if (st, c.line_color) != prev {
                write!(buf, "\x1b[0")?;
                for (shift, code) in [(0, 38), (25, 48)] {
                    let v = st >> shift;
                    if v & (1 << 24) != 0 {
                        write!(
                            buf,
                            ";{code};2;{};{};{}",
                            v >> 16 & 255,
                            v >> 8 & 255,
                            v & 255
                        )?;
                    }
                }
                for (k, code) in [1, 2, 3, 5, 7, 8, 9, 53].iter().enumerate() {
                    if st & (1 << (50 + k)) != 0 {
                        write!(buf, ";{code}")?
                    }
                }
                if st >> 58 != 0 {
                    write!(buf, ";4:{}", st >> 58)?
                }
                if let Some([r, g, b]) = c.line_color {
                    write!(buf, ";58:2::{r}:{g}:{b}")?;
                }
                buf.push(b'm');
                prev = (st, c.line_color);
            }
            buf.extend_from_slice(c.text.as_bytes());
        }
    }
    write!(buf, "\x1b[0m\x1b[{};{}H", s.cursor.1 + 1, s.cursor.0 + 1)?;
    if s.cursor.2 {
        buf.extend_from_slice(b"\x1b[?25h")
    }
    Ok((buf.len() <= budget).then_some(buf))
}
impl Drop for Display {
    fn drop(&mut self) {
        if self.title_saved {
            let _ = self.tty.write_all(b"\x1b[23;0t");
        }
        let _ = self.tty.write_all(b"\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l");
        if let Some(p) = &mut self.predictor
            && crate::config::var_os("PREDICT_STATS").is_some()
        {
            p.cancel(&mut Vec::new());
            let s = &p.stats;
            let _ = writeln!(
                io::stderr(),
                "PREDICT predicted={} confirmed={} corrected={} expired={} cancelled={}",
                s.predicted,
                s.confirmed,
                s.corrected,
                s.expired,
                s.cancelled
            );
        }
        // SAFETY: restore the saved attributes on the same still-open fd.
        unsafe {
            libc::tcsetattr(self.tty.as_raw_fd(), libc::TCSANOW, &self.prior);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stalled_transport_allows_rollback_without_duplicate_input() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (writer, reader) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let mut reader = tokio::net::UnixStream::from_std(reader).unwrap();
        let mut model = Vt::new(24, 2).unwrap();
        let mut d = Display {
            tty: File::from(OwnedFd::from(writer)),
            // SAFETY: termios has only integer fields and arrays. The test
            // sink is a socket, so the best-effort tcsetattr has no effect.
            prior: unsafe { std::mem::zeroed() },
            title_saved: false,
            scroll: false,
            size: (24, 2),
            previous: Screen::default(),
            predictor: Some(Default::default()),
        };
        d.draw(&model.feed(1, b"READY").unwrap(), true).unwrap();
        for (n, ch) in b"ab".iter().enumerate() {
            d.input(&[*ch]).unwrap();
            d.draw(&model.feed(2 + n as u64, &[*ch]).unwrap(), false)
                .unwrap();
        }
        d.input(b"c").unwrap();
        let mut tty = Some(d);
        let (mut tx, mut rx) = tokio::io::duplex(1);
        // Backpressure midway through a write. The receiver refuses to drain
        // the stream until it sees the foreground preview disappear.
        let mut pending = Vec::new();
        let receive = async {
            let mut buf = [0u8; 256];
            while !pending.ends_with(b"\x1b[1D\x1b[K") {
                let n = reader.read(&mut buf).await.unwrap();
                assert_ne!(n, 0);
                pending.extend_from_slice(&buf[..n]);
            }
            let mut bytes = [0u8; 2];
            rx.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"xy");
        };
        let pair = async {
            let (result, ()) = tokio::join!(send(&mut tty, tx.write_all(b"xy")), receive);
            result.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(2), pair)
            .await
            .unwrap();
        assert_eq!(
            tty.as_ref()
                .unwrap()
                .predictor
                .as_ref()
                .unwrap()
                .stats
                .expired,
            1
        );
    }

    #[test]
    fn replay_paint_with_width_changes_and_cursor() {
        let mut model = Vt::new(36, 6).unwrap();
        let mut terminal = Vt::new(36, 6).unwrap();
        terminal.write(b"\x1b[?7l");
        let mut prev = Screen::default();
        for (i, s) in [
            "hello",
            "X",
            "界",
            "y",
            "\x1b[1;7Haa",
            "\x1b[1;8H名",
            "\x1b[1;9Hc",
            "\x1b[3;1H\x1b[31m123\x1b[0m",
            "\x1b[3;2Ha",
            "\x1b[?25l",
            "\x1b[4;6Hcafe\u{301}",
            "\x1b[?25h",
            "\x1b[2K",
        ]
        .iter()
        .enumerate()
        {
            let next = model.feed(i as u64 + 1, s.as_bytes()).unwrap();
            let paint = render(&prev, &next).unwrap();
            if i == 1 {
                assert_eq!(paint, b"X");
            }
            let replay = terminal.feed(i as u64 + 1, &paint).unwrap();
            assert_eq!(replay.cursor, next.cursor, "step {i}");
            for (a, b) in replay.rows.iter().zip(&next.rows) {
                assert_eq!(a.cells, b.cells, "step {i}");
            }
            prev = next;
        }
    }

    fn same_display(actual: &Screen, expected: &Screen) {
        assert_eq!(actual.cursor, expected.cursor);
        assert_eq!(actual.rows.len(), expected.rows.len());
        for (i, (a, b)) in actual.rows.iter().zip(&expected.rows).enumerate() {
            assert_eq!(a.cells, b.cells, "row {i}");
        }
    }

    #[test]
    fn replay_region_scroll() {
        let mut vt = Vt::new(96, 24).unwrap();
        let mut viewer = Vt::new(96, 24).unwrap();
        viewer.write(b"\x1b[?7l");
        let mut first = String::new();
        for i in 1..=24 {
            let ch = char::from(b'A' + i as u8);
            first += &format!(
                "\x1b[{i};1H\x1b[38;2;{i};63;67m界{:86}\x1b[0m",
                ch.to_string().repeat(86)
            );
        }
        let mut old = vt.feed(1, first.as_bytes()).unwrap();
        viewer.write(&render(&Screen::default(), &old).unwrap());
        for (step, (up, count)) in [(true, 1), (false, 2), (true, 5), (false, 1)]
            .into_iter()
            .enumerate()
        {
            let mut next = old.clone();
            next.n += 1;
            let region = &mut next.rows[1..23];
            if up {
                region.rotate_left(count);
            } else {
                region.rotate_right(count);
            }
            let edge = if up { 23 - count } else { 1 };
            for k in edge..edge + count {
                next.rows[k].id = 1000 + 100 * step as u64 + k as u64;
                let mut cells = vec![retern::Cell::default(); 96];
                if k == edge {
                    cells[if count == 1 { 2 } else { 86 }] = retern::Cell::from(b'0' + k as u8);
                    cells[90].style = 1 << 50; // styled blank is visible state
                } // all other exposed rows stay blank
                next.rows[k].cells = cells.into();
            }
            std::sync::Arc::make_mut(&mut next.rows[0].cells)[6] =
                retern::Cell::from(b'a' + step as u8);
            next.cursor = (step as u16, 22, up);
            let direct = render(&old, &next).unwrap();
            let adaptive = render_with_scroll(&old, &next).unwrap();
            println!(
                "paint up={up} count={count} direct={} selected={}",
                direct.len(),
                adaptive.len()
            );
            assert!(adaptive.len() < direct.len());
            if count > 1 {
                assert!(adaptive.len() < 100);
            }
            assert!(adaptive.windows(3).any(|w| w == b"\x1b[r"));
            same_display(&viewer.feed(next.n, &adaptive).unwrap(), &next);
            old = next;
        }
    }

    #[test]
    fn row_ids_are_only_a_hint() {
        let mut vt = Vt::new(24, 6).unwrap();
        let old = vt
            .feed(1, b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix")
            .unwrap();
        let mut new = old.clone();
        for (k, row) in new.rows.iter_mut().enumerate() {
            row.id = old.rows[(k + 1) % 6].id;
        }
        assert_eq!(
            render_with_scroll(&old, &new).unwrap(),
            render(&old, &new).unwrap()
        );
        new.rows.rotate_left(1);
        new.alt = !old.alt;
        assert_eq!(
            render_with_scroll(&old, &new).unwrap(),
            render(&old, &new).unwrap()
        );
        new.alt = old.alt;
        new.rows.pop();
        assert_eq!(
            render_with_scroll(&old, &new).unwrap(),
            render(&old, &new).unwrap()
        );
    }

    #[test]
    fn erase_only_default_spaces_to_right_margin() {
        let mut src = Vt::new(60, 4).unwrap();
        let mut dst = Vt::new(60, 4).unwrap();
        dst.write(b"\x1b[?7l");
        let old = src
            .feed(
                1,
                b"abcdefghij\x1b[1;55H\x1b[45m  \x1b[0m\x1b[2;1Hxxxabcdefghijk\x1b[3;1Habcdefghi",
            )
            .unwrap();
        let next = src
            .feed(
                2,
                b"\x1b[1;2H         \x1b[2;1H\x1b[K\x1b[3;1H\x1b[41m        \x1b[0m",
            )
            .unwrap();
        dst.write(&render(&Screen::default(), &old).unwrap());
        let chosen = render_with_scroll(&old, &next).unwrap();
        assert_eq!(chosen.windows(3).filter(|w| *w == b"\x1b[K").count(), 1);
        same_display(&dst.feed(2, &chosen).unwrap(), &next);
    }
}
