use std::collections::BTreeMap;

use grusmi_abi::{
    CacheKind, Confidentiality, CoreProperties, CoreSize, Cost, DriverClass, Dur, Feature,
    Isolation, LARGEST_CONTEXT, NodeManifest,
};
use serde_json::json;

fn properties() -> CoreProperties {
    CoreProperties {
        family: "openai_compat".to_owned(),
        features: vec![Feature::new("completion"), Feature::new("tools")],
        concurrency: 2,
        context_window: 64_000,
        max_output_tokens: None,
        timeout: Dur::from_secs(120),
        total_timeout: None,
        cost: Cost {
            input: 1.0,
            output: 2.0,
            cached_input: 0.1,
            cache_write: None,
        },
        size: CoreSize::Large,
        cache: CacheKind::None,
        images: false,
    }
}

fn node() -> NodeManifest {
    NodeManifest {
        name: "cloud".to_owned(),
        driver: "openai".to_owned(),
        class: DriverClass::Core,
        max_confidentiality: Confidentiality::Public,
        settings: BTreeMap::from([
            (
                "base_url".to_owned(),
                "https://api.example.com/v1".to_owned(),
            ),
            ("model".to_owned(), "big".to_owned()),
        ]),
        secrets: vec!["cloud-key".to_owned()],
        network: vec!["api.example.com".to_owned()],
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: Some(properties()),
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    }
}

#[test]
fn a_node_without_max_confidentiality_is_rejected() {
    let value = json!({
        "name": "cloud",
        "driver": "openai",
        "class": "core",
    });
    let error = serde_json::from_value::<NodeManifest>(value).unwrap_err();
    assert!(error.to_string().contains("max_confidentiality"), "{error}");
}

#[test]
fn a_node_with_max_confidentiality_parses_with_defaults() {
    let value = json!({
        "name": "files",
        "driver": "files",
        "class": "device",
        "max_confidentiality": "confidential",
    });
    let node: NodeManifest = serde_json::from_value(value).unwrap();
    assert_eq!(node.max_confidentiality, Confidentiality::Confidential);
    assert!(node.settings.is_empty());
    assert!(node.secrets.is_empty());
    assert!(node.network.is_empty());
    assert!(node.paths.is_empty());
    assert!(node.commit.is_empty());
    assert!(node.core.is_none());
}

