use retern::*;

fn frame(n: u64, lines: &[(u64, &str)]) -> Screen {
    Screen {
        n,
        cursor: (0, 0, true),
        alt: false,
        rows: lines
            .iter()
            .map(|&(id, s)| Row {
                id,
                cells: s.chars().map(|ch| Cell::from(ch as u8)).collect(),
            })
            .collect(),
    }
}
#[test]
fn every_intermediate_including_reverts_and_scrolling() {
    let states = [
        frame(1, &[(1, "aaaa"), (2, "bbbb"), (3, "cccc")]),
        frame(2, &[(1, "aaaa"), (2, "bXbb"), (3, "cccc")]),
        frame(3, &[(2, "bbbb"), (3, "ccc!"), (4, "new!")]),
        frame(4, &[(2, "bbb!"), (3, "cccc"), (4, "    ")]),
        frame(5, &[(3, "cccc"), (4, "five"), (5, "more")]),
    ];
    let mut enc = Encoder::default();
    for target in &states {
        enc.commit(target.clone()).unwrap();
        for base in 0..target.n {
            let wire = enc.encode(base);
            for start in base..target.n {
                let mut got = if start == 0 {
                    Screen::default()
                } else {
                    states[start as usize - 1].clone()
                };
                assert!(got.apply(&wire).unwrap());
                assert_eq!(&got, target);
                assert!(!got.apply(&wire).unwrap());
            }
        }
    }
}
#[test]
fn reject_truncation_and_stale_resize() {
    let mut enc = Encoder::default();
    enc.commit(frame(1, &[(1, "1234")])).unwrap();
    let old = enc.encode(0);
    let mut view = Screen::default();
    let new = frame(2, &[(2, "bigger")]);
    enc.commit(new.clone()).unwrap();
    let pkt = enc.encode(1);
    for cut in 0..pkt.len() {
        assert!(view.apply(&pkt[..cut]).is_err());
        assert_eq!(view, Screen::default());
    }
    assert!(view.apply(&pkt).unwrap());
    assert!(!view.apply(&old).unwrap());
    assert_eq!(view, new);
}
#[test]
fn compact_single_change_and_merge_gap() {
    let mut enc = Encoder::default();
    let mut f = frame(1, &[(1, &" ".repeat(240))]);
    enc.commit(f.clone()).unwrap();
    f.n = 2;
    std::sync::Arc::make_mut(&mut f.rows[0].cells)[4] = Cell::from(b'x');
    enc.commit(f.clone()).unwrap();
    let one = enc.encode(1).len();
    assert!(one < 25, "{one}");
    f.n = 3;
    std::sync::Arc::make_mut(&mut f.rows[0].cells)[7] = Cell::from(b'y');
    enc.commit(f).unwrap();
    assert_eq!(enc.encode(1).len(), one + 3);
}
#[test]
fn vt_wide_style_and_scroll() {
    let mut vt = Vt::new(12, 3).unwrap();
    let a = vt
        .feed(
            1,
            "\x1b[1;31m中e\u{301}\x1b[0m\r\nsecond\r\nthird".as_bytes(),
        )
        .unwrap();
    assert_eq!(a.rows[0].cells[0].text, "中");
    assert_ne!(a.rows[0].cells[0].style, Default::default());
    assert_eq!(a.rows[0].cells[1].width, 0);
    assert_eq!(a.rows[0].cells[2].text, "e\u{301}");
    let b = vt.feed(2, b"\r\nfourth").unwrap();
    assert_eq!(b.rows[0].id, a.rows[1].id);
    let mut enc = Encoder::default();
    let mut view = Screen::default();
    for screen in [a, b] {
        enc.commit(screen.clone()).unwrap();
        view.apply(&enc.encode(view.n)).unwrap();
        assert_eq!(view, screen);
    }
}

