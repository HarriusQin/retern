use super::*;

fn sequence(gaps: &[u64], rtt: u64) -> Vec<u64> {
    let mut p = Policy::default();
    let mut now = 0;
    assert_eq!(p.observe_path(now, rtt, rtt, 0, true), 40);
    gaps.iter()
        .map(|gap| {
            now += gap;
            p.observe_path(now, rtt, rtt, 0, true)
        })
        .collect()
}

#[test]
fn pays_for_likely_merges_even_with_a_bimodal_cadence() {
    // At 55 ms RTT, both modes fit at 125, only one fits at 70.
    let d = sequence(&[118, 165, 118, 165, 118, 165, 118, 165], 55);
    assert_eq!(&d[..2], &[40, 40]);
    assert_eq!(d[7], 125);
}

#[test]
fn does_not_buy_a_long_wait_for_a_rare_merge() {
    // Same two intervals, very different empirical weights.
    let d = sequence(&[165, 118, 118, 118, 118, 118, 118, 118], 55);
    assert_eq!(d[7], 70);
    let d = sequence(&[165, 80, 80, 80, 80, 80, 80, 80], 55);
    assert_eq!(d[7], 40);
}

#[test]
fn fast_or_unreachable_piggybacks_use_the_normal_transport() {
    for (gap, rtt) in [(75, 55), (160, 135), (270, 55), (155, 7)] {
        assert_eq!(sequence(&[gap; 12], rtt), [40; 12]);
    }
}

#[test]
fn risky_paths_pay_more_for_identical_future_intervals_even_after_cooldown() {
    let mut p = Policy::default();
    for i in 0..6 {
        p.observe_path(i * 160, 55, 55, 0, true);
    }
    assert_eq!(p.observe_path(960, 55, 55, 0, true), 125);
    assert_eq!(p.observe_path(1120, 55, 55, 1, true), 40);
    assert_eq!(p.observe_path(1500, 55, 55, 1, true), 40);
    // A burst of trouble raises the predicted loss penalty beyond the hold.
    assert_eq!(p.observe_path(1800, 55, 55, 2, true), 40);
    for i in 0..6 {
        assert_eq!(p.observe_path(4000 + i * 160, 55, 55, 2, true), 40);
    }
    // Positive evidence eventually brings it back down.
    let mut decision = 40;
    for i in 6..64 {
        decision = p.observe_path(4000 + i * 160, 55, 55, 2, true);
    }
    assert_eq!(decision, 125);
}

#[test]
fn silence_unmatched_input_and_path_steps_require_fresh_samples() {
    for (gap, echo, rtt) in [(2000, true, 55), (160, false, 55), (160, true, 90)] {
        let mut p = Policy::default();
        for i in 0..6 {
            p.observe_path(160 * i, 55, 55, 0, true);
        }
        for i in 0..3 {
            assert_eq!(
                p.observe_path(800 + gap + 160 * i, rtt, rtt, 0, echo || i != 0),
                40
            );
        }
    }
}
