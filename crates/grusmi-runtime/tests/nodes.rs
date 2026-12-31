use std::collections::BTreeMap;
use std::sync::Arc;

use grusmi_abi::NodeManifest;
use grusmi_devices::HttpDriver;
use grusmi_hal::DeviceDriver;
use grusmi_runtime::{
    DaemonFile, External, ROTATE_AT, WalConfig, build_devices, driver_digests, network_rules,
    recover, retire_unready,
};
use grusmi_sched::default_registry;
use tempfile::TempDir;

fn core_node(name: &str, ceiling: &str, base_url: &str) -> String {
    format!(
        "[[nodes]]\nname = \"{name}\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"{ceiling}\"\n[nodes.settings]\nbase_url = \"{base_url}\"\nmodel = \"m\"\n[nodes.core]\nconcurrency = 2\n"
    )
}

fn keyed_core_node(name: &str, base_url: &str, secret: &str) -> String {
    core_node(name, "public", base_url).replacen(
        "max_confidentiality = \"public\"\n",
        &format!("max_confidentiality = \"public\"\nsecrets = [\"{secret}\"]\n"),
        1,
    )
}

fn files_node(root: &TempDir) -> String {
    format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = \"{}\"\n",
        root.path().display()
    )
}

#[test]
fn a_node_derives_its_network_and_keeps_its_digest() {
    let file = DaemonFile::parse(&core_node("cloud", "public", "https://api.test/v1")).unwrap();
    let network = network_rules(&file.nodes[0]).unwrap();
    let rules: Vec<String> = network.rules.iter().map(ToString::to_string).collect();
    assert_eq!(rules, ["api.test:443"]);
    assert_eq!(network.derived_from, Some("base_url"));
    assert!(file.nodes[0].network.is_empty());
}

#[test]
fn a_network_that_does_not_cover_the_settings_does_not_load() {
    let text = core_node("cloud", "public", "https://api.openai.com/v1").replacen(
        "class = \"core\"\n",
        "class = \"core\"\nnetwork = [\"api.test\"]\n",
        1,
    );
    assert_eq!(
        DaemonFile::parse(&text).unwrap_err(),
        "node \"cloud\": network does not cover api.openai.com:443, which base_url needs"
    );
    DaemonFile::parse(&text.replace("api.test", "api.openai.com")).unwrap();
}

#[test]
fn a_network_entry_that_cannot_be_read_does_not_load() {
    for (entry, driver) in [("*.openai.com", "openai"), ("10.0.0.0/8", "acme.core")] {
        let text = core_node("cloud", "public", "https://api.openai.com/v1")
            .replace("\"openai\"", &format!("\"{driver}\""))
            .replacen(
                "class = \"core\"\n",
                &format!("class = \"core\"\nnetwork = [\"{entry}\"]\n"),
                1,
            );
        let error = DaemonFile::parse(&text).unwrap_err();
        assert!(
            error.starts_with(&format!("node \"cloud\": network entry \"{entry}\"")),
            "{error}"
        );
    }
}

#[test]
fn a_node_that_names_an_unknown_secret_is_rejected() {
    let text = keyed_core_node("cloud", "http://localhost:1/v1", "nope");
    assert!(DaemonFile::parse(&text).is_err());
}

#[test]
fn a_node_without_max_confidentiality_does_not_load() {
    let text = core_node("cloud", "public", "http://localhost:1/v1")
        .replace("max_confidentiality = \"public\"\n", "");
    let error = DaemonFile::parse(&text).err().unwrap();
    assert!(error.contains("max_confidentiality"), "{error}");
}

