use grusmi_abi::{ClassSpec, Grant, LockClass, LockMode, uncovered};
use serde_json::json;

fn grant(text: &str) -> Grant {
    Grant::parse(text).unwrap()
}

fn grants(texts: &[&str]) -> Vec<Grant> {
    texts.iter().map(|text| grant(text)).collect()
}

#[test]
fn grants_parse_the_three_forms() {
    assert_eq!(grant("tool:fs_read").to_string(), "tool:fs_read");
    assert_eq!(grant("tool:*").to_string(), "tool:*");
    assert_eq!(grant("resource:web").to_string(), "resource:web");
    assert_eq!(grant("resource:db:read").to_string(), "resource:db:read");
    assert_eq!(grant("resource:*").to_string(), "resource:*");
}

#[test]
fn malformed_grants_are_rejected() {
    for text in [
        "",
        "tool",
        "tool:",
        "tool:a:b",
        "resource:db:write",
        "file:x",
        "resource::read",
        "tool:fs read",
    ] {
        assert!(Grant::parse(text).is_err(), "{text}");
    }
}

#[test]
fn wildcards_cover_specific_grants_but_not_the_reverse() {
    assert!(grant("tool:*").covers(&grant("tool:fs_write")));
    assert!(!grant("tool:fs_write").covers(&grant("tool:*")));
    assert!(grant("resource:*").covers(&grant("resource:web")));
    assert!(grant("resource:db").covers(&grant("resource:db:read")));
    assert!(!grant("resource:db:read").covers(&grant("resource:db")));
    assert!(grant("resource:*:read").covers(&grant("resource:db:read")));
    assert!(!grant("resource:*:read").covers(&grant("resource:db")));
    assert!(!grant("tool:*").covers(&grant("resource:web")));
    assert!(!grant("resource:web").covers(&grant("resource:db")));
}

#[test]
fn uncovered_returns_the_first_grant_outside_the_ceiling() {
    let ceiling = grants(&["tool:*", "resource:web"]);
    assert_eq!(
        uncovered(&ceiling, &grants(&["tool:fs_read", "resource:web"])),
        None
    );
    assert_eq!(
        uncovered(&ceiling, &grants(&["tool:fs_read", "resource:db"])),
        Some(grant("resource:db"))
    );
}

#[test]
fn tools_and_modes_are_checked_against_a_set_of_grants() {
    let held = grants(&["tool:fs_read", "resource:db:read", "resource:web"]);
    assert!(Grant::allows_tool(&held, "fs_read"));
    assert!(!Grant::allows_tool(&held, "fs_write"));
    assert!(Grant::allows_resource(&held, "db", LockMode::Read));
    assert!(!Grant::allows_resource(&held, "db", LockMode::Write));
    assert!(Grant::allows_resource(&held, "web", LockMode::Use));
    assert!(Grant::allows_resource(&held, "web", LockMode::Write));
    assert!(!Grant::allows_resource(&held, "cache", LockMode::Use));
    assert!(Grant::allows_tool(&grants(&["tool:*"]), "tests_run"));
}

#[test]
fn grants_serialize_as_strings() {
    let held = grants(&["tool:*", "resource:db:read"]);
    let value = serde_json::to_value(&held).unwrap();
    assert_eq!(value, json!(["tool:*", "resource:db:read"]));
    let back: Vec<Grant> = serde_json::from_value(value).unwrap();
    assert_eq!(back, held);
    assert!(serde_json::from_value::<Grant>(json!("nope")).is_err());
}

#[test]
fn lock_classes_round_trip_through_json() {
    let class = ClassSpec {
        name: "migrations".to_owned(),
        lock: LockClass {
            capacity: 1,
            rw: false,
        },
    };
    let value = serde_json::to_value(&class).unwrap();
    assert_eq!(
        value,
        json!({ "name": "migrations", "lock": { "capacity": 1, "rw": false } })
    );
    assert_eq!(serde_json::from_value::<ClassSpec>(value).unwrap(), class);
    assert_eq!(serde_json::to_value(LockMode::Read).unwrap(), json!("read"));
}
