//! Same deterministic Ghostty + encoder loop before and after optimization.
//! Compile with scripts in this directory, outside the runtime.
use std::hint::black_box;
use std::time::Instant;
use retern::{Encoder, Vt};
fn main() {
    for name in ["echo", "redraw", "move"] {
        let mut vt = Vt::new(96, 24).unwrap();
        let mut enc = Encoder::default();
        let mut size = 0;
        enc.commit(vt.feed(1, b"READY").unwrap()).unwrap();
        let start = Instant::now();
        for n in 2..=6001 {
            let ch = b'a' + (n % 26) as u8;
            let data: &[u8] = match name {
                "echo" if n % 80 != 0 => std::slice::from_ref(&ch),
                "echo" => b"\r\n",
                "redraw" => b"\x1b[3;1Hrepeat this text\x1b[1;1H",
                _ if n % 2 == 1 => b"\x1b[1;1H",
                _ => b"\x1b[2;2H",
            };
            let mut frame = vt.feed(n, black_box(data)).unwrap();
            vt.motion(&mut frame, enc.screen());
            enc.commit(frame).unwrap();
            size += black_box(enc.compact(n - 1)).len();
        }
        println!("{} {} {}", name, start.elapsed().as_nanos() / 6000, size);
    }
}