#[test]
fn recovery_refuses_a_changed_node() {
    let state = TempDir::new().unwrap();
    let original = DaemonFile::parse(&core_node(
        "local",
        "confidential",
        "http://localhost:11434/v1",
    ))
    .unwrap();
    recover(
        state.path(),
        &original,
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    recover(
        state.path(),
        &original,
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let moved = DaemonFile::parse(&core_node(
        "local",
        "confidential",
        "http://evil.example.com/v1",
    ))
    .unwrap();
    let Err(error) = recover(
        state.path(),
        &moved,
        &External::default(),
        3_000,
        &default_registry(),
        ROTATE_AT,
    ) else {
        panic!("a changed node was accepted");
    };
    assert_eq!(error, "node `local` changed since the state was written");
}

#[test]
fn recovery_refuses_a_node_whose_ceiling_was_raised() {
    let state = TempDir::new().unwrap();
    let original =
        DaemonFile::parse(&core_node("cloud", "public", "http://localhost:1/v1")).unwrap();
    recover(
        state.path(),
        &original,
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let raised =
        DaemonFile::parse(&core_node("cloud", "confidential", "http://localhost:1/v1")).unwrap();
    let Err(error) = recover(
        state.path(),
        &raised,
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    ) else {
        panic!("a raised ceiling was accepted");
    };
    assert_eq!(error, "node `cloud` changed since the state was written");
}

#[test]
fn the_wal_records_the_nodes_and_the_driver_hashes() {
    let root = TempDir::new().unwrap();
    let text = format!(
        "{}{}",
        core_node("cloud", "public", "http://localhost:1/v1"),
        files_node(&root)
    );
    let file = DaemonFile::parse(&text).unwrap();
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    assert_eq!(config.nodes, file.nodes);
    assert_eq!(
        config.driver_digests.keys().cloned().collect::<Vec<_>>(),
        ["files"]
    );
    let toml = config.to_toml().unwrap();
    assert_eq!(WalConfig::from_toml(&toml).unwrap(), config);
}

#[test]
fn a_wal_from_semantics_eight_is_rejected() {
    let file = DaemonFile::parse(&core_node("cloud", "public", "http://localhost:1/v1")).unwrap();
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    let current = format!("semantics = {}", grusmi_core::KERNEL_SEMANTICS);
    let text = config.to_toml().unwrap();
    assert!(text.contains(&current), "{text}");
    let error = WalConfig::from_toml(&text.replace(&current, "semantics = 8")).unwrap_err();
    assert!(error.contains("kernel semantics 8"), "{error}");
}

#[test]
fn a_wal_from_semantics_ten_is_rejected() {
    let file = DaemonFile::parse(&core_node("cloud", "public", "http://localhost:1/v1")).unwrap();
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    let current = format!("semantics = {}", grusmi_core::KERNEL_SEMANTICS);
    let text = config.to_toml().unwrap();
    assert!(text.contains(&current), "{text}");
    let error = WalConfig::from_toml(&text.replace(&current, "semantics = 10")).unwrap_err();
    assert_eq!(
        error,
        format!(
            "the log uses kernel semantics 10 but this build has kernel semantics {}",
            grusmi_core::KERNEL_SEMANTICS
        )
    );
}

#[test]
fn an_old_wal_with_cores_is_rejected_by_its_semantics() {
    let old = "epoch_ms = 1\ntoolset = 1\nsemantics = 8\n\n[kernel]\nmultiprogramming = 2\n\n[[cores]]\nid = \"c\"\nbase_url = \"http://x\"\nmodel = \"m\"\n";
    let error = WalConfig::from_toml(old).unwrap_err();
    assert!(error.contains("kernel semantics 8"), "{error}");
}

#[test]
fn the_default_daemon_file_declares_no_node() {
    let file = DaemonFile::parse("").unwrap();
    assert!(file.nodes.is_empty());
}

#[test]
fn a_daemon_file_with_only_device_nodes_gets_no_core() {
    let root = TempDir::new().unwrap();
    let file = DaemonFile::parse(&files_node(&root)).unwrap();
    let names: Vec<&str> = file.nodes.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(names, ["files"]);
}

#[test]
fn a_daemon_file_with_a_core_node_declares_only_that_node() {
    let file = DaemonFile::parse(&core_node("cloud", "public", "http://localhost:1/v1")).unwrap();
    assert_eq!(file.nodes.len(), 1);
    assert_eq!(file.nodes[0].name, "cloud");
}

fn web() -> Arc<dyn DeviceDriver> {
    Arc::new(HttpDriver::without_network())
}

fn external(digests: &[(&str, &str)]) -> External {
    External {
        devices: BTreeMap::from([("web".to_owned(), web())]),
        digests: digests
            .iter()
            .map(|(driver, digest)| ((*driver).to_owned(), (*digest).to_owned()))
            .collect(),
        ..External::default()
    }
}

const WEB: &str = "[[nodes]]\nname = \"web\"\ndriver = \"http\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n";

#[test]
fn an_external_driver_gives_its_operations_to_its_node() {
    let nodes = DaemonFile::parse(WEB).unwrap().nodes;
    let table = build_devices(&nodes, &external(&[])).unwrap();
    assert!(table.knows("web.get"));
    assert!(!table.knows("http.get"));

    let error = build_devices(&nodes, &External::default()).err().unwrap();
    assert_eq!(error, "node `web` has no device driver `http`");
}

#[test]
fn the_log_records_the_installed_tree_of_an_external_driver() {
    let root = TempDir::new().unwrap();
    let text = format!(
        "{}{}{WEB}",
        core_node("cloud", "public", "http://localhost:1/v1"),
        files_node(&root)
    );
    let nodes = DaemonFile::parse(&text).unwrap().nodes;
    let external = external(&[("openai", "aa"), ("http", "bb"), ("unused", "cc")]);
    let table = build_devices(&nodes, &external).unwrap();

    let digests = driver_digests(&nodes, &table, &external);

    assert_eq!(digests["openai"], "aa");
    assert_eq!(digests["http"], "bb");
    assert_eq!(digests["files"], table.digests()["files"]);
    assert_eq!(digests.len(), 3, "{digests:?}");
}

#[test]
fn a_new_version_of_a_driver_archives_the_log_instead_of_stopping_the_start() {
    let state = TempDir::new().unwrap();
    let file = DaemonFile::parse(&core_node("cloud", "public", "http://localhost:1/v1")).unwrap();
    let registry = default_registry();
    let (old, new) = (external(&[("openai", "aa")]), external(&[("openai", "bb")]));
    recover(state.path(), &file, &old, 1_000, &registry, ROTATE_AT).unwrap();
    let retire = |nodes: &[NodeManifest], external| {
        retire_unready(state.path(), nodes, external, 2_000).unwrap()
    };

    assert_eq!(retire(&file.nodes, &old), None);
    let reason = retire(&file.nodes, &new).unwrap();
    assert!(
        reason.starts_with("driver `openai` changed since the state was written"),
        "{reason}"
    );
    assert!(state.path().join("wal-1000.jsonl").exists());

    let recovered = recover(state.path(), &file, &new, 3_000, &registry, ROTATE_AT).unwrap();
    assert_eq!(recovered.config.driver_digests["openai"], "bb");
    drop(recovered);
    assert!(
        retire(&[], &new)
            .unwrap()
            .contains("node `cloud` is not ready")
    );
}
