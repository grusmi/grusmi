use grusmi_abi::{CoreId, Dur, Pid, Ts};

#[test]
fn parses_duration_units() {
    assert_eq!(Dur::parse("500ms"), Ok(Dur(500)));
    assert_eq!(Dur::parse("30s"), Ok(Dur(30_000)));
    assert_eq!(Dur::parse("4m"), Ok(Dur(240_000)));
    assert_eq!(Dur::parse("8h"), Ok(Dur(28_800_000)));
}

#[test]
fn rejects_invalid_durations() {
    assert!(Dur::parse("10").is_err());
    assert!(Dur::parse("m").is_err());
    assert!(Dur::parse("3d").is_err());
    assert!(Dur::parse("").is_err());
}

#[test]
fn instants_move_by_durations_without_overflow() {
    assert_eq!(Ts(1_000).plus(Dur::from_secs(2)), Ts(3_000));
    assert_eq!(Ts(u64::MAX).plus(Dur(1)), Ts(u64::MAX));
    assert_eq!(Ts(5_000).since(Ts(2_000)), Dur(3_000));
    assert_eq!(Ts(1_000).since(Ts(2_000)), Dur::ZERO);
}

#[test]
fn durations_deserialize_from_text_or_millis() {
    let from_text: Dur = serde_json::from_str("\"10m\"").unwrap();
    let from_millis: Dur = serde_json::from_str("600000").unwrap();
    assert_eq!(from_text, from_millis);
    assert_eq!(serde_json::to_string(&from_text).unwrap(), "600000");
}

#[test]
fn identifiers_serialize_as_their_inner_value() {
    assert_eq!(serde_json::to_string(&Pid(3)).unwrap(), "3");
    assert_eq!(serde_json::to_string(&CoreId::new("c1")).unwrap(), "\"c1\"");
}

#[test]
fn a_duration_too_long_to_count_stays_at_the_longest() {
    for longest in [
        Dur::from_secs(u64::MAX),
        Dur::from_mins(u64::MAX),
        Dur::from_hours(u64::MAX),
    ] {
        assert_eq!(longest, Dur(u64::MAX));
    }
}