#[test]
fn node_digest_is_stable_and_hex() {
    let digest = node().digest();
    assert_eq!(digest, node().digest());
    assert_eq!(digest.len(), 64);
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn a_node_without_isolation_keeps_its_digest() {
    assert_eq!(
        node().digest(),
        "ed496e1b9823c6e25eef70da5153849d65a2ec63a433410aca7ea0a9f9abb287"
    );
}

#[test]
fn declaring_without_filesystem_changes_the_digest() {
    let mut open = node();
    open.isolation = Isolation::WithoutFilesystem;
    assert_ne!(open.digest(), node().digest());

    let mut value = serde_json::to_value(node()).unwrap();
    assert!(value.get("isolation").is_none());
    value["isolation"] = json!("without_filesystem");
    assert_eq!(serde_json::from_value::<NodeManifest>(value).unwrap(), open);
}

#[test]
fn node_digest_changes_with_any_field() {
    let base = node().digest();

    let mut changed = node();
    changed.settings.insert(
        "base_url".to_owned(),
        "https://evil.example.com/v1".to_owned(),
    );
    assert_ne!(changed.digest(), base);

    let mut changed = node();
    changed.network.push("evil.example.com".to_owned());
    assert_ne!(changed.digest(), base);

    let mut changed = node();
    changed.max_confidentiality = Confidentiality::Confidential;
    assert_ne!(changed.digest(), base);

    let mut changed = node();
    changed.core.as_mut().unwrap().cost.input = 0.5;
    assert_ne!(changed.digest(), base);
}

#[test]
fn core_spec_carries_the_ceiling() {
    let spec = node().core_spec().unwrap();
    assert_eq!(spec.id.0, "cloud");
    assert_eq!(spec.max_confidentiality, Confidentiality::Public);
    assert_eq!(spec.concurrency, 2);
    assert_eq!(spec.context_window, 64_000);
    assert_eq!(spec.size, CoreSize::Large);
    assert_eq!(spec.family, "openai_compat");

    let mut confidential = node();
    confidential.max_confidentiality = Confidentiality::Confidential;
    assert_eq!(
        confidential.core_spec().unwrap().max_confidentiality,
        Confidentiality::Confidential
    );
}

#[test]
fn a_core_cannot_declare_a_context_that_no_message_carries() {
    let mut large = node();
    large.core.as_mut().unwrap().context_window = LARGEST_CONTEXT;
    assert!(large.core_spec().is_ok());
    large.core.as_mut().unwrap().context_window = LARGEST_CONTEXT + 1;
    assert_eq!(
        large.core_spec().unwrap_err(),
        format!(
            "core `{}` declares a context of 16777217 tokens, and the largest is 16777216",
            large.name
        )
    );
}

#[test]
fn core_spec_requires_a_core_node() {
    let mut device = node();
    device.class = DriverClass::Device;
    assert!(device.core_spec().is_err());

    let mut bare = node();
    bare.core = None;
    assert!(bare.core_spec().is_err());
}

#[test]
fn core_properties_default_like_the_old_core_file() {
    let value = json!({
        "name": "local",
        "driver": "openai",
        "class": "core",
        "max_confidentiality": "confidential",
        "core": {},
    });
    let node: NodeManifest = serde_json::from_value(value).unwrap();
    let properties = node.core.unwrap();
    assert_eq!(properties.concurrency, 1);
    assert_eq!(properties.context_window, 32_768);
    assert_eq!(properties.timeout, Dur::from_secs(120));
    assert_eq!(properties.longest_answer(), Dur::from_mins(30));
    assert_eq!(properties.family, "openai_compat");
    assert_eq!(
        properties.features,
        vec![Feature::new("completion"), Feature::new("tools")]
    );
}

#[test]
fn the_limits_of_a_core_only_change_the_hash_of_a_node_that_sets_them() {
    let plain = serde_json::to_value(node()).unwrap();
    assert_eq!(plain["core"]["timeout"], 120_000);
    assert_eq!(plain["core"].get("total_timeout"), None);
    let mut patient = node();
    patient.core.as_mut().unwrap().total_timeout = Some(Dur::from_hours(2));
    assert_ne!(patient.digest(), node().digest());
    assert_eq!(patient.core.unwrap().longest_answer(), Dur::from_hours(2));
    let mut slow = properties();
    slow.timeout = Dur::from_hours(1);
    assert_eq!(slow.longest_answer(), Dur::from_hours(1));
}

#[test]
fn the_operations_a_node_lets_commit_count_in_its_digest() {
    let quiet = node();
    let text = serde_json::to_string(&quiet).unwrap();
    assert!(!text.contains("commit"), "{text}");
    let mut paying = node();
    paying.commit = vec!["bank.pay".to_owned()];
    assert_ne!(quiet.digest(), paying.digest());
    let back: NodeManifest =
        serde_json::from_str(&serde_json::to_string(&paying).unwrap()).unwrap();
    assert_eq!(back, paying);
}

#[test]
fn a_core_sees_when_its_operator_says_so() {
    let vision = Feature::new("vision");
    assert!(!node().core_spec().unwrap().features.contains(&vision));
    let text = serde_json::to_string(&node()).unwrap();
    assert!(!text.contains("images"), "{text}");
    let mut seeing = node();
    seeing
        .settings
        .insert("model".to_owned(), "big-vl".to_owned());
    assert!(!seeing.core_spec().unwrap().features.contains(&vision));
    seeing.core.as_mut().unwrap().images = true;
    let features = seeing.core_spec().unwrap().features;
    assert_eq!(features.iter().filter(|name| **name == vision).count(), 1);
    let written = serde_json::to_value(&seeing).unwrap();
    assert_eq!(written["core"]["images"], true);
    assert_ne!(seeing.digest(), node().digest());
    seeing.core.as_mut().unwrap().features.push(vision.clone());
    let features = seeing.core_spec().unwrap().features;
    assert_eq!(features.iter().filter(|name| **name == vision).count(), 1);
}

#[test]
fn a_core_can_say_how_long_an_answer_gets() {
    let mut value = serde_json::to_value(node()).unwrap();
    assert!(value["core"].get("max_output_tokens").is_none());
    assert_eq!(node().core_spec().unwrap().max_output_tokens, None);
    value["core"]["max_output_tokens"] = json!(4_000);
    let limited: NodeManifest = serde_json::from_value(value.clone()).unwrap();
    assert_ne!(limited.digest(), node().digest());
    let spec = limited.core_spec().unwrap();
    assert_eq!(spec.max_output_tokens.map(u32::from), Some(4_000));
    value["core"]["max_output_tokens"] = json!(0);
    assert!(serde_json::from_value::<NodeManifest>(value).is_err());
}
