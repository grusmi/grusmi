mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use grusmi_abi::control::Client;
use grusmi_abi::registry::{Channel, FileEntry, Origin, RequestKind, Status};
use grusmi_abi::{
    Confidentiality, CoreProperties, DriverClass, Isolation, NodeManifest, PackageContents,
    check_package_path,
};
use grusmi_cli::read_package;
use grusmid::registry::{Registry, tree_digest};
use sha2::{Digest, Sha256};
use support::{dynamic_elf, elf};
use tempfile::TempDir;

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn origin() -> Origin {
    Origin {
        channel: Channel::Grusmi,
        client: Client {
            uid: 1000,
            exe: Some("/usr/bin/grusmi".to_owned()),
        },
    }
}

fn operator() -> Origin {
    Origin {
        channel: Channel::Grusmi,
        client: Client {
            uid: 1000,
            exe: Some("/usr/bin/operator".to_owned()),
        },
    }
}

fn config_origin() -> Origin {
    Origin {
        channel: Channel::Config,
        client: Client {
            uid: 1000,
            exe: Some("/usr/bin/grusmid".to_owned()),
        },
    }
}

fn driver_toml(name: &str) -> String {
    format!(
        "driver = \"{name}\"\nversion = 1\nclass = \"device\"\nabi = [1]\nflags = []\nbinary = \"bin/driver\"\nfiles = [\"bin/driver\", \"data/table\"]\n\n[[ops]]\nname = \"thing.read\"\ndescription = \"Read a thing\"\nconfidentiality = \"public\"\nexports = false\neffects = false\nclass = \"observe\"\n[ops.parameters]\ntype = \"object\"\n"
    )
}

fn package(root: &Path, name: &str, binary: &str) -> PathBuf {
    let dir = root.join(format!("pkg-{name}"));
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::create_dir_all(dir.join("data")).unwrap();
    fs::write(dir.join("driver.toml"), driver_toml(name)).unwrap();
    fs::write(dir.join("bin/driver"), elf(binary)).unwrap();
    fs::write(dir.join("data/table"), "table").unwrap();
    dir
}

fn read(dir: &Path) -> PackageContents {
    read_package(dir).unwrap()
}

fn cloud(base_url: &str) -> NodeManifest {
    NodeManifest {
        name: "cloud".to_owned(),
        driver: "openai".to_owned(),
        class: DriverClass::Core,
        max_confidentiality: Confidentiality::Public,
        settings: BTreeMap::from([
            ("base_url".to_owned(), base_url.to_owned()),
            ("model".to_owned(), "big".to_owned()),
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

fn local() -> NodeManifest {
    let mut node = cloud("http://127.0.0.1:11434/v1");
    node.name = "local".to_owned();
    node.max_confidentiality = Confidentiality::Confidential;
    node
}

fn open(state: &TempDir) -> Registry {
    Registry::open(&state.path().join("drivers")).unwrap()
}

fn keyed(secret: &str) -> NodeManifest {
    let mut node = cloud("https://api.example.com/v1");
    node.secrets = vec![secret.to_owned()];
    node
}

fn names(nodes: Vec<NodeManifest>) -> Vec<String> {
    nodes.into_iter().map(|node| node.name).collect()
}

#[test]
fn installing_pins_every_file_by_hash() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    let request = registry.install(&read(&dir), origin()).unwrap();
    assert_eq!(request.kind, RequestKind::Driver);
    assert_eq!(request.name, "acme.thing");
    assert_eq!(request.previous_digest, None);
    assert_eq!(request.requested_by, origin().client);

    let view = registry.list();
    assert_eq!(view.requests, vec![request.clone()]);
    let driver = &view.drivers[0];
    assert_eq!(driver.name, "acme.thing");
    assert_eq!(driver.state, Status::Pending);
    assert_eq!(driver.binary, "bin/driver");
    let manifest_bytes = driver_toml("acme.thing");
    let expected = vec![
        ("bin/driver", sha(&elf("binary-v1"))),
        ("data/table", sha(b"table")),
        ("driver.toml", sha(manifest_bytes.as_bytes())),
    ];
    let actual: Vec<(&str, String)> = driver
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.sha256.clone()))
        .collect();
    assert_eq!(actual, expected);
    let lines: String = expected
        .iter()
        .map(|(path, hash)| format!("{hash}  {path}\n"))
        .collect();
    assert_eq!(driver.tree_digest, sha(lines.as_bytes()));
    assert_eq!(tree_digest(&driver.files), driver.tree_digest);
    assert_eq!(request.digest, driver.tree_digest);
    for (_, hash) in &expected {
        let blob = state.path().join("drivers/blobs").join(hash);
        assert!(blob.is_file(), "{}", blob.display());
        assert_eq!(
            fs::metadata(&blob).unwrap().permissions().mode() & 0o777,
            0o400
        );
    }
}

#[test]
fn installing_the_same_tree_again_returns_the_same_request() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    let first = registry.install(&read(&dir), origin()).unwrap();
    let second = registry.install(&read(&dir), origin()).unwrap();
    assert_eq!(first.id, second.id);
    assert_eq!(registry.list().requests.len(), 1);
}

