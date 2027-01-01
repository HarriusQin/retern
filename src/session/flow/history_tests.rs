use super::tests::{grid, packet};
use super::*;

fn cycle(e: &mut Encoder, frame: usize, period: usize) -> Screen {
    let mut new = e.screen().clone();
    new.n += 1;
    let marker = b"|/-\\:])%&#!?@*+="[frame % period];
    let row = Arc::make_mut(&mut new.rows[2].cells);
    for (i, c) in row[..48].iter_mut().enumerate() {
        *c = retern::Cell::from(32 + ((marker as usize * (i + 3) + i * i) % 95) as u8);
    }
    e.replace(new).unwrap()
}
fn peers() -> (Encoder, Screen, Tx, Rx) {
    let e = grid();
    let view = e.screen().clone();
    let mut tx = Tx::new(1);
    let mut rx = Rx::default();
    tx.enable_cost();
    tx.enable_history();
    rx.enable_history();
    (e, view, tx, rx)
}
fn play(count: usize, period: usize, v4: bool) -> (usize, usize, u128) {
    let (mut e, mut view, mut tx, mut rx) = peers();
    if !v4 {
        tx = Tx::new(1);
        tx.enable_cost();
        rx = Rx::default();
    }
    let (mut bytes, mut references, mut ns) = (0, 0, 0);
    for i in 0..count {
        let old = cycle(&mut e, i, period);
        let start = std::time::Instant::now();
        let f = tx.publish(&e, Some(&old), 1200).unwrap();
        ns += start.elapsed().as_nanos();
        references += usize::from(retern::template::is_history(&f.plan.body));
        let data = packet(f);
        bytes += data.len();
        assert!(matches!(
            rx.apply(&mut view, data).unwrap(),
            Action::Display(..)
        ));
        assert_eq!(&view, e.screen());
        tx.ack(view.n, Duration::ZERO).unwrap();
    }
    assert_eq!(tx.receipt(), rx.receipt());
    (bytes, references, ns)
}
#[test]
fn alternating_updates_and_long_periods_are_lossless() {
    for period in [2, 12] {
        let ordinary = play(72, period, false);
        let new = play(72, period, true);
        assert_eq!(ordinary.1, 0);
        assert!(new.1 > 48, "period {period}, {new:?}");
        if period > 8 {
            assert!(new.0 * 2 < ordinary.0, "{new:?} vs {ordinary:?}");
        }
    }
}
#[test]
fn history_guard_miss_expiry_and_repair_never_publish_a_guess() {
    for fault in 0..3 {
        let (mut e, mut view, mut tx, mut rx) = peers();
        for i in 0..12 {
            let old = cycle(&mut e, i, 12);
            rx.apply(&mut view, packet(tx.publish(&e, Some(&old), 1200).unwrap()))
                .unwrap();
            tx.ack(view.n, Duration::ZERO).unwrap();
        }
        let old = cycle(&mut e, 12, 12);
        let f = tx.publish(&e, Some(&old), 1200).unwrap();
        assert!(retern::template::is_history(&f.plan.body));
        let mut p = packet(f);
        assert!(Rx::default().apply(&mut view, p.clone()).is_err());
        match fault {
            0 => *p.last_mut().unwrap() ^= 1,
            1 => rx.reset(),
            _ => rx
                .history
                .as_mut()
                .unwrap()
                .expire(Instant::now() + Duration::from_secs(31)),
        }
        let n = e.screen().n;
        assert!(matches!(rx.apply(&mut view,p.clone()).unwrap(),Action::Reject(k) if k==n));
        assert_eq!(old, view);
        assert!(matches!(rx.apply(&mut view, p).unwrap(), Action::Skip));
        let fix = tx.reject(n, &e).unwrap().unwrap();
        assert!(fix.plan.snapshot && fix.plan.strong());
        rx.apply(&mut view, packet(fix)).unwrap();
        tx.ack(view.n, Duration::ZERO).unwrap();
        assert_eq!(&view, e.screen());
        assert_eq!(tx.receipt(), rx.receipt());
    }
}
#[test]
fn dropped_history_datagram_is_repaired_without_dependencies() {
    let (mut e, mut view, mut tx, mut rx) = peers();
    for i in 0..12 {
        let old = cycle(&mut e, i, 12);
        rx.apply(&mut view, packet(tx.publish(&e, Some(&old), 1200).unwrap()))
            .unwrap();
        tx.ack(view.n, Duration::ZERO).unwrap();
    }
    let old = cycle(&mut e, 12, 12);
    let lost = tx.publish(&e, Some(&old), 1200).unwrap();
    assert!(retern::template::is_history(&lost.plan.body));
    let fix = tx.repair(&e, false).unwrap();
    assert_eq!(fix.plan.delivery, sender::Delivery::Reliable);
    rx.apply(&mut view, packet(fix)).unwrap();
    assert!(matches!(
        rx.apply(&mut view, packet(lost)).unwrap(),
        Action::Skip
    ));
    assert_eq!(&view, e.screen());
    tx.ack(view.n, Duration::ZERO).unwrap();
    assert_eq!(tx.receipt(), rx.receipt());
}
#[test]
#[ignore = "release microbenchmark, application payload only"]
fn history_fixture() {
    for period in [2, 12] {
        for v4 in [false, true] {
            let count = 2048;
            let (bytes, refs, ns) = play(count, period, v4);
            println!(
                "period={period} v4={v4} updates={count} bytes={bytes} references={refs} publish_ns={}",
                ns / count as u128
            );
        }
    }
}

