use retern::*;
use std::sync::Arc;

fn grid(n: u64) -> Screen {
    let mut v = Vt::new(48, 5).unwrap();
    v.feed(n, b"\x1b[2;4H\x1b[38;2;1;2;3mabcdef\x1b[0m\x1b[2;5H")
        .unwrap()
}
#[test]
fn strict_predecessor_only() {
    let prev = grid(127);
    let mut curr = prev.clone();
    curr.n = 128;
    curr.cursor.0 += 1;
    Arc::make_mut(&mut curr.rows[1].cells)[4].text = "Q".into();
    let delta = curr.residual(&prev, 64).unwrap();
    assert_eq!(delta.len(), 5);
    assert_eq!(header(&delta).unwrap(), (128, 127));
    assert!(curr.residual(&prev, 5).is_none());
    for k in 0..delta.len() {
        let mut test = prev.clone();
        assert!(test.apply(&delta[..k]).is_err());
        assert_eq!(test, prev);
    }
    let mut behind = grid(126);
    assert!(behind.apply(&delta).is_err());
    assert!(curr.residual(&behind, 100).is_none());
    let mut got = prev.clone();
    assert!(got.apply(&delta).unwrap());
    assert_eq!(got, curr);
    assert!(!got.apply(&delta).unwrap());
    curr.rows.swap(0, 1);
    assert!(curr.residual(&prev, 100).is_none());
    curr.rows.swap(0, 1);
    curr.alt = !curr.alt;
    assert!(curr.residual(&prev, 100).is_none());
}
#[test]
fn prediction_is_lossless_and_fails_atomically() {
    let mut vt = Vt::new(64, 6).unwrap();
    let mut old = vt.feed(1, b"abc\x1b[3;1H\x1b[31mRED\x1b[0m").unwrap();
    for (i, bytes) in [
        "a",
        "界",
        "e\u{301}",
        "\x1b[?25l",
        "\x1b[1;2H△",
        "\x1b[3;2H\x1b[31mzx\x1b[0mR",
        "\x1b[1;1H\x1b[4:3;58:2::1:2:3m名",
        "\x1b[6;57Habcdefgh",
        "\x1b[?25h\x1b[H",
    ]
    .iter()
    .enumerate()
    {
        let s = vt.feed(2 + i as u64, bytes.as_bytes()).unwrap();
        let wire = s.residual(&old, 4096).unwrap();
        let mut got = old.clone();
        assert!(got.apply_local(&wire).unwrap());
        assert_eq!(got, s);
        let mut invalid = wire;
        invalid.push(0);
        assert!(old.apply(&invalid).is_err());
        assert_eq!(old.n, i as u64 + 1);
        old = s;
    }
}
#[test]
fn arbitrary_edits_across_varint_boundaries() {
    let mut prev = grid(16300);
    let mut x = 71u64;
    for _ in 0..400 {
        let mut next = prev.clone();
        next.n += 1;
        for _ in 0..7 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            let row = &mut next.rows[(x % 5) as usize];
            let cell = &mut Arc::make_mut(&mut row.cells)[((x >> 17) % 48) as usize];
            cell.text = char::from(32 + ((x >> 30) % 95) as u8).to_string();
            if x.is_multiple_of(4) {
                cell.style = 1 << 50;
            }
        }
        next.cursor = (((x >> 3) % 48) as u16, ((x >> 8) % 5) as u16, x & 1 == 1);
        let packet = next.residual(&prev, 1024).unwrap();
        let mut got = prev.clone();
        got.apply(&packet).unwrap();
        assert_eq!(got, next);
        prev = next;
    }
}
#[test]
fn ordered_echo_reconstruction_never_uses_display_position() {
    assert!(expand_echo(0, b'A').is_err());
    assert!(expand_echo(u64::MAX, b'A').is_err());
    assert!(expand_echo(4, 27).is_err());
    let mut view = grid(128);
    let earlier = expand_echo(126, b'q').unwrap();
    assert_eq!(header(&earlier).unwrap(), (127, 126));
    assert!(!view.apply(&earlier).unwrap());
    for n in [127, 128, 16383, 16384] {
        assert_eq!(header(&expand_echo(n, b'Z').unwrap()).unwrap(), (n + 1, n));
    }
}
