mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use grusmi_abi::control::Client;
use grusmi_abi::registry::{ApprovalPolicy, AuditLine, Channel, Origin, RequestKind, Status};
use grusmi_abi::{
    Confidentiality, CoreProperties, DriverClass, Isolation, NodeManifest, PackageContents,
};
use grusmid::registry::Registry;
use tempfile::TempDir;

fn client(exe: &str) -> Client {
    Client {
        uid: 1000,
        exe: Some(exe.to_owned()),
    }
}

fn grusmi(exe: &str) -> Origin {
    Origin {
        channel: Channel::Grusmi,
        client: client(exe),
    }
}

fn node(name: &str, base_url: &str) -> NodeManifest {
    NodeManifest {
        name: name.to_owned(),
        driver: "openai".to_owned(),
        class: DriverClass::Core,
        max_confidentiality: Confidentiality::Public,
        settings: BTreeMap::from([
            ("base_url".to_owned(), base_url.to_owned()),
            ("model".to_owned(), "m".to_owned()),
        ]),
        secrets: Vec::new(),
        network: Vec::new(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: Some(CoreProperties::default()),
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    }
}

fn open(state: &TempDir) -> Registry {
    Registry::open(&state.path().join("drivers")).unwrap()
}

fn audit(state: &TempDir) -> Vec<AuditLine> {
    let path = state.path().join("drivers/audit.jsonl");
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn approving_with_the_shown_digest_activates_the_node() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let cloud = node("cloud", "https://api.example.com/v1");
    registry
        .add_node(cloud.clone(), grusmi("/bin/agent"))
        .unwrap();
    let request = registry.list().requests.remove(0);
    registry
        .approve(&request.id, &request.digest, &grusmi("/usr/bin/grusmi"))
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![cloud]);
    assert_eq!(registry.list().nodes[0].state, Status::Approved);
}

#[test]
fn approving_with_another_digest_is_refused() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    registry
        .add_node(
            node("cloud", "https://api.example.com/v1"),
            grusmi("/bin/agent"),
        )
        .unwrap();
    let request = registry.list().requests.remove(0);
    let other = node("cloud", "https://evil.example.com/v1").digest();
    let error = registry
        .approve(&request.id, &other, &grusmi("/usr/bin/grusmi"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("digest"), "{error}");
    assert!(registry.nodes_ready().is_empty());
    assert_eq!(registry.list().requests.len(), 1);
}

#[test]
fn approving_an_older_digest_of_the_same_node_is_refused() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let first = node("cloud", "https://api.example.com/v1");
    let second = node("cloud", "https://other.example.com/v1");
    registry
        .add_node(first.clone(), grusmi("/bin/agent"))
        .unwrap();
    let old = registry.list().requests.remove(0);
    registry
        .add_node(second.clone(), grusmi("/bin/agent"))
        .unwrap();
    assert!(
        registry
            .approve(&old.id, &old.digest, &grusmi("/usr/bin/grusmi"))
            .is_err()
    );
    let current = registry.list().requests.remove(0);
    assert_eq!(current.digest, second.digest());
    assert!(
        registry
            .approve(&current.id, &first.digest(), &grusmi("/usr/bin/grusmi"))
            .is_err()
    );
    assert!(registry.nodes_ready().is_empty());
}

#[test]
fn the_requester_can_approve_its_own_request() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    registry
        .add_node(
            node("cloud", "https://api.example.com/v1"),
            grusmi("/bin/agent"),
        )
        .unwrap();
    let request = registry.list().requests.remove(0);
    registry
        .approve(&request.id, &request.digest, &grusmi("/bin/agent"))
        .unwrap();
    assert_eq!(registry.nodes_ready().len(), 1);
    let lines = audit(&state);
    let events: Vec<&str> = lines.iter().map(|line| line.event.as_str()).collect();
    assert_eq!(events, ["requested", "approved"]);
    assert_eq!(lines[0].client, Some(client("/bin/agent")));
    assert_eq!(lines[1].client, Some(client("/bin/agent")));
}

