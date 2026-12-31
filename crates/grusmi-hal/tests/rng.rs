use grusmi_hal::Rng;

#[test]
fn same_seed_gives_the_same_sequence() {
    let mut first = Rng::new(7);
    let mut second = Rng::new(7);
    let a: Vec<u64> = (0..5).map(|_| first.next_u64()).collect();
    let b: Vec<u64> = (0..5).map(|_| second.next_u64()).collect();
    assert_eq!(a, b);
}

#[test]
fn derived_streams_are_stable_and_independent() {
    assert_eq!(
        Rng::derive(1, &[3, 0]).next_u64(),
        Rng::derive(1, &[3, 0]).next_u64()
    );
    assert_ne!(
        Rng::derive(1, &[3, 0]).next_u64(),
        Rng::derive(1, &[3, 1]).next_u64()
    );
    assert_ne!(
        Rng::derive(1, &[3, 0]).next_u64(),
        Rng::derive(2, &[3, 0]).next_u64()
    );
}

#[test]
fn ranges_stay_inside_their_bounds() {
    let mut rng = Rng::new(1);
    for _ in 0..1_000 {
        assert!((5..=9).contains(&rng.range(5, 9)));
    }
    assert_eq!(rng.range(4, 4), 4);
    let _ = rng.range(0, u64::MAX);
}

#[test]
fn chance_respects_its_extremes() {
    let mut rng = Rng::new(2);
    assert!((0..100).all(|_| !rng.chance(0.0)));
    assert!((0..100).all(|_| rng.chance(1.0)));
}

#[test]
fn exponential_mean_matches_the_rate() {
    let mut rng = Rng::new(3);
    let samples = 20_000;
    let mean = (0..samples).map(|_| rng.exponential(2.0)).sum::<f64>() / f64::from(samples);
    assert!((mean - 0.5).abs() < 0.02, "{mean}");
}

#[test]
fn lognormal_matches_its_median_and_p90() {
    let mut rng = Rng::new(4);
    let mut samples: Vec<f64> = (0..20_000).map(|_| rng.lognormal(240.0, 720.0)).collect();
    samples.sort_by(f64::total_cmp);
    let median = samples[10_000];
    let p90 = samples[18_000];
    assert!((median / 240.0 - 1.0).abs() < 0.05, "{median}");
    assert!((p90 / 720.0 - 1.0).abs() < 0.07, "{p90}");
}
