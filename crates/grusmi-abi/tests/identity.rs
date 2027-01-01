use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::{Confidentiality, NodeIdentity, NodeManifest};
use serde_json::json;

fn send() -> OpSpec {
    OpSpec {
        name: "mail.send".to_owned(),
        description: String::new(),
        parameters: json!({ "properties": { "to": {}, "text": {} } }),
        confidentiality: Confidentiality::Public,
        exports: true,
        effects: true,
        class: OpClass::Emit,
        mode: None,
        destinations: vec!["to".to_owned()],
        phrases: Vec::new(),
        returns: None,
    }
}

fn node(driver: &str, settings: &[(&str, &str)]) -> NodeManifest {
    let settings: BTreeMap<&str, &str> = settings.iter().copied().collect();
    let node = json!({
        "name": "work",
        "driver": driver,
        "class": "device",
        "max_confidentiality": "public",
        "settings": settings,
        "secrets": ["smtp"],
    });
    serde_json::from_value(node).unwrap()
}

fn identity(node: &NodeManifest) -> NodeIdentity {
    node.identity(&[send()])
}

const ACCOUNT: [(&str, &str); 2] = [("from", "me@work.example.com"), ("server", "smtp:465")];

#[test]
fn what_only_limits_a_node_is_not_part_of_its_identity() {
    let plain = node("mail", &ACCOUNT);
    let mut limited = plain.clone();
    let limits = [
        ("to", "ana@example.com"),
        ("timeout_secs", "9"),
        ("confidential", "true"),
    ];
    let limits = limits.map(|(name, value)| (name.to_owned(), value.to_owned()));
    limited.settings.extend(limits);
    limited.name = "office".to_owned();
    limited.max_confidentiality = Confidentiality::Confidential;
    limited.network = vec!["smtp:465".to_owned()];
    limited.paths = vec!["/ca".to_owned()];
    limited.commit = vec!["mail.erase".to_owned()];
    assert_eq!(identity(&limited), identity(&plain));

    let web = |hosts| node("http", &[("hosts", hosts)]).identity(&[]);
    assert_eq!(web("a.example.com"), web("b.example.com"));
}

#[test]
fn whatever_the_kernel_does_not_know_to_be_a_limit_is_part_of_it() {
    let plain = identity(&node("mail", &ACCOUNT));
    let with = |name: &'static str, value: &'static str| {
        let settings = [&ACCOUNT[..], &[(name, value)]].concat();
        identity(&node("mail", &settings))
    };
    for (name, value) in [("hosts", "a"), ("ca_file", "/ca"), ("workspace", "shop")] {
        assert_ne!(with(name, value), plain, "{name}");
    }
    let of = |name| node("slack", &[(name, "true")]).identity(&[]);
    assert_ne!(of("confidential"), node("slack", &[]).identity(&[]));
    assert_ne!(
        node("mail", &ACCOUNT).identity(&[send()]),
        node("smtp", &ACCOUNT).identity(&[send()])
    );
    let mut other = node("mail", &ACCOUNT);
    other.secrets = vec!["other".to_owned()];
    assert_ne!(identity(&other), plain);
}

#[test]
fn an_identity_tells_the_account_and_what_changed_in_it() {
    let before = identity(&node("mail", &ACCOUNT));
    assert_eq!(
        before.to_string(),
        "mail, from me@work.example.com, server smtp:465, secret smtp"
    );
    assert_eq!(
        node("http", &[]).identity(&[]).to_string(),
        "http, secret smtp"
    );
    let now = NodeIdentity {
        driver: "smtp".to_owned(),
        settings: [("from", "me@home.example.com"), ("ca_file", "/ca")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into(),
        secrets: BTreeSet::from(["a".to_owned(), "b".to_owned()]),
        server_box: None,
        signed_in: None,
        ops: BTreeSet::new(),
    };
    assert_eq!(
        now.changes_since(&before),
        [
            "driver was mail and is smtp",
            "ca_file was not set and is /ca",
            "from was me@work.example.com and is me@home.example.com",
            "server was smtp:465 and is not set",
            "its secrets were smtp and are a and b",
        ]
    );
    let bare = NodeIdentity {
        secrets: BTreeSet::new(),
        ..before.clone()
    };
    assert_eq!(
        bare.changes_since(&before),
        ["its secrets were smtp and are none"]
    );
    assert!(before.changes_since(&before).is_empty());
}
