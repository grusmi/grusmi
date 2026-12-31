use grusmi_abi::control::{Call, Request};
use grusmi_abi::registry::{ApprovalPolicy, Channel, RequestKind};
use serde_json::json;

#[test]
fn the_default_policy_lets_the_config_approve_nodes_only() {
    let policy = ApprovalPolicy::default();
    assert!(policy.allows(Channel::Config, RequestKind::Node));
    assert!(!policy.allows(Channel::Config, RequestKind::Driver));
    assert!(policy.allows(Channel::Grusmi, RequestKind::Node));
    assert!(policy.allows(Channel::Grusmi, RequestKind::Driver));
}

#[test]
fn the_default_policy_lets_grusmi_approve_programs() {
    let policy = ApprovalPolicy::default();
    assert!(policy.allows(Channel::Grusmi, RequestKind::Program));
    assert!(!policy.allows(Channel::Config, RequestKind::Program));
    assert_eq!(RequestKind::Program.label(), "program");
    let read: ApprovalPolicy =
        serde_json::from_value(json!({ "channels": { "grusmi": ["program"] } })).unwrap();
    assert!(read.allows(Channel::Grusmi, RequestKind::Program));
    assert!(!read.allows(Channel::Grusmi, RequestKind::Node));
}

#[test]
fn a_channel_missing_from_the_policy_approves_nothing() {
    let policy: ApprovalPolicy =
        serde_json::from_value(json!({ "channels": { "grusmi": ["node"] } })).unwrap();
    assert!(policy.allows(Channel::Grusmi, RequestKind::Node));
    assert!(!policy.allows(Channel::Grusmi, RequestKind::Driver));
    assert!(!policy.allows(Channel::Config, RequestKind::Node));
}

#[test]
fn unknown_channels_and_kinds_are_rejected() {
    assert!(
        serde_json::from_value::<ApprovalPolicy>(json!({ "channels": { "mail": ["node"] } }))
            .is_err()
    );
    assert!(
        serde_json::from_value::<ApprovalPolicy>(json!({ "channels": { "grusmi": ["core"] } }))
            .is_err()
    );
}

#[test]
fn the_registry_calls_parse_and_need_an_identity() {
    let approve = Request::parse(
        r#"{"jsonrpc":"2.0","id":1,"method":"request_approve","params":{"id":"node-a-1","digest":"d"}}"#,
    )
    .unwrap();
    assert_eq!(
        approve.call,
        Call::RequestApprove {
            id: "node-a-1".to_owned(),
            digest: "d".to_owned(),
        }
    );
    assert!(approve.call.needs_identity());
    for method in ["requests", "registry"] {
        let line = format!(r#"{{"jsonrpc":"2.0","id":2,"method":"{method}"}}"#);
        assert!(
            Request::parse(&line).unwrap().call.needs_identity(),
            "{method}"
        );
    }
    assert!(!Call::Ps.needs_identity());
}
