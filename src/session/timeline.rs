//! Opt-in, bounded anonymous timing and edge prices. Keep formatting and
//! counterfactual compression out of the normal path. Never keep screen data.
use super::*;
const MAX: usize = 4096;
const DEPTH: usize = 8;

pub(super) struct Timeline {
    start: Instant,
    lines: Vec<String>,
    frames: usize,
    base: u64,
    pinned: bool,
    clipped: bool,
}
impl Timeline {
    pub fn new(base: u64) -> Self {
        Self {
            start: Instant::now(),
            lines: Vec::new(),
            frames: 0,
            base,
            pinned: true,
            clipped: false,
        }
    }
    fn full(&mut self) -> bool {
        self.clipped |= self.lines.len() >= MAX;
        self.clipped
    }
    pub fn event(&mut self, kind: &'static str, value: u64) {
        if self.full() {
            return;
        }
        if matches!(kind, "key" | "resize" | "repair" | "reject") {
            self.pinned = true;
        }
        self.lines.push(format!(
            "TN {kind} {} {value}",
            self.start.elapsed().as_micros()
        ));
    }
    pub fn frame(&mut self, enc: &Encoder, selected: usize, mandatory: bool) {
        if self.full() {
            return;
        }
        let n = enc.screen().n;
        let required = u8::from(self.pinned || mandatory);
        let mut line = format!(
            "TN f {} {n} {required} {selected}",
            self.start.elapsed().as_micros()
        );
        // An explicit, independent, checked reliable patch. Each starting
        // point is assumed known. No template, implicit number or live ACK.
        for d in 1..=(self.frames + 1).min(DEPTH) {
            let raw = enc.encode(if d > self.frames {
                self.base
            } else {
                n - d as u64
            });
            let Ok(packed) = retern::pack(&raw) else {
                self.clipped = true;
                return;
            };
            let bytes = packed.len() + 8 + usize::from(raw[0] != 0x31);
            line.push_str(&format!(" {bytes}"));
        }
        self.frames += 1;
        self.pinned = false;
        self.lines.push(line);
    }
    pub fn report(&self) {
        for line in &self.lines {
            eprintln!("{line}");
        }
        eprintln!("TN end {} {}", self.frames, u8::from(self.clipped));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resumed_trace_uses_the_verified_base() {
        let mut t = Timeline::new(0);
        let mut enc = Encoder::default();
        let mut vt = Vt::new(30, 4).unwrap();
        enc.commit(vt.feed(1, b"before").unwrap()).unwrap();
        enc.commit(vt.feed(2, b"during gap").unwrap()).unwrap();
        enc.commit(vt.feed(3, b"x").unwrap()).unwrap();
        t.frame(&enc, 12, false);
        let bytes = retern::pack(&enc.encode(0)).unwrap().len() + 8;
        assert_eq!(
            t.lines[0].split_whitespace().last(),
            Some(bytes.to_string().as_str())
        );
    }
    #[test]
    fn trace_contains_only_metadata_and_is_bounded() {
        let mut t = Timeline::new(0);
        let mut enc = Encoder::default();
        let mut vt = Vt::new(30, 4).unwrap();
        for (i, text) in [b"secret".as_slice(), b"1", b"2"].into_iter().enumerate() {
            if i == 2 {
                t.event("key", 1);
            }
            enc.commit(vt.feed(i as u64 + 1, text).unwrap()).unwrap();
            t.frame(&enc, 12, false);
        }
        assert_eq!(t.frames, 3);
        assert_eq!(t.lines[0].split_whitespace().nth(4), Some("1"));
        assert_eq!(t.lines[1].split_whitespace().nth(4), Some("0"));
        assert_eq!(t.lines[3].split_whitespace().nth(4), Some("1"));
        assert_eq!(t.lines[3].split_whitespace().count(), 9);
        assert!(!t.lines.join("").contains("secret"));
        for _ in 0..MAX {
            t.event("pty", 1);
        }
        assert!(t.clipped);
        assert_eq!(t.lines.len(), MAX);
    }
}