#[test]
fn interval_references_survive_skipped_publications_and_reordering() {
    let (mut e, mut view, mut tx, mut rx) = peers();
    let mut reused = 0;
    for i in (0..96).step_by(2) {
        let old = cycle(&mut e, i, 12);
        let first = tx.publish(&e, Some(&old), 1200).unwrap();
        let old = cycle(&mut e, i + 1, 12);
        let second = tx.publish(&e, Some(&old), 1200).unwrap();
        reused += usize::from(retern::template::is_history(&second.plan.body));
        assert!(matches!(
            rx.apply(&mut view, packet(second)).unwrap(),
            Action::Display(..)
        ));
        assert!(matches!(
            rx.apply(&mut view, packet(first)).unwrap(),
            Action::Skip
        ));
        tx.ack(view.n, Duration::ZERO).unwrap();
        assert_eq!(&view, e.screen());
    }
    assert!(reused >= 36);
    assert_eq!(tx.receipt(), rx.receipt());
}
#[test]
fn history_has_no_implicit_ack_or_slot_alias() {
    let now = Instant::now();
    let mut cache = history::History::new(true);
    let mut e = grid();
    cycle(&mut e, 0, 12);
    let raw = e.encode(1);
    cache.remember(&raw, now).unwrap();
    assert!(cache.get(2).is_none());
    cache.ack(3);
    assert!(cache.get(2).is_none());
    cache.ack(2);
    assert!(cache.get(2).is_some());
    let deadline = cache.deadline().unwrap();
    cache.expire(deadline);
    assert!(cache.get(2).is_none());
    for i in 0..=128 {
        let old = cycle(&mut e, i, 12);
        cache.remember(&e.encode(old.n), now).unwrap();
        cache.ack(e.screen().n);
    }
    assert!(cache.get(3).is_none());
    assert!(cache.get(131).is_some());
    assert!(cache.deadline().is_some());
    cache.expire(now + Duration::from_secs(31));
    assert!(cache.deadline().is_none());
}
#[test]
fn long_shared_line_with_variable_middle_retains_exact_literals() {
    let (mut e, mut view, mut tx, mut rx) = peers();
    let mut refs = 0;
    for i in 0..48 {
        let mut next = e.screen().clone();
        next.n += 1;
        let cells = Arc::make_mut(&mut next.rows[3].cells);
        if i % 2 == 0 {
            for (j, c) in cells[..88].iter_mut().enumerate() {
                let ch = if (25..36).contains(&j) {
                    (i * 31 + j * 17 + i * j) % 89
                } else {
                    (j * 7 + j * j) % 89
                };
                *c = retern::Cell::from(35 + ch as u8);
            }
        } else {
            cells.fill(retern::Cell::default());
        }
        let old = e.replace(next).unwrap();
        let f = tx.publish(&e, Some(&old), 1200).unwrap();
        if i % 2 == 0 {
            refs += usize::from(retern::template::is_history(&f.plan.body));
        }
        rx.apply(&mut view, packet(f)).unwrap();
        tx.ack(view.n, Duration::ZERO).unwrap();
        assert_eq!(&view, e.screen());
    }
    assert!(refs > 15);
}