#[test]
fn nonconsecutive_packets_and_arbitrary_mutations() {
    let mut seed = 17u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed as usize
    };
    let mut enc = Encoder::default();
    let mut history = vec![Screen::default()];
    let mut s = frame(1, &[(1, "aabbccdd"), (2, "        "), (3, "abcdefgh")]);
    let mut id = 3;
    for n in 1..=180 {
        s.n = n;
        if n % 7 == 0 {
            s.rows.rotate_left(1);
            id += 1;
            s.rows[2].id = id;
        }
        if n % 23 == 0 {
            s.alt = !s.alt;
        }
        for _ in 0..next() % 5 {
            let cell = &mut std::sync::Arc::make_mut(&mut s.rows[next() % 3].cells)[next() % 8];
            cell.style = (next() % 8) as u64;
            cell.text = ["q", "é", "x", " ", "m"][next() % 5].into();
        }
        enc.commit(s.clone()).unwrap();
        let b = n.saturating_sub(13);
        let wire = enc.encode(b);
        for prior in &history[b as usize..] {
            let mut got = prior.clone();
            assert!(got.apply(&wire).unwrap());
            assert_eq!(got, s);
        }
        history.push(s.clone());
    }
}
#[test]
fn reject_invalid_or_missing_base() {
    let mut enc = Encoder::default();
    let mut s = frame(1, &[(1, "text")]);
    enc.commit(s.clone()).unwrap();
    s.n = 2;
    enc.commit(s).unwrap();
    let mut got = Screen::default();
    assert!(got.apply(&enc.encode(1)).is_err());
    for corrupt in [
        vec![0x31; 10],
        vec![0x30, 255, 255, 255, 255, 255, 255, 255, 255, 255, 2],
        vec![0x31, 1, 0, 1, 0, 0, 1, 1, 1, 0, 0],
    ] {
        assert!(got.apply(&corrupt).is_err());
        assert_eq!(got, Screen::default());
    }
}
#[test]
fn compressed_packet_and_decode_limit() {
    let mut enc = Encoder::default();
    let f = frame(1, &[(1, &"abc123".repeat(50))]);
    enc.commit(f.clone()).unwrap();
    let raw = enc.encode(0);
    let compressed = pack(&raw).unwrap();
    assert!(compressed.len() < raw.len() / 2);
    let mut got = Screen::default();
    got.apply(&compressed).unwrap();
    assert_eq!(got, f);
    let mut bomb = vec![0x32];
    bomb.extend(zstd::bulk::compress(&vec![0; LIMIT + 1], 1).unwrap());
    assert!(got.apply(&bomb).is_err());
    assert_eq!(got, f);
}

#[test]
fn dirty_reuse_matches_full_ghostty_replay() {
    let mut v = Vt::new(36, 6).unwrap();
    let mut history = Vec::new();
    let mut prev: Option<Screen> = None;
    let mut shared = false;
    for (i, data) in [
        "top\r\nline",
        "!",
        "\x1b[4;3H值",
        "\x1b[2;1H\x1b[31mred",
        "\x1b[?1049hAlternate",
        "\x1b[?1049l",
        "\x1b[H\x1b[2J",
        "\r\nA\r\nB\r\nC\r\nD\r\nE\r\nF",
        "\x1b[1;1Hq",
        "\x1b[?25l",
    ]
    .iter()
    .enumerate()
    {
        let n = i as u64 + 1;
        history.extend_from_slice(data.as_bytes());
        let got = v.feed(n, data.as_bytes()).unwrap();
        let reference = Vt::new(36, 6).unwrap().feed(n, &history).unwrap();
        assert_eq!(got.cursor, reference.cursor);
        for (r, expected) in got.rows.iter().zip(reference.rows) {
            assert_eq!(r.cells, expected.cells, "frame {n}");
        }
        if let Some(last) = prev {
            shared |= got.rows[0].cells.as_ptr() == last.rows[0].cells.as_ptr();
        }
        prev = Some(got);
    }
    assert!(shared, "unchanged rows should share storage");
}

#[test]
fn printable_inline_before_cursor_is_absolute() {
    let mut enc = Encoder::default();
    let mut base = frame(1, &[(1, "abcdef")]);
    enc.commit(base.clone()).unwrap();
    let mut target = frame(2, &[(1, "abcdQf")]);
    target.cursor = (5, 0, true);
    enc.commit(target.clone()).unwrap();
    let d = enc.encode(1);
    assert_eq!(d.len(), 8);
    base.apply(&d).unwrap();
    assert_eq!(base, target);
}

#[test]
fn preserve_colored_curly_underline() {
    let s = Vt::new(12, 2)
        .unwrap()
        .feed(1, b"\x1b[4:3;58:2::12:45:78mHi!")
        .unwrap();
    assert_eq!(s.rows[0].cells[0].line_color, Some([12, 45, 78]));
    assert_eq!(s.rows[0].cells[0].style >> 58, 3);
    let mut enc = Encoder::default();
    enc.commit(s.clone()).unwrap();
    let mut got = Screen::default();
    got.apply(&enc.encode(0)).unwrap();
    assert_eq!(got, s);
}

#[test]
fn cached_snapshot_and_consecutive_echo() {
    let mut e = Encoder::default();
    let mut first = frame(1, &[(1, "    ")]);
    e.commit(first.clone()).unwrap();
    let mut second = frame(2, &[(1, "x   ")]);
    second.cursor.0 = 1;
    e.commit(second.clone()).unwrap();
    let delta = e.compact(1);
    assert_eq!(delta, [0x80 | b'x', 2]);
    assert_eq!(header(&delta).unwrap(), (2, 1));
    assert!(Screen::default().apply(&delta).is_err());
    assert!(first.apply(&delta).unwrap());
    assert_eq!(first, second);
    assert!(!first.apply(&delta).unwrap());
    let mut local = Screen::default();
    assert!(local.apply_local(&second.snapshot().unwrap()).unwrap());
    assert_eq!(local, second);
    let mut third = frame(3, &[(1, "x y ")]);
    third.cursor.0 = 3;
    e.commit(third.clone()).unwrap();
    assert_eq!(e.compact(2), e.encode(2)); // cursor jumped
    assert_eq!(e.compact(1), e.encode(1)); // gap
    for bad in [&[0xa0, 0][..], &[0xff, 3], &[0xe1, 3, 1], &[0xf0, 4]] {
        assert!(first.apply(bad).is_err());
        assert_eq!(first, second);
    }
    let mut restored = Screen::default();
    assert!(restored.apply(&third.snapshot().unwrap()).unwrap());
    assert_eq!(restored, third);
}