#[test]
fn a_program_request_is_approved_through_the_grusmi_channel() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let digest = "a".repeat(64);
    let origin = grusmi("/usr/bin/grusmi");
    let request = registry
        .request_program("notes", &digest, None, &origin)
        .unwrap();
    assert_eq!(request.kind, RequestKind::Program);
    registry.approve(&request.id, &digest, &origin).unwrap();
    assert!(registry.list().requests.is_empty());
    let lines = audit(&state);
    let approved = lines.last().unwrap();
    assert_eq!(approved.event, "approved");
    assert_eq!(approved.kind, Some(RequestKind::Program));
    assert_eq!(approved.name.as_deref(), Some("notes"));
}

#[test]
fn a_policy_without_program_refuses_program_requests() {
    let state = TempDir::new().unwrap();
    let policy = ApprovalPolicy {
        channels: BTreeMap::from([(Channel::Grusmi, BTreeSet::from([RequestKind::Node]))]),
    };
    let mut registry = open(&state).with_policy(policy);
    let digest = "b".repeat(64);
    let origin = grusmi("/usr/bin/grusmi");
    let request = registry
        .request_program("notes", &digest, None, &origin)
        .unwrap();
    let error = registry
        .approve(&request.id, &digest, &origin)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("not allowed to decide on a program request"),
        "{error}"
    );
    assert_eq!(registry.list().requests.len(), 1);
}

#[test]
fn a_revoked_program_digest_cannot_be_requested() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let digest = "c".repeat(64);
    let origin = grusmi("/usr/bin/grusmi");
    registry.revoke(&digest, &origin).unwrap();
    let error = registry
        .request_program("notes", &digest, None, &origin)
        .unwrap_err()
        .to_string();
    assert!(error.contains("revoked"), "{error}");
    assert!(registry.list().requests.is_empty());
}

#[test]
fn a_channel_outside_the_policy_cannot_approve() {
    let state = TempDir::new().unwrap();
    let policy = ApprovalPolicy {
        channels: BTreeMap::from([(Channel::Grusmi, BTreeSet::from([RequestKind::Node]))]),
    };
    let mut registry = open(&state).with_policy(policy);
    registry
        .add_node(
            node("cloud", "https://api.example.com/v1"),
            grusmi("/bin/agent"),
        )
        .unwrap();
    let request = registry.list().requests.remove(0);
    let config = Origin {
        channel: Channel::Config,
        client: client("/usr/bin/grusmid"),
    };
    assert!(
        registry
            .approve(&request.id, &request.digest, &config)
            .is_err()
    );
    assert!(registry.deny(&request.id, &config).is_err());
    assert!(registry.nodes_ready().is_empty());
    registry
        .approve(&request.id, &request.digest, &grusmi("/usr/bin/grusmi"))
        .unwrap();
}

#[test]
fn a_channel_may_be_limited_to_one_kind_of_request() {
    let state = TempDir::new().unwrap();
    let listing = "driver = \"acme.thing\"\nversion = 1\nclass = \"device\"\nabi = [1]\nflags = []\nbinary = \"driver\"\nops = []\n";
    let mut package = PackageContents::default();
    package.add("driver.toml", listing.into()).unwrap();
    package.add("driver", support::elf("x")).unwrap();
    let policy = ApprovalPolicy {
        channels: BTreeMap::from([(Channel::Grusmi, BTreeSet::from([RequestKind::Node]))]),
    };
    let mut registry = open(&state).with_policy(policy);
    let request = registry.install(&package, grusmi("/bin/agent")).unwrap();
    let error = registry
        .approve(&request.id, &request.digest, &grusmi("/usr/bin/grusmi"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("driver"), "{error}");
    assert_eq!(registry.list().drivers[0].state, Status::Pending);
}

#[test]
fn config_nodes_are_approved_by_the_config_channel() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let local = node("local", "http://127.0.0.1:11434/v1");
    registry
        .sync_config_nodes(std::slice::from_ref(&local), client("/usr/bin/grusmid"))
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![local.clone()]);
    assert!(registry.list().requests.is_empty());
    let lines = audit(&state);
    let approved: Vec<&AuditLine> = lines
        .iter()
        .filter(|line| line.event == "approved")
        .collect();
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].channel, Some(Channel::Config));
    assert_eq!(approved[0].digest, local.digest());
    assert_eq!(approved[0].name.as_deref(), Some("local"));
}

