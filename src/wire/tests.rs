use super::*;

fn sample(n: usize, kind: usize) -> Vec<Cell> {
    (0..n)
        .map(|i| {
            let mut c = Cell::from(b'A' + (i % 26) as u8);
            match kind {
                0 => c = Cell::default(),
                1 => (),
                2 => {
                    c.style = ((i / 7) as u64 % 3) << 50;
                    if i % 13 == 1 {
                        c.line_color = Some([31, 45, 215]);
                    }
                    if i % 13 == 5 && i + 1 < n {
                        c.text = "界".into();
                        c.width = 2;
                    }
                    if i % 13 == 6 {
                        c.text.clear();
                        c.width = 0;
                    }
                    if i % 17 == 0 && c.width == 1 {
                        c.text = "e\u{301}".into();
                    }
                }
                4 => {
                    c.line_color = Some([255, 200, 255]);
                }
                _ => {
                    if i % 151 < 134 {
                        c = Cell::from(b'z');
                    }
                    if i % 309 < 212 {
                        c.style = 1 << 53;
                    }
                }
            }
            c
        })
        .collect()
}

#[test]
fn same_bytes_as_all_intervals() {
    let mut seed = 0x51f17u32;
    for n in [
        1, 2, 3, 4, 5, 8, 16, 20, 21, 22, 48, 96, 126, 127, 128, 129, 130, 254, 255, 256, 257, 512,
    ] {
        for kind in 0..5 {
            let cells = sample(n, kind);
            for case in 0..24 {
                let dirty: Vec<_> = (0..n)
                    .map(|i| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        match case {
                            0 => false,
                            1 => true,
                            2 => i == n / 2,
                            3 => i == 0 || i + 1 == n,
                            4 => i % 127 == 0,
                            5 => i % 20 == 0,
                            6 => i % 19 == 0,
                            7 => i % 21 == 0,
                            _ => (seed >> 24) < (case * 11),
                        }
                    })
                    .collect();
                let cursor = match case % 4 {
                    0 => None,
                    1 => Some(n - 1),
                    2 => Some(n / 2),
                    _ => Some(0),
                };
                let offset = [0, 120, 127, 128, 16375, 65536][case as usize % 6];
                let (mut expected, mut got) = (vec![9], vec![9]);
                exhaustive(&mut expected, offset, &cells, &dirty, cursor);
                spans(&mut got, offset, &cells, &dirty, cursor);
                assert_eq!(got, expected, "n={n} kind={kind} case={case}");
            }
        }
    }
}

#[test]
#[ignore = "microbenchmark, run in release mode with --ignored --nocapture"]
fn row_cost() {
    use std::{hint::black_box, time::Instant};
    type Planner = fn(&mut Vec<u8>, usize, &[Cell], &[bool], Option<usize>);
    for (name, n, kind, stride) in [
        ("single", 96, 1, 0),
        ("pair", 96, 1, 95),
        ("sparse", 96, 1, 19),
        ("ascii", 96, 1, 1),
        ("styled", 96, 2, 1),
        ("fill", 512, 0, 1),
        ("ascii", 512, 1, 1),
        ("mixed", 512, 3, 1),
        ("styled", 512, 2, 1),
        ("sparse", 512, 2, 97),
    ] {
        let cells = sample(n, kind);
        let dirty: Vec<_> = (0..n)
            .map(|i| {
                if stride == 0 {
                    i == n / 2
                } else {
                    i % stride == 0
                }
            })
            .collect();
        let mut buf = Vec::with_capacity(n * 16);
        let mut measure = |run: Planner| {
            let mut rounds = [0; 5];
            for elapsed in &mut rounds {
                let mut iters = 0;
                let start = Instant::now();
                loop {
                    buf.clear();
                    run(black_box(&mut buf), 124, &cells, &dirty, Some(n / 2));
                    black_box(&buf);
                    iters += 1;
                    if iters % 8 == 0 && start.elapsed().as_millis() >= 20 {
                        break;
                    }
                }
                *elapsed = start.elapsed().as_nanos() / iters;
            }
            rounds.sort();
            rounds[2]
        };
        let old = measure(exhaustive);
        let new = measure(spans);
        println!(
            "row {name} {n} old_ns={old} new_ns={new} bytes={}",
            buf.len()
        );
    }
}

// Original all-interval implementation retained as a test oracle.
fn exhaustive(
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
    // dp[i] stores (bytes to finish, opcode, next column). Intervals may
    // bridge clean cells when writing them costs less than a second header.
    let mut dp = vec![(0, 0, 0); stop + 1];
    for i in (start..stop).rev() {
        if !dirty[i] {
            dp[i] = (dp[i + 1].0, 0, i + 1);
            continue;
        }
        let first = &cells[i];
        let mut ascii = true;
        let mut same = true;
        let mut raw = 0;
        let mut best = (usize::MAX, 0, 0);
        if Some(i) == before_cursor
            && first.wire_style() == 0
            && first.width == 1
            && first.text.len() == 1
            && first.text.is_ascii()
        {
            best = (1 + dp[i + 1].0, first.text.as_bytes()[0], i + 1);
        }
        let head = 1 + size((offset + i) as u64);
        let single = cell_size(first);
        for j in i..stop {
            let c = &cells[j];
            raw += cell_size(c);
            same &= first == c;
            ascii &= c.style == first.style
                && c.line_color == first.line_color
                && c.width == 1
                && c.text.len() == 1
                && c.text.is_ascii();
            if !dirty[j] {
                continue;
            }
            let len = j + 1 - i;
            let mut choice = (raw, RAW);
            if same {
                choice = choice.min((single, FILL))
            }
            if ascii {
                choice = choice.min((style_size(first) + len, ASCII))
            }
            let cost = head + size(len as u64) + choice.0 + dp[j + 1].0;
            best = best.min((cost, choice.1, j + 1));
        }
        dp[i] = best;
    }
    write_path(out, offset, cells, &dp, start, stop);
}

#[test]
fn mixed_runs_and_cursor_ties() {
    let mut seed = 342452017u32;
    let mut draw = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 12) as usize
    };
    let mut palette = vec![Cell::default(), Cell::from(b'A'), Cell::from(b'B')];
    palette.push(Cell {
        text: "á".into(),
        width: 1,
        style: 1 << 50,
        line_color: None,
    });
    palette.push(Cell {
        text: "x".into(),
        width: 1,
        style: 1 << 55,
        line_color: Some([1, 2, 3]),
    });
    for k in 0..4096 {
        let n = if k % 32 == 0 {
            128 + draw() % 385
        } else {
            1 + draw() % 80
        };
        let mut cells = Vec::new();
        while cells.len() < n {
            cells.extend(std::iter::repeat_n(
                palette[draw() % palette.len()].clone(),
                1 + draw() % 15,
            ));
        }
        cells.truncate(n);
        let threshold = draw() % 100;
        let dirty: Vec<_> = (0..n).map(|_| draw() % 100 <= threshold).collect();
        let cursor = Some(draw() % n);
        let offset = draw() % (512 * 256 - n);
        let (mut expected, mut got) = (vec![], vec![]);
        exhaustive(&mut expected, offset, &cells, &dirty, cursor);
        spans(&mut got, offset, &cells, &dirty, cursor);
        assert_eq!(got, expected, "case {k} len={n}");
    }
}