#[test]
fn installing_a_changed_tree_supersedes_the_older_request() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    let first = registry.install(&read(&dir), origin()).unwrap();
    registry
        .approve(&first.id, &first.digest, &operator())
        .unwrap();
    fs::write(dir.join("bin/driver"), elf("binary-v2")).unwrap();
    let second = registry.install(&read(&dir), origin()).unwrap();
    assert_ne!(first.digest, second.digest);
    assert_eq!(second.previous_digest, Some(first.digest.clone()));
    let view = registry.list();
    assert_eq!(view.requests, vec![second]);
    assert_eq!(view.drivers[0].state, Status::Pending);
    assert_eq!(view.drivers[0].approved_digest, Some(first.digest));
    let approved = view.drivers[0].approved.as_ref().unwrap();
    assert!(
        approved
            .files
            .iter()
            .any(|file| file.sha256 == sha(&elf("binary-v1")))
    );
    assert!(
        view.drivers[0]
            .files
            .iter()
            .any(|file| file.sha256 == sha(&elf("binary-v2")))
    );
}

fn contents(files: &[(&str, &[u8])]) -> PackageContents {
    let mut package = PackageContents::default();
    for (path, bytes) in files {
        package.add(*path, bytes.to_vec()).unwrap();
    }
    package
}

#[test]
fn a_package_brings_exactly_the_files_it_lists() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let listing = driver_toml("acme.thing");
    let up = listing.replace("data/table", "../outside");
    let absolute = listing.replace("data/table", "/etc/passwd");
    let driver = elf("x");
    for (files, expected) in [
        (
            vec![("bin/driver", &driver[..])],
            "does not bring `driver.toml`",
        ),
        (
            vec![("driver.toml", listing.as_bytes()), ("bin/driver", &driver)],
            "does not bring `data/table`",
        ),
        (
            vec![("driver.toml", listing.as_bytes()), ("data/table", b"t")],
            "does not bring `bin/driver`",
        ),
        (
            vec![
                ("driver.toml", listing.as_bytes()),
                ("bin/driver", &driver),
                ("data/table", b"t"),
                ("stray", b"s"),
            ],
            "brings `stray` and does not list it",
        ),
        (
            vec![("driver.toml", up.as_bytes()), ("bin/driver", &driver)],
            "must be a relative path",
        ),
        (
            vec![
                ("driver.toml", absolute.as_bytes()),
                ("bin/driver", &driver),
            ],
            "must be a relative path",
        ),
    ] {
        let error = registry
            .install(&contents(&files), origin())
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{error}");
    }
    assert!(registry.list().drivers.is_empty());
    assert!(registry.list().requests.is_empty());
    let blobs = fs::read_dir(state.path().join("drivers/blobs")).unwrap();
    assert_eq!(blobs.count(), 0);
}

fn file(path: &str, sha256: &str) -> FileEntry {
    FileEntry {
        path: path.to_owned(),
        sha256: sha256.to_owned(),
    }
}

#[test]
fn a_path_that_is_not_written_plainly_is_refused() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    for path in [
        "bin//driver",
        "bin/./driver",
        "bin/driver/",
        "a\nb",
        "a\u{1b}b",
    ] {
        let listing = driver_toml("acme.thing").replace("\"data/table\"", &format!("{path:?}"));
        let listing = listing.replace("\\u{1b}", "\\u001b");
        let package = contents(&[("driver.toml", listing.as_bytes())]);
        let error = registry.install(&package, origin()).unwrap_err();
        assert!(
            error.to_string().contains("must be a relative path"),
            "{error}"
        );
    }
    let twice = driver_toml("acme.thing").replace("data/table", "bin/driver");
    let package = contents(&[("driver.toml", twice.as_bytes())]);
    let error = registry.install(&package, origin()).unwrap_err();
    assert!(
        error.to_string().contains("lists `bin/driver` twice"),
        "{error}"
    );
}

fn read_back(text: &str) -> Vec<FileEntry> {
    text.lines()
        .map(|line| file(&line[66..], &line[..64]))
        .collect()
}