#[test]
fn config_nodes_stay_pending_when_the_policy_drops_config() {
    let state = TempDir::new().unwrap();
    let policy = ApprovalPolicy {
        channels: BTreeMap::from([(
            Channel::Grusmi,
            BTreeSet::from([RequestKind::Driver, RequestKind::Node]),
        )]),
    };
    let mut registry = open(&state).with_policy(policy);
    let local = node("local", "http://127.0.0.1:11434/v1");
    registry
        .sync_config_nodes(std::slice::from_ref(&local), client("/usr/bin/grusmid"))
        .unwrap();
    assert!(registry.nodes_ready().is_empty());
    assert_eq!(registry.list().nodes[0].state, Status::Pending);
    assert_eq!(registry.list().requests.len(), 1);
    assert!(audit(&state).iter().all(|line| line.event != "approved"));
}

#[test]
fn a_changed_config_node_is_approved_again_by_the_config_channel() {
    let state = TempDir::new().unwrap();
    let original = node("local", "http://127.0.0.1:11434/v1");
    {
        let mut registry = open(&state);
        registry
            .sync_config_nodes(std::slice::from_ref(&original), client("/usr/bin/grusmid"))
            .unwrap();
        assert_eq!(registry.nodes_ready(), vec![original.clone()]);
    }
    let moved = node("local", "http://other.example.com/v1");
    let mut registry = open(&state);
    registry
        .sync_config_nodes(std::slice::from_ref(&moved), client("/usr/bin/grusmid"))
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![moved.clone()]);
    let entry = &registry.list().nodes[0];
    assert_eq!(entry.state, Status::Approved);
    assert_eq!(entry.approved_digest, Some(moved.digest()));
    assert!(registry.list().requests.is_empty());
    let approvals: Vec<AuditLine> = audit(&state)
        .into_iter()
        .filter(|line| line.event == "approved")
        .collect();
    assert_eq!(approvals.len(), 2);
    assert!(
        approvals
            .iter()
            .all(|line| line.channel == Some(Channel::Config))
    );
}

#[test]
fn a_changed_config_node_waits_for_grusmi_when_the_policy_drops_config() {
    let state = TempDir::new().unwrap();
    let grusmi_only = ApprovalPolicy {
        channels: BTreeMap::from([(
            Channel::Grusmi,
            BTreeSet::from([RequestKind::Driver, RequestKind::Node]),
        )]),
    };
    let original = node("local", "http://127.0.0.1:11434/v1");
    {
        let mut registry = open(&state).with_policy(grusmi_only.clone());
        registry
            .sync_config_nodes(std::slice::from_ref(&original), client("/usr/bin/grusmid"))
            .unwrap();
        let request = registry.list().requests.remove(0);
        registry
            .approve(&request.id, &request.digest, &grusmi("/usr/bin/grusmi"))
            .unwrap();
        assert_eq!(registry.nodes_ready(), vec![original.clone()]);
    }
    let moved = node("local", "http://other.example.com/v1");
    let mut registry = open(&state).with_policy(grusmi_only);
    registry
        .sync_config_nodes(std::slice::from_ref(&moved), client("/usr/bin/grusmid"))
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![original.clone()]);
    let entry = &registry.list().nodes[0];
    assert_eq!(entry.state, Status::Pending);
    assert_eq!(entry.approved_digest, Some(original.digest()));
    let request = registry.list().requests.remove(0);
    assert_eq!(request.previous_digest, Some(original.digest()));
    registry
        .approve(&request.id, &request.digest, &grusmi("/usr/bin/grusmi"))
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![moved]);
}

