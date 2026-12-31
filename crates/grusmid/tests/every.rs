use grusmid::Every;
use jiff::Timestamp;
use jiff::tz::{TimeZone, offset};

fn new_york() -> TimeZone {
    TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap()
}

fn cairo_with_a_change_at_midnight() -> TimeZone {
    TimeZone::posix("EET-2EEST,M4.5.5/0,M10.5.4/24").unwrap()
}

fn lord_howe() -> TimeZone {
    TimeZone::posix("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0").unwrap()
}

fn lima() -> TimeZone {
    TimeZone::fixed(offset(-5))
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn runs(every: &str, after: &str, zone: &TimeZone, count: usize) -> Vec<Timestamp> {
    let every = Every::parse(every).unwrap();
    let mut last = at(after);
    (0..count)
        .map(|_| {
            last = every.next(last, zone);
            last
        })
        .collect()
}

fn instants(texts: &[&str]) -> Vec<Timestamp> {
    texts.iter().map(|text| at(text)).collect()
}

#[test]
fn every_form_is_read_and_written_back() {
    for text in [
        "1 minute",
        "15 minutes",
        "1 hour",
        "2 hours",
        "hour :00",
        "hour :30",
        "day 06:00",
        "day 23:59",
        "weekday 06:00",
        "monday 06:00",
        "sunday 00:00",
        "month 1 06:00",
        "month 31 06:00",
    ] {
        assert_eq!(Every::parse(text).unwrap().to_string(), text);
    }
}

#[test]
fn case_spaces_and_plurals_do_not_matter() {
    for (given, read) in [
        ("  15   Minutes ", "15 minutes"),
        ("1 minutes", "1 minute"),
        ("2 hour", "2 hours"),
        ("Monday 06:00", "monday 06:00"),
        ("month 01 06:00", "month 1 06:00"),
    ] {
        assert_eq!(Every::parse(given).unwrap().to_string(), read);
    }
}

#[test]
fn anything_else_is_refused_with_the_forms_that_exist() {
    for text in [
        "",
        "0 minutes",
        "0 hours",
        "-5 minutes",
        "30 seconds",
        "1.5 hours",
        "minutes",
        "99999999999 minutes",
        "hour",
        "hour 30",
        "hour :60",
        "hour :5",
        "day",
        "day 24:00",
        "day 6:00",
        "day 06:60",
        "day 06:00:00",
        "day +6:00",
        "day 06:00 utc",
        "someday 06:00",
        "month 06:00",
        "month 0 06:00",
        "month 32 06:00",
        "0 6 * * *",
    ] {
        let error = Every::parse(text).unwrap_err();
        assert!(error.contains(&format!("`{text}`")), "{error}");
        for form in ["15 minutes", "hour :30", "weekday 06:00", "month 1 06:00"] {
            assert!(error.contains(form), "{error}");
        }
    }
}

#[test]
fn an_interval_counts_from_the_last_instant() {
    assert_eq!(
        runs("15 minutes", "2026-12-29T10:07:03Z", &lima(), 2),
        instants(&["2026-12-29T10:22:03Z", "2026-12-29T10:37:03Z"])
    );
    assert_eq!(
        runs("2 hours", "2026-03-08T06:30:00Z", &new_york(), 1),
        instants(&["2026-03-08T08:30:00Z"])
    );
}

#[test]
fn a_time_of_the_day_is_strictly_after_the_last_instant() {
    assert_eq!(
        runs("day 06:00", "2026-12-29T10:59:59Z", &lima(), 3),
        instants(&[
            "2026-12-29T11:00:00Z",
            "2026-12-30T11:00:00Z",
            "2026-12-31T11:00:00Z"
        ])
    );
}

#[test]
fn an_hourly_time_uses_the_minute_of_the_zone() {
    let kolkata = TimeZone::posix("IST-5:30").unwrap();
    assert_eq!(
        runs("hour :30", "2026-12-29T10:00:00Z", &kolkata, 2),
        instants(&["2026-12-29T11:00:00Z", "2026-12-29T12:00:00Z"])
    );
    assert_eq!(
        runs("hour :30", "2026-12-29T10:29:59.5Z", &lima(), 2),
        instants(&["2026-12-29T10:30:00Z", "2026-12-29T11:30:00Z"])
    );
}

#[test]
fn a_weekday_skips_the_weekend_and_a_named_day_comes_weekly() {
    assert_eq!(
        runs("weekday 06:00", "2026-12-31T12:00:00Z", &lima(), 2),
        instants(&["2027-01-01T11:00:00Z", "2027-01-04T11:00:00Z"])
    );
    assert_eq!(
        runs("monday 06:00", "2026-12-29T12:00:00Z", &lima(), 2),
        instants(&["2027-01-04T11:00:00Z", "2027-01-11T11:00:00Z"])
    );
}

#[test]
fn the_year_ends_in_the_zone_and_not_in_utc() {
    assert_eq!(
        runs("month 1 00:00", "2026-12-31T23:00:00Z", &lima(), 2),
        instants(&["2027-01-01T05:00:00Z", "2027-02-01T05:00:00Z"])
    );
    assert_eq!(
        runs("month 31 23:30", "2026-12-31T23:00:00Z", &lima(), 2),
        instants(&["2027-01-01T04:30:00Z", "2027-02-01T04:30:00Z"])
    );
}

#[test]
fn a_day_a_month_does_not_have_is_omitted() {
    assert_eq!(
        runs("month 31 06:00", "2027-01-31T12:00:00Z", &lima(), 3),
        instants(&[
            "2027-03-31T11:00:00Z",
            "2027-05-31T11:00:00Z",
            "2027-07-31T11:00:00Z"
        ])
    );
}

#[test]
fn the_29th_of_february_exists_only_in_a_leap_year() {
    assert_eq!(
        runs("month 29 06:00", "2027-01-29T12:00:00Z", &lima(), 1),
        instants(&["2027-03-29T11:00:00Z"])
    );
    assert_eq!(
        runs("month 29 06:00", "2028-01-29T12:00:00Z", &lima(), 2),
        instants(&["2028-02-29T11:00:00Z", "2028-03-29T11:00:00Z"])
    );
    assert_eq!(
        runs("day 06:00", "2028-02-28T12:00:00Z", &lima(), 2),
        instants(&["2028-02-29T11:00:00Z", "2028-03-01T11:00:00Z"])
    );
}

#[test]
fn the_months_that_will_be_omitted_are_told() {
    let omits = |text: &str| Every::parse(text).unwrap().omits();
    assert_eq!(omits("month 28 06:00"), None);
    assert_eq!(omits("day 06:00"), None);
    assert_eq!(
        omits("month 29 06:00").unwrap(),
        "it does not run in February outside leap years"
    );
    assert_eq!(
        omits("month 30 06:00").unwrap(),
        "it does not run in February"
    );
    assert_eq!(
        omits("month 31 06:00").unwrap(),
        "it does not run in the months without a day 31"
    );
}

#[test]
fn a_time_that_does_not_exist_runs_at_the_next_valid_instant() {
    assert_eq!(
        runs("day 02:30", "2026-03-07T12:00:00Z", &new_york(), 2),
        instants(&["2026-03-08T07:00:00Z", "2026-03-09T06:30:00Z"])
    );
    assert_eq!(
        runs("day 02:00", "2026-03-07T12:00:00Z", &new_york(), 2),
        instants(&["2026-03-08T07:00:00Z", "2026-03-09T06:00:00Z"])
    );
    assert_eq!(
        runs("day 03:00", "2026-03-07T12:00:00Z", &new_york(), 1),
        instants(&["2026-03-08T07:00:00Z"])
    );
}

#[test]
fn a_midnight_that_does_not_exist_runs_on_the_same_day() {
    assert_eq!(
        runs(
            "day 00:00",
            "2026-04-23T12:00:00Z",
            &cairo_with_a_change_at_midnight(),
            2
        ),
        instants(&["2026-04-23T22:00:00Z", "2026-04-24T21:00:00Z"])
    );
}

#[test]
fn a_time_that_repeats_runs_once() {
    assert_eq!(
        runs("day 01:30", "2026-10-31T12:00:00Z", &new_york(), 2),
        instants(&["2026-11-01T05:30:00Z", "2026-11-02T06:30:00Z"])
    );
    assert_eq!(
        runs("day 01:30", "2026-11-01T06:10:00Z", &new_york(), 1),
        instants(&["2026-11-02T06:30:00Z"])
    );
}

#[test]
fn an_hourly_schedule_keeps_its_pace_when_the_clock_changes() {
    assert_eq!(
        runs("hour :30", "2026-03-08T06:00:00Z", &new_york(), 3),
        instants(&[
            "2026-03-08T06:30:00Z",
            "2026-03-08T07:30:00Z",
            "2026-03-08T08:30:00Z"
        ])
    );
    assert_eq!(
        runs("hour :30", "2026-11-01T05:00:00Z", &new_york(), 3),
        instants(&[
            "2026-11-01T05:30:00Z",
            "2026-11-01T06:30:00Z",
            "2026-11-01T07:30:00Z"
        ])
    );
}

#[test]
fn a_change_of_half_an_hour_moves_the_minute_of_an_hourly_schedule() {
    assert_eq!(
        runs("hour :15", "2026-10-03T14:40:00Z", &lord_howe(), 3),
        instants(&[
            "2026-10-03T14:45:00Z",
            "2026-10-03T16:15:00Z",
            "2026-10-03T17:15:00Z"
        ])
    );
    assert_eq!(
        runs("hour :45", "2026-04-04T13:50:00Z", &lord_howe(), 3),
        instants(&[
            "2026-04-04T14:45:00Z",
            "2026-04-04T16:15:00Z",
            "2026-04-04T17:15:00Z"
        ])
    );
    assert_eq!(
        runs("hour :15", "2026-04-04T13:50:00Z", &lord_howe(), 3),
        instants(&[
            "2026-04-04T14:15:00Z",
            "2026-04-04T15:45:00Z",
            "2026-04-04T16:45:00Z"
        ])
    );
}

#[test]
fn an_interval_is_at_most_a_year() {
    for text in ["525600 minutes", "8760 hours"] {
        assert!(Every::parse(text).is_ok(), "{text}");
    }
    for text in ["525601 minutes", "8761 hours", "999999999 hours"] {
        assert_eq!(
            Every::parse(text).unwrap_err(),
            format!("`{text}` is longer than a year, the longest interval")
        );
    }
}

#[test]
fn what_was_missed_is_left_behind_without_losing_the_pace() {
    let every = Every::parse("15 minutes").unwrap();
    let due = at("2026-12-29T10:07:00Z");
    let following = |now: &str| every.following(due, at(now), &lima());
    assert_eq!(
        following("2026-12-29T10:07:00Z"),
        at("2026-12-29T10:22:00Z")
    );
    assert_eq!(
        following("2026-12-29T10:21:59Z"),
        at("2026-12-29T10:22:00Z")
    );
    assert_eq!(
        following("2026-12-29T10:22:00Z"),
        at("2026-12-29T10:37:00Z")
    );
    assert_eq!(
        following("2027-12-29T10:08:00Z"),
        at("2027-12-29T10:22:00Z")
    );
    let daily = Every::parse("day 06:00").unwrap();
    assert_eq!(
        daily.following(
            at("2026-12-20T11:00:00Z"),
            at("2026-12-29T12:00:00Z"),
            &lima()
        ),
        at("2026-12-30T11:00:00Z")
    );
}

#[test]
fn a_clock_set_back_never_returns_to_an_instant_that_passed() {
    let earlier = at("2026-12-29T09:00:00Z");
    let daily = Every::parse("day 06:00").unwrap();
    assert_eq!(
        daily.following(at("2026-12-29T11:00:00Z"), earlier, &lima()),
        at("2026-12-30T11:00:00Z")
    );
    let often = Every::parse("15 minutes").unwrap();
    assert_eq!(
        often.following(at("2026-12-29T11:00:00Z"), earlier, &lima()),
        at("2026-12-29T11:15:00Z")
    );
}

#[test]
fn the_end_of_time_is_not_a_failure() {
    for text in ["8760 hours", "hour :30", "day 06:00", "month 31 06:00"] {
        let every = Every::parse(text).unwrap();
        assert_eq!(every.next(Timestamp::MAX, &new_york()), Timestamp::MAX);
    }
}