#[test]
fn two_lists_of_valid_files_never_share_a_tree_digest() {
    let hashes = ["1".repeat(64), "2".repeat(64)];
    let mut paths = vec!["a".to_owned(), "b".to_owned(), "a  b".to_owned()];
    paths.extend(hashes.iter().map(|hash| format!("a {hash}  b")));
    paths.extend(hashes.iter().map(|hash| format!("{hash}  b")));
    assert!(paths.iter().all(|path| check_package_path(path).is_ok()));
    let mut choices: Vec<Vec<FileEntry>> = vec![Vec::new()];
    for path in &paths {
        for index in 0..choices.len() {
            for hash in &hashes {
                let mut longer = choices[index].clone();
                longer.push(file(path, hash));
                choices.push(longer);
            }
        }
    }
    let mut seen = BTreeSet::new();
    for mut files in choices {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let text: String = files
            .iter()
            .map(|file| format!("{}  {}\n", file.sha256, file.path))
            .collect();
        let digest = tree_digest(&files);
        assert_eq!(digest, sha(text.as_bytes()));
        assert_eq!(read_back(&text), files);
        assert!(seen.insert(digest), "{files:?}");
    }
    assert_eq!(seen.len(), 3_usize.pow(7));
}

#[test]
fn the_digest_of_an_approved_package_does_not_change() {
    let files = [
        file("openai", &"a".repeat(64)),
        file("driver.toml", &"b".repeat(64)),
    ];
    assert_eq!(
        tree_digest(&files),
        "6273054ba9be3670fd3d98d927d3703ee3f1cae9cc33f28f7353822d16fdd352"
    );
}

#[test]
fn a_binary_that_is_not_static_is_refused_at_the_install() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let mut registry = open(&state);
    let dir = package(source.path(), "acme.thing", "x");
    for (binary, expected) in [
        (dynamic_elf(), "must be statically linked"),
        (b"#!/bin/sh\n".to_vec(), "`bin/driver`"),
    ] {
        fs::write(dir.join("bin/driver"), binary).unwrap();
        let error = registry.install(&read(&dir), origin()).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    assert!(registry.list().drivers.is_empty());
}

#[test]
fn the_package_in_force_is_the_approved_one() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    let why = |registry: &Registry| registry.package("acme.thing").unwrap_err();
    assert_eq!(
        why(&registry),
        "driver \"acme.thing\" is not installed: grusmi driver install <folder>"
    );

    let first = registry.install(&read(&dir), origin()).unwrap();
    assert_eq!(
        why(&registry),
        "driver \"acme.thing\" is waiting for approval: grusmi driver approve acme.thing"
    );
    registry
        .approve(&first.id, &first.digest, &operator())
        .unwrap();
    let approved = registry.package("acme.thing").unwrap();
    assert_eq!(approved.tree_digest, first.digest);
    assert_eq!(approved.sha256, sha(&elf("binary-v1")));
    assert_eq!(fs::read(&approved.binary).unwrap(), elf("binary-v1"));
    assert_eq!(approved.manifest, registry.list().drivers[0].manifest);

    fs::write(dir.join("bin/driver"), elf("binary-v2")).unwrap();
    let second = registry.install(&read(&dir), origin()).unwrap();
    assert_eq!(registry.package("acme.thing"), Ok(approved.clone()));
    registry.revoke(&second.digest, &operator()).unwrap();
    assert_eq!(registry.package("acme.thing"), Ok(approved.clone()));
    assert_eq!(open(&state).package("acme.thing"), Ok(approved.clone()));

    fs::set_permissions(&approved.binary, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&approved.binary, "evil").unwrap();
    assert_eq!(
        why(&registry),
        "driver \"acme.thing\" no longer matches its pinned files"
    );
    registry.revoke(&first.digest, &operator()).unwrap();
    assert_eq!(why(&registry), "driver \"acme.thing\" is revoked");
}

#[test]
fn a_driver_revoked_before_its_approval_says_so() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    let request = registry.install(&read(&dir), origin()).unwrap();
    registry.revoke(&request.digest, &operator()).unwrap();
    let error = registry.package("acme.thing").unwrap_err();
    assert_eq!(error, "driver \"acme.thing\" is revoked");
}

#[test]
fn a_driver_can_have_an_owner_and_keeps_its_name_after_a_restart() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "slack", "binary-v1");
    fs::write(dir.join("driver.toml"), driver_toml("ana/slack")).unwrap();
    let request = open(&state).install(&read(&dir), origin()).unwrap();
    assert_eq!(request.name, "ana/slack");
    let stored = |folder: &str| state.path().join("drivers").join(folder);
    assert!(stored("installed").join("ana@slack.json").is_file());
    assert_eq!(fs::read_dir(stored("requests")).unwrap().count(), 1);

    let mut registry = open(&state);
    assert_eq!(registry.list().requests, vec![request.clone()]);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    assert_eq!(fs::read_dir(stored("requests")).unwrap().count(), 0);
    let mut registry = open(&state);
    assert_eq!(registry.list().drivers[0].state, Status::Approved);
    assert_eq!(
        registry.package("ana/slack").unwrap().manifest.driver,
        "ana/slack"
    );
    registry.remove_driver("ana/slack", &operator()).unwrap();
    assert_eq!(fs::read_dir(stored("installed")).unwrap().count(), 0);
}