#[test]
fn config_nodes_dropped_from_the_file_leave_the_registry() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let a = node("a", "http://a.example.com/v1");
    let b = node("b", "http://b.example.com/v1");
    registry
        .sync_config_nodes(&[a.clone(), b.clone()], client("/usr/bin/grusmid"))
        .unwrap();
    registry
        .add_node(node("c", "http://c.example.com/v1"), grusmi("/bin/agent"))
        .unwrap();
    registry
        .sync_config_nodes(std::slice::from_ref(&a), client("/usr/bin/grusmid"))
        .unwrap();
    let names: Vec<String> = registry
        .list()
        .nodes
        .iter()
        .map(|entry| entry.manifest.name.clone())
        .collect();
    assert_eq!(names, ["a", "c"]);
    assert_eq!(registry.nodes_ready(), vec![a]);
}

#[test]
fn every_decision_is_audited() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let cloud = node("cloud", "https://api.example.com/v1");
    let local = node("local", "http://127.0.0.1:11434/v1");
    registry
        .add_node(cloud.clone(), grusmi("/bin/agent"))
        .unwrap();
    registry
        .add_node(local.clone(), grusmi("/bin/agent"))
        .unwrap();
    let requests = registry.list().requests;
    let cloud_request = requests.iter().find(|r| r.name == "cloud").unwrap().clone();
    let local_request = requests.iter().find(|r| r.name == "local").unwrap().clone();
    let operator = grusmi("/usr/bin/grusmi");
    registry
        .approve(&cloud_request.id, &cloud_request.digest, &operator)
        .unwrap();
    registry.deny(&local_request.id, &operator).unwrap();
    registry.revoke(&cloud.digest(), &operator).unwrap();

    let lines = audit(&state);
    let events: Vec<&str> = lines.iter().map(|line| line.event.as_str()).collect();
    assert_eq!(
        events,
        ["requested", "requested", "approved", "denied", "revoked"]
    );
    let approved = &lines[2];
    assert_eq!(approved.channel, Some(Channel::Grusmi));
    assert_eq!(approved.client, Some(operator.client.clone()));
    assert_eq!(approved.request.as_deref(), Some(cloud_request.id.as_str()));
    assert_eq!(approved.digest, cloud.digest());
    let denied = &lines[3];
    assert_eq!(denied.digest, local.digest());
    assert_eq!(denied.client, Some(operator.client));
    assert!(registry.list().requests.is_empty());
}

#[test]
fn a_denied_request_leaves_the_node_pending() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    registry
        .add_node(
            node("cloud", "https://api.example.com/v1"),
            grusmi("/bin/agent"),
        )
        .unwrap();
    let request = registry.list().requests.remove(0);
    registry
        .deny(&request.id, &grusmi("/usr/bin/grusmi"))
        .unwrap();
    assert!(registry.nodes_ready().is_empty());
    assert_eq!(registry.list().nodes[0].state, Status::Pending);
    assert!(
        registry
            .deny(&request.id, &grusmi("/usr/bin/grusmi"))
            .is_err()
    );
}

#[test]
fn a_pending_request_never_expires() {
    let state = TempDir::new().unwrap();
    let now = Arc::new(AtomicU64::new(1_000));
    let reading = Arc::clone(&now);
    let clock = Arc::new(move || reading.load(Ordering::SeqCst));
    let mut registry = open(&state).with_clock(clock.clone());
    registry
        .add_node(
            node("cloud", "https://api.example.com/v1"),
            grusmi("/bin/agent"),
        )
        .unwrap();
    now.store(1_000 + 400 * 24 * 3_600 * 1_000, Ordering::SeqCst);
    assert_eq!(registry.list().requests.len(), 1);
    assert_eq!(registry.list().requests[0].created_ms, 1_000);
    assert!(registry.nodes_ready().is_empty());
    drop(registry);
    let registry = open(&state).with_clock(clock);
    assert_eq!(registry.list().requests.len(), 1);
    assert_eq!(registry.list().nodes[0].state, Status::Pending);
}
