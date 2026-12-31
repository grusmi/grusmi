use std::time::Duration;

use grusmi_driver::restarts::{Next, Window};
use tokio::time::Instant;

const MINUTE: Duration = Duration::from_secs(60);

fn millis(count: u64) -> Duration {
    Duration::from_millis(count)
}

#[test]
fn the_wait_doubles_up_to_the_cap() {
    let start = Instant::now();
    let mut window = Window::new(20, 100 * MINUTE, millis(500), Duration::from_secs(30));
    assert_eq!(window.next(start), Next::Now);
    let mut now = start;
    for wait in [500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000] {
        assert_eq!(window.next(now), Next::After(millis(wait)));
        assert_eq!(window.next(now + millis(wait - 1)), Next::After(millis(1)));
        now += millis(wait);
        assert_eq!(window.next(now), Next::Now, "{wait}");
    }
}

#[test]
fn a_driver_that_lived_long_enough_starts_at_once() {
    let start = Instant::now();
    let mut window = Window::default();
    assert_eq!(window.next(start), Next::Now);
    assert_eq!(window.next(start + MINUTE), Next::Now);
}

#[test]
fn the_sixth_start_in_the_window_is_refused_until_the_first_one_is_old() {
    let start = Instant::now();
    let mut window = Window::default();
    for index in 0..5 {
        let now = start + index * MINUTE;
        assert_eq!(window.exhausted(now), None);
        assert_eq!(window.next(now), Next::Now);
    }
    let until = start + 10 * MINUTE;
    let last = until - millis(1);
    assert_eq!(window.exhausted(last), Some(until));
    assert_eq!(window.next(last), Next::Exhausted { until });
    assert_eq!(window.exhausted(until), None);
    assert_eq!(window.next(until), Next::Now);
    assert_eq!(
        window.next(until),
        Next::Exhausted {
            until: until + MINUTE
        }
    );
}

#[test]
fn a_window_that_never_ends_does_not_overflow() {
    let start = Instant::now();
    let mut window = Window::new(200, 100_000 * MINUTE, millis(500), Duration::from_secs(30));
    for index in 0..100 {
        assert_eq!(window.next(start + index * MINUTE), Next::Now);
    }
}

#[test]
fn a_window_without_starts_never_starts_anything() {
    let start = Instant::now();
    let mut window = Window::new(0, 10 * MINUTE, millis(500), Duration::from_secs(30));
    for now in [start, start + MINUTE] {
        let until = now + 10 * MINUTE;
        assert_eq!(window.exhausted(now), Some(until));
        assert_eq!(window.next(now), Next::Exhausted { until });
    }
}