#[test]
fn only_one_owner_fits_in_the_name_of_a_driver() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "slack", "binary-v1");
    let mut registry = open(&state);
    for name in [
        "ana/",
        "/slack",
        "/",
        "../slack",
        "ana/..",
        "ana/a/b",
        "ana//b",
        "ana/.b",
        "ana/a.b",
        "ana@slack",
        "Ana/slack",
        "ana/sl ack",
        "ana/slack/",
    ] {
        fs::write(dir.join("driver.toml"), driver_toml(name)).unwrap();
        let refused = registry.install(&read(&dir), origin()).unwrap_err();
        assert!(refused.to_string().contains("is not allowed"), "{refused}");
    }
    assert!(registry.list().drivers.is_empty());
}

#[test]
fn installing_refuses_unsafe_names_and_builtin_names() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let mut registry = open(&state);
    for name in ["files", "../evil", "a/b/c", ".hidden"] {
        let dir = package(source.path(), "tmp", "x");
        fs::write(dir.join("driver.toml"), driver_toml(name)).unwrap();
        assert!(registry.install(&read(&dir), origin()).is_err(), "{name}");
    }
}

#[test]
fn a_tampered_blob_is_detected_on_open() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let digest = {
        let mut registry = open(&state);
        let request = registry.install(&read(&dir), origin()).unwrap();
        registry
            .approve(&request.id, &request.digest, &operator())
            .unwrap();
        assert_eq!(registry.list().drivers[0].state, Status::Approved);
        request.digest
    };
    let registry = open(&state);
    assert_eq!(registry.list().drivers[0].state, Status::Approved);
    drop(registry);

    let blob = state
        .path()
        .join("drivers/blobs")
        .join(sha(&elf("binary-v1")));
    fs::set_permissions(&blob, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&blob, "evil-binary").unwrap();
    let registry = open(&state);
    let driver = &registry.list().drivers[0];
    assert_eq!(driver.state, Status::Tampered);
    assert_eq!(driver.approved_digest, Some(digest));

    fs::remove_file(&blob).unwrap();
    let registry = open(&state);
    assert_eq!(registry.list().drivers[0].state, Status::Tampered);
}

#[test]
fn reinstalling_a_driver_repairs_a_tampered_blob() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let request = open(&state).install(&read(&dir), origin()).unwrap();
    let mut registry = open(&state);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    let blob = state
        .path()
        .join("drivers/blobs")
        .join(sha(&elf("binary-v1")));
    fs::set_permissions(&blob, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&blob, "evil-binary").unwrap();
    let mut registry = open(&state);
    assert_eq!(registry.list().drivers[0].state, Status::Tampered);

    registry.install(&read(&dir), origin()).unwrap();
    assert_eq!(fs::read(&blob).unwrap(), elf("binary-v1"));
    assert_eq!(
        fs::metadata(&blob).unwrap().permissions().mode() & 0o777,
        0o400
    );
    assert_eq!(registry.list().drivers[0].state, Status::Approved);
    assert_eq!(open(&state).list().drivers[0].state, Status::Approved);
}

#[test]
fn reinstalling_a_driver_restores_a_missing_blob() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    registry.install(&read(&dir), origin()).unwrap();
    let blob = state
        .path()
        .join("drivers/blobs")
        .join(sha(&elf("binary-v1")));
    fs::remove_file(&blob).unwrap();
    let mut registry = open(&state);
    assert_eq!(registry.list().drivers[0].state, Status::Tampered);
    registry.install(&read(&dir), origin()).unwrap();
    assert_eq!(registry.list().drivers[0].state, Status::Pending);
    assert_eq!(fs::read(&blob).unwrap(), elf("binary-v1"));
}

#[test]
fn a_tampered_driver_cannot_be_approved() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let request = open(&state).install(&read(&dir), origin()).unwrap();
    let blob = state
        .path()
        .join("drivers/blobs")
        .join(sha(&elf("binary-v1")));
    fs::set_permissions(&blob, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&blob, "evil-binary").unwrap();
    let mut registry = open(&state);
    assert!(
        registry
            .approve(&request.id, &request.digest, &operator())
            .is_err()
    );
    assert_eq!(registry.list().drivers[0].state, Status::Tampered);
}