#[test]
fn large_cache_is_local_only() {
    let mut screen = Screen {
        n: 777,
        ..Screen::default()
    };
    let cells: std::sync::Arc<[Cell]> = (0..512)
        .map(|i| {
            let mut cell = Cell::from(if i % 2 == 0 { b'a' } else { b'b' });
            cell.text.push_str(&"\u{0301}".repeat(20));
            cell
        })
        .collect();
    for id in 1..=256 {
        screen.rows.push(Row {
            id,
            cells: cells.clone(),
        });
    }
    let wire = screen.snapshot().unwrap();
    assert!(wire.len() > LIMIT);
    let mut local = Screen::default();
    assert!(local.apply(&wire).is_err());
    assert!(local.apply_local(&wire).unwrap());
    assert_eq!(local, screen);
}

#[test]
fn lossless_motion_across_repaint_and_dropped_frames() {
    let mut vt = Vt::new(32, 10).unwrap();
    let mut enc = Encoder::default();
    let mut states = vec![Screen::default()];
    for n in 1..=6 {
        let bytes = (0..10)
            .map(|i| format!("\x1b[{};1Hline {:03}  内容\x1b[K", i + 1, i + n))
            .collect::<String>();
        let mut current = vt.feed(n, bytes.as_bytes()).unwrap();
        let raw = current.clone();
        let moved = vt.motion(&mut current, enc.screen());
        if n > 1 {
            assert_eq!(moved, 9);
            assert_eq!(current.rows[0].id, enc.screen().rows[1].id);
            assert!(current.rows[9].id > enc.screen().rows[9].id);
        }
        for (a, b) in current.rows.iter().zip(raw.rows.iter()) {
            assert_eq!(a.cells, b.cells);
        }
        enc.commit(current.clone()).unwrap();
        for base in 0..n {
            let bytes = enc.compact(base);
            for i in base..n {
                let mut recv = states[i as usize].clone();
                assert!(recv.apply(&bytes).unwrap());
                assert_eq!(recv, current);
            }
        }
        states.push(current);
    }
    let after = vt.feed(7, b"").unwrap();
    assert_eq!(after.rows, enc.screen().rows);
}

#[test]
fn cached_validity_is_bound_to_cells_not_row_id() {
    let mut enc = Encoder::default();
    let first = frame(1, &[(1, "abc"), (2, "def"), (3, "ghi")]);
    enc.commit(first.clone()).unwrap();
    let mut next = first.clone();
    next.n = 2;
    next.rows.rotate_left(1);
    for bad in 0..4 {
        let mut invalid = next.clone();
        match bad {
            0 => std::sync::Arc::make_mut(&mut invalid.rows[1].cells)[2].width = 2,
            1 => std::sync::Arc::make_mut(&mut invalid.rows[2].cells)[1].text = "\x1b".into(),
            2 => invalid.rows[1].id = invalid.rows[0].id,
            _ => invalid.cursor.0 = 3,
        }
        assert!(enc.commit(invalid).is_err());
        assert_eq!(enc.screen(), &first);
    }
    enc.commit(next.clone()).unwrap();
    let mut client = first;
    client.apply(&enc.encode(1)).unwrap();
    assert_eq!(client, next);
}

#[test]
#[ignore = "time a single modified row, with immutable unchanged rows"]
fn single_row_commit_cost() {
    use std::time::Instant;
    for (w, h) in [(96, 24), (240, 80), (512, 256)] {
        let text = "a".repeat(w);
        let rows: Vec<_> = (1..=h).map(|id| (id, text.as_str())).collect();
        let mut enc = Encoder::default();
        enc.commit(frame(1, &rows)).unwrap();
        let mut times = Vec::new();
        for k in 2..=202 {
            let mut s = enc.screen().clone();
            s.n = k;
            std::sync::Arc::make_mut(&mut s.rows[0].cells)[0] = Cell::from(b'a' + (k % 2) as u8);
            let t = Instant::now();
            let old = enc.replace(s).unwrap();
            times.push(t.elapsed().as_nanos());
            std::hint::black_box(old);
        }
        times.sort_unstable();
        println!("commit {w}x{h} p50_ns={} p95_ns={}", times[100], times[190]);
    }
}