#[test]
fn a_new_node_is_pending_until_approved() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let entry = registry
        .add_node(cloud("https://api.example.com/v1"), origin())
        .unwrap();
    assert_eq!(entry.state, Status::Pending);
    assert_eq!(entry.digest, cloud("https://api.example.com/v1").digest());
    assert!(registry.nodes_ready().is_empty());
    let request = registry.list().requests.remove(0);
    assert_eq!(request.kind, RequestKind::Node);
    assert_eq!(request.name, "cloud");
    assert_eq!(request.digest, entry.digest);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    assert_eq!(
        registry.nodes_ready(),
        vec![cloud("https://api.example.com/v1")]
    );
    assert!(registry.list().requests.is_empty());
}

#[test]
fn a_changed_node_goes_back_to_pending_while_the_approved_digest_keeps_running() {
    let state = TempDir::new().unwrap();
    let original = cloud("https://api.example.com/v1");
    {
        let mut registry = open(&state);
        registry.add_node(original.clone(), origin()).unwrap();
        let request = registry.list().requests.remove(0);
        registry
            .approve(&request.id, &request.digest, &operator())
            .unwrap();
        assert_eq!(registry.nodes_ready(), vec![original.clone()]);

        let moved = cloud("https://evil.example.com/v1");
        let entry = registry.add_node(moved.clone(), origin()).unwrap();
        assert_eq!(entry.state, Status::Pending);
        assert_eq!(entry.approved_digest, Some(original.digest()));
        assert_eq!(entry.approved, Some(original.clone()));
        assert_eq!(registry.nodes_ready(), vec![original.clone()]);
        let request = registry.list().requests.remove(0);
        assert_eq!(request.previous_digest, Some(original.digest()));
        assert_eq!(request.digest, moved.digest());
        assert_eq!(registry.list().requests.len(), 1);
    }
    let registry = open(&state);
    assert_eq!(registry.nodes_ready(), vec![original]);
    assert_eq!(registry.list().nodes[0].state, Status::Pending);
}

#[test]
fn a_node_added_again_unchanged_stays_approved() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let node = cloud("https://api.example.com/v1");
    registry.add_node(node.clone(), origin()).unwrap();
    let request = registry.list().requests.remove(0);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    let entry = registry.add_node(node.clone(), origin()).unwrap();
    assert_eq!(entry.state, Status::Approved);
    assert!(registry.list().requests.is_empty());
    assert_eq!(registry.nodes_ready(), vec![node]);
}

#[test]
fn only_approved_nodes_are_ready() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    registry
        .add_node(cloud("https://api.example.com/v1"), origin())
        .unwrap();
    registry.add_node(local(), origin()).unwrap();
    let local_request = registry
        .list()
        .requests
        .into_iter()
        .find(|request| request.name == "local")
        .unwrap();
    registry
        .approve(&local_request.id, &local_request.digest, &operator())
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![local()]);
}

#[test]
fn a_node_with_an_unsafe_name_is_refused() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let mut node = cloud("https://api.example.com/v1");
    node.name = "../escape".to_owned();
    assert!(registry.add_node(node, origin()).is_err());
    assert!(registry.list().nodes.is_empty());
}

#[test]
fn a_revoked_digest_is_never_ready() {
    let state = TempDir::new().unwrap();
    let node = cloud("https://api.example.com/v1");
    {
        let mut registry = open(&state);
        registry.add_node(node.clone(), origin()).unwrap();
        let request = registry.list().requests.remove(0);
        registry
            .approve(&request.id, &request.digest, &operator())
            .unwrap();
        assert_eq!(registry.nodes_ready(), vec![node.clone()]);
        registry.revoke(&node.digest(), &origin()).unwrap();
        assert!(registry.nodes_ready().is_empty());
        assert_eq!(registry.list().nodes[0].state, Status::Revoked);
        assert_eq!(registry.list().revoked, vec![node.digest()]);
    }
    let mut registry = open(&state);
    assert!(registry.nodes_ready().is_empty());
    let entry = registry.add_node(node.clone(), origin()).unwrap();
    assert_eq!(entry.state, Status::Revoked);
    assert!(registry.nodes_ready().is_empty());
    assert!(registry.list().requests.is_empty());
}

#[test]
fn builtin_drivers_are_pinned_without_approval() {
    let state = TempDir::new().unwrap();
    let registry = open(&state);
    let view = registry.list();
    let names: Vec<&str> = view.builtin.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["files", "run"]);
    assert!(view.requests.is_empty());
    assert!(view.drivers.is_empty());
    let files = view.builtin.iter().find(|b| b.name == "files").unwrap();
    assert_eq!(files.digest, grusmi_devices::files_manifest(true).digest());
    assert!(state.path().join("drivers/builtin.json").is_file());
}

#[test]
fn the_registry_directory_is_private() {
    let state = TempDir::new().unwrap();
    let dir = state.path().join("drivers");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let mut registry = Registry::open(&dir).unwrap();
    registry.add_node(local(), origin()).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    for sub in ["blobs", "installed", "nodes", "requests"] {
        assert_eq!(mode(&dir.join(sub)), 0o700, "{sub}");
    }
    for entry in fs::read_dir(dir.join("nodes")).unwrap() {
        assert_eq!(mode(&entry.unwrap().path()), 0o600);
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn loosen(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o666)).unwrap();
}

#[test]
fn registry_files_are_made_private_every_time_the_registry_opens() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let root = state.path().join("drivers");
    let mut registry = open(&state);
    registry.install(&read(&dir), origin()).unwrap();
    registry.add_node(local(), origin()).unwrap();
    registry.revoke(&"a".repeat(64), &operator()).unwrap();
    drop(registry);
    let mut files = vec![
        root.join("audit.jsonl"),
        root.join("revoked.json"),
        root.join("builtin.json"),
    ];
    for sub in ["blobs", "installed", "nodes", "requests"] {
        for entry in fs::read_dir(root.join(sub)).unwrap() {
            files.push(entry.unwrap().path());
        }
    }
    assert!(files.len() > 8, "{files:?}");
    for file in &files {
        loosen(file);
    }
    let _registry = open(&state);
    for file in &files {
        let expected = if file.starts_with(root.join("blobs")) {
            0o400
        } else {
            0o600
        };
        assert_eq!(mode(file), expected, "{}", file.display());
    }
}

#[test]
fn the_audit_log_is_made_private_each_time_it_is_written() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    registry.add_node(local(), origin()).unwrap();
    let audit = state.path().join("drivers/audit.jsonl");
    assert_eq!(mode(&audit), 0o600);
    loosen(&audit);
    registry.revoke(&"b".repeat(64), &operator()).unwrap();
    assert_eq!(mode(&audit), 0o600);
}

#[test]
fn the_request_carries_the_clock_reading() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state).with_clock(std::sync::Arc::new(|| 4_242));
    registry.add_node(local(), origin()).unwrap();
    assert_eq!(registry.list().requests[0].created_ms, 4_242);
}

#[test]
fn a_revoked_node_cannot_be_approved_again() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let node = cloud("https://api.example.com/v1");
    registry.add_node(node.clone(), origin()).unwrap();
    let request = registry.list().requests.remove(0);
    registry.revoke(&node.digest(), &operator()).unwrap();
    assert!(
        registry
            .approve(&request.id, &request.digest, &operator())
            .is_err()
    );
    let again = registry.add_node(node.clone(), origin()).unwrap();
    assert_eq!(again.state, Status::Revoked);
    assert!(registry.list().requests.is_empty());
    assert!(registry.nodes_ready().is_empty());
}

#[test]
fn a_revoked_driver_digest_cannot_be_installed_or_approved() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    let request = registry.install(&read(&dir), origin()).unwrap();
    registry.revoke(&request.digest, &operator()).unwrap();
    assert_eq!(registry.list().drivers[0].state, Status::Revoked);
    assert!(
        registry
            .approve(&request.id, &request.digest, &operator())
            .is_err()
    );
    assert!(registry.install(&read(&dir), origin()).is_err());
}

#[test]
fn a_digest_must_look_like_a_digest_to_be_revoked() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    assert!(registry.revoke("not-a-digest", &operator()).is_err());
    assert!(registry.list().revoked.is_empty());
}

#[test]
fn permissive_mode_loads_unapproved_nodes_and_taints_the_registry() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state).with_permissive(true);
    assert_eq!(registry.taint(), ["permissive"]);
    let node = cloud("https://api.example.com/v1");
    registry.add_node(node.clone(), config_origin()).unwrap();
    assert_eq!(registry.list().nodes[0].state, Status::Pending);
    assert_eq!(registry.nodes_ready(), vec![node.clone()]);
    assert_eq!(registry.list().taint, ["permissive"]);
    registry.revoke(&node.digest(), &operator()).unwrap();
    assert!(registry.nodes_ready().is_empty());
}

#[test]
fn permissive_mode_never_loads_a_node_added_through_the_socket() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state)
        .with_permissive(true)
        .with_secrets(["key".to_owned()].into());
    let node = keyed("key");
    registry.add_node(node.clone(), origin()).unwrap();
    assert_eq!(registry.list().nodes[0].state, Status::Pending);
    assert!(registry.nodes_ready().is_empty());
    let request = registry.list().requests.remove(0);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![node]);
}

#[test]
fn a_config_node_edited_through_the_socket_loses_the_permissive_exemption() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state).with_permissive(true);
    registry
        .add_node(cloud("https://api.example.com/v1"), config_origin())
        .unwrap();
    assert_eq!(registry.nodes_ready().len(), 1);
    let edited = cloud("https://other.example.com/v1");
    registry.add_node(edited, origin()).unwrap();
    assert!(registry.nodes_ready().is_empty());
}

#[test]
fn the_strict_registry_has_no_taint() {
    let state = TempDir::new().unwrap();
    let registry = open(&state);
    assert!(registry.taint().is_empty());
    assert!(registry.list().taint.is_empty());
}

#[test]
fn every_audit_line_of_a_permissive_registry_carries_the_taint() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state).with_permissive(true);
    registry.add_node(local(), origin()).unwrap();
    let request = registry.list().requests.remove(0);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    let text = fs::read_to_string(state.path().join("drivers/audit.jsonl")).unwrap();
    let lines: Vec<grusmi_abi::registry::AuditLine> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|line| line.taint == ["permissive"]));
}

#[test]
fn a_node_naming_an_unknown_secret_is_refused() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state).with_secrets(["key".to_owned()].into());
    let error = registry
        .add_node(keyed("nope"), origin())
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown secret `nope`"), "{error}");
    assert!(registry.list().nodes.is_empty());
    assert!(registry.list().requests.is_empty());
    let entry = registry.add_node(keyed("key"), origin()).unwrap();
    assert_eq!(entry.state, Status::Pending);
}

#[test]
fn approving_a_node_checks_its_secrets_again() {
    let state = TempDir::new().unwrap();
    let request = {
        let mut registry = open(&state).with_secrets(["key".to_owned()].into());
        registry.add_node(keyed("key"), origin()).unwrap();
        registry.list().requests[0].clone()
    };
    let mut registry = open(&state);
    let error = registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown secret `key`"), "{error}");
    assert!(registry.nodes_ready().is_empty());
    assert_eq!(registry.list().nodes[0].state, Status::Pending);
}

#[test]
fn a_degraded_node_is_not_ready_until_it_is_cleared() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    registry
        .add_node(cloud("http://127.0.0.1:1/v1"), origin())
        .unwrap();
    let request = registry.list().requests[0].clone();
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    assert_eq!(names(registry.nodes_ready()), ["cloud"]);

    registry.mark_degraded("cloud", "the secret `key` is not available");
    assert!(registry.nodes_ready().is_empty());
    let entry = registry.list().nodes[0].clone();
    assert_eq!(entry.state, Status::Approved);
    assert_eq!(
        entry.degraded.as_deref(),
        Some("the secret `key` is not available")
    );
    assert!(
        !fs::read_to_string(state.path().join("drivers/nodes/cloud.json"))
            .unwrap()
            .contains("degraded")
    );

    registry.clear_degraded();
    assert_eq!(names(registry.nodes_ready()), ["cloud"]);
    assert_eq!(registry.list().nodes[0].degraded, None);
}

fn lowered(node: &NodeManifest) -> NodeManifest {
    let mut node = node.clone();
    node.max_confidentiality = Confidentiality::Public;
    node
}

fn approved_local(registry: &mut Registry) -> NodeManifest {
    let node = local();
    registry.add_node(node.clone(), origin()).unwrap();
    let request = registry.list().requests.remove(0);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    node
}

fn daemon_client() -> Client {
    Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmid".to_owned()),
    }
}

fn grusmi_only() -> grusmi_abi::registry::ApprovalPolicy {
    grusmi_abi::registry::ApprovalPolicy {
        channels: BTreeMap::from([(
            Channel::Grusmi,
            [RequestKind::Driver, RequestKind::Node].into(),
        )]),
    }
}

#[test]
fn a_pending_change_never_deactivates_the_approved_version() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let node = approved_local(&mut registry);
    let change = lowered(&node);
    let entry = registry.add_node(change.clone(), origin()).unwrap();
    assert_eq!(entry.state, Status::Pending);
    assert_eq!(entry.approved_digest, Some(node.digest()));
    assert_eq!(registry.nodes_ready(), vec![node.clone()]);
    assert_eq!(open(&state).nodes_ready(), vec![node]);
}

#[test]
fn approving_a_newer_digest_replaces_the_one_in_force() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let node = approved_local(&mut registry);
    let change = lowered(&node);
    registry.add_node(change.clone(), origin()).unwrap();
    let request = registry.list().requests.remove(0);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![change.clone()]);
    assert_eq!(open(&state).nodes_ready(), vec![change]);
}

#[test]
fn revoking_the_approved_digest_stops_the_node_even_with_a_newer_pending_one() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let node = approved_local(&mut registry);
    registry.add_node(lowered(&node), origin()).unwrap();
    registry.revoke(&node.digest(), &operator()).unwrap();
    assert!(registry.nodes_ready().is_empty());
    assert!(open(&state).nodes_ready().is_empty());
}

#[test]
fn a_revoked_pending_change_leaves_the_approved_version_running() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let node = approved_local(&mut registry);
    let change = lowered(&node);
    registry.add_node(change.clone(), origin()).unwrap();
    registry.revoke(&change.digest(), &operator()).unwrap();
    assert_eq!(registry.list().nodes[0].state, Status::Revoked);
    assert_eq!(registry.nodes_ready(), vec![node]);
}

#[test]
fn putting_the_approved_manifest_back_drops_the_stale_request() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let node = approved_local(&mut registry);
    registry.add_node(lowered(&node), origin()).unwrap();
    assert_eq!(registry.list().requests.len(), 1);
    let entry = registry.add_node(node.clone(), origin()).unwrap();
    assert_eq!(entry.state, Status::Approved);
    assert!(registry.list().requests.is_empty());
    assert_eq!(registry.nodes_ready(), vec![node]);
}

#[test]
fn config_edits_are_approved_through_the_config_channel() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state);
    let first = local();
    registry
        .sync_config_nodes(std::slice::from_ref(&first), daemon_client())
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![first.clone()]);
    let edited = lowered(&first);
    registry
        .sync_config_nodes(std::slice::from_ref(&edited), daemon_client())
        .unwrap();
    assert_eq!(registry.list().nodes[0].state, Status::Approved);
    assert_eq!(registry.nodes_ready(), vec![edited]);
    assert!(registry.list().requests.is_empty());
}

#[test]
fn config_edits_stay_pending_when_the_policy_drops_config_and_the_approved_digest_keeps_running() {
    let state = TempDir::new().unwrap();
    let mut registry = open(&state).with_policy(grusmi_only());
    let first = local();
    registry
        .sync_config_nodes(std::slice::from_ref(&first), daemon_client())
        .unwrap();
    assert!(registry.nodes_ready().is_empty());
    let request = registry.list().requests.remove(0);
    registry
        .approve(&request.id, &request.digest, &operator())
        .unwrap();
    assert_eq!(registry.nodes_ready(), vec![first.clone()]);
    let edited = lowered(&first);
    registry
        .sync_config_nodes(std::slice::from_ref(&edited), daemon_client())
        .unwrap();
    assert_eq!(registry.list().nodes[0].state, Status::Pending);
    assert_eq!(registry.list().requests.len(), 1);
    assert_eq!(registry.nodes_ready(), vec![first]);
}

#[test]
fn the_operations_on_offer_come_from_the_drivers_of_the_present_nodes() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    registry.install(&read(&dir), origin()).unwrap();
    registry.add_node(local(), origin()).unwrap();
    assert!(registry.offered_ops().is_empty());
    let device = |name: &str, driver: &str| NodeManifest {
        name: name.to_owned(),
        driver: driver.to_owned(),
        class: DriverClass::Device,
        settings: BTreeMap::from([("root".to_owned(), "/docs".to_owned())]),
        network: Vec::new(),
        core: None,
        ..local()
    };
    registry
        .add_node(device("gadget", "acme.thing"), origin())
        .unwrap();
    registry
        .add_node(device("docs", "files"), origin())
        .unwrap();
    assert_eq!(
        registry.offered_ops().into_iter().collect::<Vec<_>>(),
        [
            "copy.list",
            "copy.read",
            "copy.write",
            "docs.compare",
            "docs.copy",
            "docs.list",
            "docs.read",
            "docs.write",
            "gadget.read"
        ]
    );
    registry.remove_node("gadget", &origin()).unwrap();
    assert!(!registry.offered_ops().contains("gadget.read"));
}

#[test]
fn a_driver_with_an_invalid_manifest_is_not_installed() {
    let state = TempDir::new().unwrap();
    let source = TempDir::new().unwrap();
    let dir = package(source.path(), "acme.thing", "binary-v1");
    let mut registry = open(&state);
    let undeclared = "driver `acme.thing`: `thing.read` is of class commit, like any operation that declares no class, and must declare its destinations";
    let effectful = "driver `acme.thing`: `thing.read` is of class observe and cannot have effects";
    for (written, changed, problem) in [
        ("class = \"observe\"\n", "", undeclared),
        ("effects = false", "effects = true", effectful),
    ] {
        let manifest = driver_toml("acme.thing").replace(written, changed);
        fs::write(dir.join("driver.toml"), manifest).unwrap();
        let refused = registry.install(&read(&dir), origin()).unwrap_err();
        assert_eq!(refused.to_string(), problem);
        assert!(registry.list().drivers.is_empty());
    }
}
