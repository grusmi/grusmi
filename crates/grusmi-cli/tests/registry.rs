use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use clap::Parser;
use grusmi_abi::control::{
    Call, Client, DIGEST_MISMATCH, Request as RpcRequest, Response, RpcError,
};
use grusmi_abi::registry::{
    Builtin, Channel, DriverEntry, DriverState, FileEntry, NodeEntry, ProcessView, RegistryView,
    Request, RequestKind, Status,
};
use grusmi_abi::{
    Confidentiality, CoreProperties, DriverClass, Feature, FileFence, Isolation, NodeManifest,
    PackageContents,
};
use grusmi_cli::{
    Cli, Command, Context, ErrorCode, Failure, NodeCommand, execute, node_approval_view, node_diff,
    node_text,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

fn node(base_url: &str) -> NodeManifest {
    NodeManifest {
        name: "cloud".to_owned(),
        driver: "openai".to_owned(),
        class: DriverClass::Core,
        max_confidentiality: Confidentiality::Public,
        settings: BTreeMap::from([
            ("base_url".to_owned(), base_url.to_owned()),
            ("model".to_owned(), "big".to_owned()),
        ]),
        secrets: vec!["cloud-key".to_owned()],
        network: vec!["api.example.com".to_owned()],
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

fn pending_view(manifest: &NodeManifest, approved: Option<&NodeManifest>) -> RegistryView {
    let digest = manifest.digest();
    RegistryView {
        builtin: vec![Builtin {
            name: "files".to_owned(),
            digest: "f".repeat(64),
        }],
        drivers: vec![DriverEntry {
            name: "acme.thing".to_owned(),
            manifest: grusmi_abi::device::Manifest {
                driver: "acme.thing".to_owned(),
                version: 2,
                class: DriverClass::Device,
                abi: vec![1],
                flags: Vec::new(),
                ops: Vec::new(),
            },
            binary: "bin/driver".to_owned(),
            files: vec![FileEntry {
                path: "bin/driver".to_owned(),
                sha256: "a".repeat(64),
            }],
            tree_digest: "b".repeat(64),
            state: Status::Pending,
            approved_digest: None,
            approved: None,
        }],
        nodes: vec![NodeEntry {
            manifest: manifest.clone(),
            digest: digest.clone(),
            state: Status::Pending,
            approved_digest: approved.map(NodeManifest::digest),
            approved: approved.cloned(),
            origin: Channel::Grusmi,
            degraded: None,
            process: None,
        }],
        requests: vec![
            Request {
                id: format!("node-cloud-{}", &digest[..12]),
                kind: RequestKind::Node,
                name: "cloud".to_owned(),
                digest,
                previous_digest: approved.map(NodeManifest::digest),
                requested_by: Client {
                    uid: 1000,
                    exe: Some("/bin/agent".to_owned()),
                },
                created_ms: 1,
            },
            Request {
                id: format!("driver-acme.thing-{}", "b".repeat(12)),
                kind: RequestKind::Driver,
                name: "acme.thing".to_owned(),
                digest: "b".repeat(64),
                previous_digest: None,
                requested_by: Client {
                    uid: 1000,
                    exe: Some("/bin/agent".to_owned()),
                },
                created_ms: 1,
            },
        ],
        revoked: Vec::new(),
        taint: Vec::new(),
    }
}

fn mismatch(id: u64) -> Response {
    Response::error(
        json!(id),
        RpcError::new(DIGEST_MISMATCH, "the digest does not match"),
    )
}

const NODE_GAP: &str = "profile `p`: rule `r` names `cloud.read`, which no node offers";

const LISTING: &str = "binary = \"bin/driver\"\nfiles = [\"data/table\", \"bin/driver\"]\n";

fn write_package(folder: &Path) {
    for (path, content) in [
        ("driver.toml", LISTING),
        ("bin/driver", "binary"),
        ("data/table", "table"),
        ("notes.txt", "not listed"),
    ] {
        let path = folder.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

fn contents() -> PackageContents {
    let mut package = PackageContents::default();
    for (path, content) in [
        ("driver.toml", LISTING),
        ("bin/driver", "binary"),
        ("data/table", "table"),
    ] {
        package.add(path, content.as_bytes().to_vec()).unwrap();
    }
    package
}

#[test]
fn only_the_regular_files_a_package_lists_leave_the_folder() {
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("pkg");
    write_package(&folder);
    assert_eq!(grusmi_cli::read_package(&folder), Ok(contents()));

    fs::write(dir.path().join("secret"), "secret").unwrap();
    fs::create_dir(folder.join("folder")).unwrap();
    std::os::unix::fs::symlink("../secret", folder.join("link")).unwrap();
    std::os::unix::fs::symlink("..", folder.join("up")).unwrap();
    std::os::unix::fs::symlink(".", folder.join("same")).unwrap();
    for (path, expected) in [
        ("link", "`link` must be a regular file"),
        ("up/secret", "`up/secret` must be a regular file"),
        ("same/notes.txt", "`same/notes.txt` must be a regular file"),
        (
            "bin//driver",
            "`bin//driver` must be a relative path inside",
        ),
        (
            "bin/./driver",
            "`bin/./driver` must be a relative path inside",
        ),
        ("../secret", "`../secret` must be a relative path inside"),
        (
            "/etc/hostname",
            "`/etc/hostname` must be a relative path inside",
        ),
        ("folder", "`folder` must be a regular file"),
        ("missing", "cannot read `missing` in the package"),
    ] {
        fs::write(folder.join("driver.toml"), format!("binary = {path:?}\n")).unwrap();
        let failure = grusmi_cli::read_package(&folder).unwrap_err();
        assert_eq!(failure.code, ErrorCode::Usage);
        assert!(failure.message.contains(expected), "{}", failure.message);
    }
}

#[test]
fn a_package_that_is_too_large_is_refused_before_it_is_read_whole() {
    let dir = TempDir::new().unwrap();
    write_package(dir.path());
    let huge = fs::File::create(dir.path().join("bin/driver")).unwrap();
    huge.set_len(1 << 40).unwrap();
    let failure = grusmi_cli::read_package(dir.path()).unwrap_err();
    assert!(
        failure
            .message
            .contains("at most 64 MiB and `bin/driver` does not fit"),
        "{}",
        failure.message
    );
}

fn daemon(socket: &Path, view: RegistryView, refuse: bool) -> JoinHandle<Vec<Call>> {
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let request = RpcRequest::parse(&line).unwrap();
            let reply = match &request.call {
                Call::Registry => Response::result(request.id, json!(view)),
                Call::Requests => Response::result(request.id, json!(view.requests)),
                Call::NodeAdd {
                    approve: Some(given),
                    manifest,
                } if *given != manifest.digest() => mismatch(request.id),
                Call::NodeAdd { manifest, approve } => Response::result(
                    request.id,
                    json!({
                        "manifest": manifest,
                        "digest": manifest.digest(),
                        "state": if approve.is_some() { "approved" } else { "pending" },
                        "approved_digest": approve,
                        "origin": "grusmi"
                    }),
                ),
                Call::DriverInstall {
                    approve: Some(given),
                    ..
                } if *given != view.requests[1].digest => mismatch(request.id),
                Call::DriverInstall { .. } => {
                    Response::result(request.id, json!(view.requests[1].clone()))
                }
                Call::NodeRemove { .. } if !refuse => {
                    Response::result(request.id, json!({ "warnings": [NODE_GAP] }))
                }
                _ if refuse => Response::error(
                    json!(request.id),
                    RpcError::new(
                        -32_003,
                        "the `grusmi` channel is not allowed to decide on a node request",
                    ),
                ),
                _ => Response::result(request.id, json!({})),
            };
            writer
                .write_all(format!("{}\n", reply.to_line()).as_bytes())
                .await
                .unwrap();
            seen.push(request.call);
        }
        seen
    })
}

async fn run(
    args: &[impl AsRef<str>],
    socket: &Path,
    terminal: bool,
    input: &str,
) -> (Result<u8, Failure>, String) {
    let cli =
        Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().map(|arg| arg.as_ref())))
            .unwrap();
    let mut out = Vec::new();
    let mut cursor = Cursor::new(input.as_bytes().to_vec());
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.to_path_buf(),
        json: cli.json,
        terminal,
        display: grusmi_cli::Display::default(),
        input: &mut cursor,
    };
    let result = execute(cli.command, context, &mut out, &mut std::io::sink()).await;
    (result, String::from_utf8(out).unwrap())
}

fn approve(name: &str, digest: Option<&str>) -> Vec<String> {
    let mut args = vec!["node".to_owned(), "approve".to_owned(), name.to_owned()];
    if let Some(digest) = digest {
        args.extend(["--digest".to_owned(), digest.to_owned()]);
    }
    args
}

fn listed(out: &str, key: &str) -> Vec<Value> {
    let value: Value = serde_json::from_str(out).unwrap();
    assert_eq!(value["schema"], json!(1), "{out}");
    serde_json::from_value(value[key].clone()).unwrap()
}

#[tokio::test]
async fn approve_without_a_terminal_requires_a_digest() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&approve("cloud", None), &socket, false, "y\n").await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code.exit(), 2);
    assert!(failure.message.contains("--digest"), "{}", failure.message);
    assert!(
        failure.message.contains("grusmi node list --json"),
        "{}",
        failure.message
    );
    assert!(out.is_empty(), "{out}");
    server.abort();
}

#[tokio::test]
async fn approve_without_a_terminal_sends_the_given_digest() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let digest = manifest.digest();
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&approve("cloud", Some(&digest)), &socket, false, "").await;
    assert_eq!(result.unwrap(), 0, "{out}");
    assert!(out.contains("node cloud approved"), "{out}");
    let seen = server.await.unwrap_or_default();
    assert_eq!(
        seen,
        vec![
            Call::Registry,
            Call::RequestApprove {
                id: format!("node-cloud-{}", &digest[..12]),
                digest,
            }
        ]
    );
}

#[tokio::test]
async fn approve_without_a_terminal_never_asks_a_question() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let digest = manifest.digest();
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&approve("cloud", Some(&digest)), &socket, false, "n\n").await;
    assert_eq!(result.unwrap(), 0);
    assert!(!out.contains("[y/N]"), "{out}");
    assert!(!out.contains("Approve"), "{out}");
}

#[tokio::test]
async fn approve_with_a_terminal_shows_the_request_and_sends_the_shown_digest() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let digest = manifest.digest();
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&approve("cloud", None), &socket, true, "y\n").await;
    assert_eq!(result.unwrap(), 0, "{out}");
    assert!(out.contains("openai"), "{out}");
    assert!(out.contains("public"), "{out}");
    assert!(out.contains("api.example.com"), "{out}");
    assert!(out.contains("cloud-key"), "{out}");
    assert!(out.contains("[y/N]"), "{out}");
    assert!(out.contains(&digest), "{out}");
    let seen = server.await.unwrap_or_default();
    assert_eq!(
        seen.last(),
        Some(&Call::RequestApprove {
            id: format!("node-cloud-{}", &digest[..12]),
            digest,
        })
    );
}

#[tokio::test]
async fn declining_at_the_prompt_leaves_it_pending() {
    let dir = TempDir::new().unwrap();
    let manifest = node("https://api.example.com/v1");
    for (index, answer) in ["n\n", "\n", "maybe\n", ""].iter().enumerate() {
        let socket = dir.path().join(format!("grusmi-{index}.sock"));
        let server = daemon(&socket, pending_view(&manifest, None), false);
        let (result, out) = run(&approve("cloud", None), &socket, true, answer).await;
        let failure = result.unwrap_err();
        assert_eq!(
            failure.code,
            ErrorCode::PendingApproval,
            "{answer:?}: {out}"
        );
        assert_eq!(failure.code.exit(), 3);
        let seen = server.await.unwrap_or_default();
        assert!(
            seen.iter()
                .all(|call| !matches!(call, Call::RequestApprove { .. })),
            "{seen:?}"
        );
    }
}

#[tokio::test]
async fn a_digest_that_differs_from_the_shown_one_is_a_usage_error_on_a_terminal() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, _) = run(
        &approve("cloud", Some(&"0".repeat(64))),
        &socket,
        true,
        "y\n",
    )
    .await;
    assert_eq!(result.unwrap_err().code.exit(), 2);
    let seen = server.await.unwrap_or_default();
    assert!(
        seen.iter()
            .all(|call| !matches!(call, Call::RequestApprove { .. }))
    );
}

#[tokio::test]
async fn a_refusal_from_the_daemon_exits_with_one() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let digest = manifest.digest();
    let _server = daemon(&socket, pending_view(&manifest, None), true);
    let (result, _) = run(&approve("cloud", Some(&digest)), &socket, false, "").await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code.exit(), 1);
    assert!(
        failure.message.contains("not allowed to decide"),
        "{}",
        failure.message
    );
}

#[tokio::test]
async fn approving_a_node_without_a_request_is_not_found() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, _) = run(&approve("ghost", Some(&"0".repeat(64))), &socket, false, "").await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::NotFound);
    assert_eq!(failure.code.exit(), 1);
    assert!(failure.message.contains("ghost"), "{}", failure.message);
}

#[tokio::test]
async fn node_list_json_includes_state_and_digest() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&["node", "list", "--json"], &socket, false, "").await;
    assert_eq!(result.unwrap(), 0);
    let rows = listed(&out, "nodes");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "cloud");
    assert_eq!(rows[0]["state"], "pending");
    assert_eq!(rows[0]["digest"], json!(manifest.digest()));
    assert_eq!(rows[0]["driver"], "openai");
    assert_eq!(rows[0]["max_confidentiality"], "public");
    assert_eq!(
        rows[0]["request"],
        json!(format!("node-cloud-{}", &manifest.digest()[..12]))
    );
}

#[tokio::test]
async fn node_list_prints_a_table() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&["node", "list"], &socket, false, "").await;
    assert_eq!(result.unwrap(), 0);
    assert!(out.starts_with("NAME"), "{out}");
    assert!(out.contains("cloud"), "{out}");
    assert!(out.contains("pending"), "{out}");
    assert!(out.contains(&manifest.digest()[..12]), "{out}");
}

#[tokio::test]
async fn a_degraded_node_is_listed_with_its_reason() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let mut view = pending_view(&manifest, Some(&manifest));
    view.nodes[0].state = Status::Approved;
    view.nodes[0].degraded = Some("the secret `key` is not available".to_owned());
    let _server = daemon(&socket, view.clone(), false);
    let (result, out) = run(&["node", "list", "--json"], &socket, false, "").await;
    assert_eq!(result.unwrap(), 0);
    let rows = listed(&out, "nodes");
    assert_eq!(rows[0]["degraded"], "the secret `key` is not available");
    let _server = daemon(&dir.path().join("second.sock"), view, false);
    let (result, out) = run(
        &["node", "list"],
        &dir.path().join("second.sock"),
        false,
        "",
    )
    .await;
    assert_eq!(result.unwrap(), 0);
    assert!(out.contains("degraded"), "{out}");
}

#[tokio::test]
async fn driver_list_json_lists_builtin_and_installed_drivers() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&["driver", "list", "--json"], &socket, false, "").await;
    assert_eq!(result.unwrap(), 0);
    let rows = listed(&out, "drivers");
    let states: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| {
            (
                row["name"].as_str().unwrap(),
                row["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(states, [("files", "builtin"), ("acme.thing", "pending")]);
    assert_eq!(rows[1]["digest"], json!("b".repeat(64)));
    assert_eq!(rows[1]["nodes"], json!([]));
    assert!(rows[1]["request"].is_string());
}

#[tokio::test]
async fn driver_list_names_the_nodes_of_each_driver() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let mut manifest = node("https://api.example.com/v1");
    manifest.driver = "acme.thing".to_owned();
    let view = pending_view(&manifest, None);
    let _server = daemon(&socket, view, false);
    let (result, out) = run(&["driver", "list"], &socket, false, "").await;
    assert_eq!(result, Ok(0), "{out}");
    let row = out
        .lines()
        .find(|line| line.starts_with("acme.thing"))
        .unwrap();
    assert!(row.contains(" cloud "), "{out}");
}

#[tokio::test]
async fn node_show_describes_the_process_of_the_driver() {
    let dir = TempDir::new().unwrap();
    let process = |state, generation, pid, fence, reason: Option<&str>| ProcessView {
        state,
        generation,
        pid,
        fence,
        reason: reason.map(str::to_owned),
    };
    let landlock = Some(FileFence::Landlock { abi: 10 });
    for (index, (process, line)) in [
        (
            process(DriverState::Ready, 2, Some(4312), landlock, None),
            "ready, generation 2, pid 4312, landlock (abi 10)",
        ),
        (
            process(DriverState::Idle, 0, None, None, None),
            "not started, it starts on first use",
        ),
        (
            process(
                DriverState::Waiting,
                1,
                None,
                None,
                Some("killed by signal 9"),
            ),
            "waiting, generation 1: killed by signal 9",
        ),
        (
            process(DriverState::Degraded, 5, None, None, Some("limits: no")),
            "degraded, generation 5: limits: no",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut view = pending_view(&node("https://api.example.com/v1"), None);
        view.nodes[0].process = Some(process.clone());
        let socket = dir.path().join(format!("text-{index}.sock"));
        let _server = daemon(&socket, view.clone(), false);
        let (_, out) = run(&["node", "show", "cloud"], &socket, false, "").await;
        assert!(
            out.contains(&format!("  process:             {line}\n")),
            "{out}"
        );
        let socket = dir.path().join(format!("json-{index}.sock"));
        let _server = daemon(&socket, view, false);
        let (_, out) = run(&["--json", "node", "show", "cloud"], &socket, false, "").await;
        let printed: Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(printed["node"]["process"], json!(process));
    }
}

#[tokio::test]
async fn node_add_without_a_terminal_leaves_it_pending() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let file = dir.path().join("cloud.toml");
    fs::write(
        &file,
        "name = \"cloud\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\nsecrets = [\"cloud-key\"]\nnetwork = [\"api.example.com\"]\n\n[settings]\nbase_url = \"https://api.example.com/v1\"\nmodel = \"big\"\n\n[core]\n",
    )
    .unwrap();
    let (result, out) = run(&["node", "add", file.to_str().unwrap()], &socket, false, "").await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::PendingApproval, "{out}");
    assert_eq!(failure.code.exit(), 3);
    assert_eq!(failure.data["digest"], json!(manifest.digest()));
    assert_eq!(failure.data["kind"], json!("node"));
    assert_eq!(
        failure.hint.as_deref(),
        Some(
            format!(
                "approve with: grusmi node add {} --digest {}",
                file.display(),
                manifest.digest()
            )
            .as_str()
        )
    );
    let seen = server.await.unwrap_or_default();
    assert_eq!(
        seen,
        vec![
            Call::NodeAdd {
                manifest: Box::new(manifest),
                approve: None,
            },
            Call::Registry,
        ]
    );
}

#[tokio::test]
async fn node_add_on_a_terminal_shows_the_diff_and_approves() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let approved = node("https://api.example.com/v1");
    let changed = node("https://evil.example.com/v1");
    let file = dir.path().join("cloud.toml");
    fs::write(&file, toml::to_string(&changed).unwrap()).unwrap();
    let server = daemon(&socket, pending_view(&changed, Some(&approved)), false);
    let (result, out) = run(
        &["node", "add", file.to_str().unwrap()],
        &socket,
        true,
        "y\n",
    )
    .await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.contains("settings.base_url"), "{out}");
    assert!(out.contains("https://evil.example.com/v1"), "{out}");
    assert!(out.contains("[y/N]"), "{out}");
    let digest = changed.digest();
    let seen = server.await.unwrap_or_default();
    assert_eq!(
        seen.last(),
        Some(&Call::RequestApprove {
            id: format!("node-cloud-{}", &digest[..12]),
            digest,
        })
    );
}

#[tokio::test]
async fn node_add_with_the_digest_approves_in_the_same_call() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let file = dir.path().join("cloud.toml");
    fs::write(&file, toml::to_string(&manifest).unwrap()).unwrap();
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let digest = manifest.digest();
    let (result, out) = run(
        &[
            "--json",
            "node",
            "add",
            file.to_str().unwrap(),
            "--digest",
            &digest,
        ],
        &socket,
        false,
        "",
    )
    .await;
    assert_eq!(result, Ok(0), "{out}");
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(printed["schema"], json!(1));
    assert_eq!(printed["kind"], json!("node"));
    assert_eq!(printed["state"], json!("approved"));
    assert_eq!(printed["digest"], json!(digest));
    assert_eq!(
        server.await.unwrap_or_default(),
        vec![Call::NodeAdd {
            manifest: Box::new(manifest),
            approve: Some(digest),
        }]
    );
}

#[tokio::test]
async fn node_show_prints_the_manifest_and_state() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&["node", "show", "cloud"], &socket, false, "").await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.starts_with("node cloud (pending)"), "{out}");
    assert!(out.contains("openai"), "{out}");
    assert!(out.contains("api.example.com"), "{out}");
    assert!(out.contains(&manifest.digest()), "{out}");
    let socket = dir.path().join("json.sock");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&["--json", "node", "show", "cloud"], &socket, false, "").await;
    assert_eq!(result, Ok(0), "{out}");
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(printed["node"]["state"], json!("pending"));
    assert_eq!(printed["node"]["manifest"]["name"], json!("cloud"));
    let socket = dir.path().join("missing.sock");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, _) = run(&["node", "show", "ghost"], &socket, false, "").await;
    assert_eq!(result.unwrap_err().code, ErrorCode::NotFound);
}

#[tokio::test]
async fn node_show_says_where_a_rule_comes_from() {
    let dir = TempDir::new().unwrap();
    let cases = [
        (
            "https://api.example.com/v1",
            vec![],
            "api.example.com:443 (from base_url)",
            json!(["api.example.com:443"]),
            json!("base_url"),
        ),
        (
            "http://localhost:11434/v1",
            vec![],
            "localhost:11434 (private) (from base_url)",
            json!(["localhost:11434"]),
            json!("base_url"),
        ),
        (
            "http://ollama.lan:11434/v1",
            vec!["ollama.lan:11434/private", "api.example.com"],
            "ollama.lan:11434 (private), api.example.com:443",
            json!(["ollama.lan:11434/private", "api.example.com:443"]),
            Value::Null,
        ),
    ];
    for (index, (base_url, network, line, rules, from)) in cases.into_iter().enumerate() {
        let mut manifest = node(base_url);
        manifest.network = network.into_iter().map(str::to_owned).collect();
        let line = format!("  network:             {line}\n");
        let view = pending_view(&manifest, None);
        let approval = node_approval_view(&view.nodes[0], &view.requests[0]);
        assert!(approval.contains(&line), "{approval}");

        let socket = dir.path().join(format!("text-{index}.sock"));
        let _server = daemon(&socket, view.clone(), false);
        let (result, out) = run(&["node", "show", "cloud"], &socket, false, "").await;
        assert_eq!(result, Ok(0), "{out}");
        assert!(out.contains(&line), "{out}");

        let socket = dir.path().join(format!("json-{index}.sock"));
        let _server = daemon(&socket, view, false);
        let (result, out) = run(&["--json", "node", "show", "cloud"], &socket, false, "").await;
        assert_eq!(result, Ok(0), "{out}");
        let printed: Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(printed["node"]["network_rules"], rules);
        assert_eq!(printed["node"]["network_from"], from);
        assert_eq!(
            printed["node"]["manifest"]["network"],
            json!(manifest.network)
        );
    }
}

#[test]
fn a_node_without_rules_reaches_nothing() {
    let mut manifest = node("https://api.example.com/v1");
    manifest.driver = "acme.core".to_owned();
    manifest.network.clear();
    let text = node_text(&pending_view(&manifest, None).nodes[0], None);
    assert!(text.contains("  network:             (none)\n"), "{text}");
}

#[test]
fn a_network_that_cannot_be_read_is_shown_as_it_is() {
    let mut manifest = node("https://api.example.com/v1");
    manifest.network = vec!["*.example.com".to_owned()];
    let text = node_text(&pending_view(&manifest, None).nodes[0], None);
    assert!(
        text.contains(
            "  network:             *.example.com (invalid: node \"cloud\": network entry"
        ),
        "{text}"
    );
}

#[tokio::test]
async fn node_remove_sends_the_name() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&["--json", "node", "remove", "cloud"], &socket, false, "").await;
    assert_eq!(result, Ok(0), "{out}");
    let printed: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        printed["removed"],
        json!({ "kind": "node", "name": "cloud", "warnings": [NODE_GAP] })
    );
    assert_eq!(
        server.await.unwrap_or_default(),
        vec![Call::NodeRemove {
            name: "cloud".to_owned(),
        }]
    );
    let socket = dir.path().join("text.sock");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (_, out) = run(&["node", "remove", "cloud"], &socket, false, "").await;
    assert_eq!(out, format!("warning: {NODE_GAP}\nnode cloud removed\n"));
}

#[tokio::test]
async fn driver_show_lists_the_files_and_driver_remove_sends_the_name() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let _server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&["driver", "show", "acme.thing"], &socket, false, "").await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.contains("bin/driver"), "{out}");
    assert!(out.contains(&"b".repeat(64)), "{out}");
    let socket = dir.path().join("remove.sock");
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, _) = run(&["driver", "remove", "acme.thing"], &socket, false, "").await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        server.await.unwrap_or_default(),
        vec![Call::DriverRemove {
            name: "acme.thing".to_owned(),
        }]
    );
}

#[tokio::test]
async fn node_add_rejects_a_file_without_max_confidentiality_as_a_usage_error() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = dir.path().join("cloud.toml");
    fs::write(
        &file,
        "name = \"cloud\"\ndriver = \"openai\"\nclass = \"core\"\n",
    )
    .unwrap();
    let (result, _) = run(&["node", "add", file.to_str().unwrap()], &socket, false, "").await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code.exit(), 2);
    assert!(
        failure.message.contains("max_confidentiality"),
        "{}",
        failure.message
    );
}

#[tokio::test]
async fn node_deny_reaches_the_daemon_with_the_request_id() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let digest = manifest.digest();
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let (result, out) = run(&["node", "deny", "cloud"], &socket, false, "").await;
    assert_eq!(result.unwrap(), 0, "{out}");
    assert!(out.contains("node cloud denied"), "{out}");
    let seen = server.await.unwrap_or_default();
    assert_eq!(
        seen,
        vec![
            Call::Registry,
            Call::RequestDeny {
                id: format!("node-cloud-{}", &digest[..12]),
            },
        ]
    );
}

#[tokio::test]
async fn driver_revoke_sends_the_digest_and_reports_it_as_json() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let digest = "c".repeat(64);
    let (result, out) = run(&["driver", "revoke", &digest, "--json"], &socket, false, "").await;
    assert_eq!(result.unwrap(), 0, "{out}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(answer["schema"], json!(1));
    assert_eq!(answer["revoked"], json!("c".repeat(64)));
    let seen = server.await.unwrap_or_default();
    assert_eq!(
        seen,
        vec![Call::Revoke {
            digest: "c".repeat(64),
        }]
    );
}

#[tokio::test]
async fn driver_install_without_a_terminal_says_how_to_approve() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let package = dir.path().join("pkg");
    write_package(&package);
    let (result, _) = run(
        &["driver", "install", package.to_str().unwrap()],
        &socket,
        false,
        "",
    )
    .await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::PendingApproval);
    assert_eq!(failure.data["name"], json!("acme.thing"));
    assert_eq!(
        failure.hint.as_deref(),
        Some(
            format!(
                "approve with: grusmi driver install {} --digest {}",
                package.display(),
                "b".repeat(64)
            )
            .as_str()
        )
    );
    let seen = server.await.unwrap_or_default();
    assert_eq!(
        seen[0],
        Call::DriverInstall {
            package: contents(),
            approve: None,
        }
    );
}

#[tokio::test]
async fn driver_install_with_the_digest_approves_in_the_same_call() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let manifest = node("https://api.example.com/v1");
    let server = daemon(&socket, pending_view(&manifest, None), false);
    let package = dir.path().join("pkg");
    write_package(&package);
    let digest = "b".repeat(64);
    let (result, out) = run(
        &[
            "driver",
            "install",
            package.to_str().unwrap(),
            "--digest",
            &digest,
        ],
        &socket,
        false,
        "",
    )
    .await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.contains("driver acme.thing approved"), "{out}");
    assert_eq!(
        server.await.unwrap_or_default(),
        vec![Call::DriverInstall {
            package: contents(),
            approve: Some(digest),
        }]
    );
}

#[tokio::test]
async fn driver_install_with_the_digest_of_an_approved_driver_exits_with_zero() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let digest = "b".repeat(64);
    let listener = UnixListener::bind(&socket).unwrap();
    let answered = digest.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let line = lines.next_line().await.unwrap().unwrap();
        let request = RpcRequest::parse(&line).unwrap();
        let reply = Response::result(
            request.id,
            json!({ "name": "acme.thing", "digest": answered, "state": "approved" }),
        );
        writer
            .write_all(format!("{}\n", reply.to_line()).as_bytes())
            .await
            .unwrap();
        request.call
    });
    let package = dir.path().join("pkg");
    write_package(&package);

    let (result, out) = run(
        &[
            "driver",
            "install",
            package.to_str().unwrap(),
            "--digest",
            &digest,
        ],
        &socket,
        false,
        "",
    )
    .await;

    assert_eq!(result, Ok(0), "{out}");
    assert!(out.contains("driver acme.thing approved"), "{out}");
    assert!(matches!(
        server.await.unwrap(),
        Call::DriverInstall {
            approve: Some(_),
            ..
        }
    ));
}

#[test]
fn the_approval_view_shows_the_field_diff() {
    let approved = node("https://api.example.com/v1");
    let mut changed = node("https://evil.example.com/v1");
    changed.max_confidentiality = Confidentiality::Confidential;
    changed.network.push("evil.example.com".to_owned());
    changed.core.as_mut().unwrap().cost.input = 9.0;
    let view = pending_view(&changed, Some(&approved));
    let entry = &view.nodes[0];
    let request = &view.requests[0];
    let text = node_approval_view(entry, request);
    assert!(text.contains("settings.base_url"), "{text}");
    assert!(text.contains("https://api.example.com/v1"), "{text}");
    assert!(text.contains("https://evil.example.com/v1"), "{text}");
    assert!(text.contains("max_confidentiality"), "{text}");
    assert!(text.contains("network"), "{text}");
    assert!(text.contains("evil.example.com"), "{text}");
    assert!(text.contains("core.cost"), "{text}");
    assert!(!text.contains("settings.model"), "{text}");
    assert!(text.contains(&changed.digest()), "{text}");
}

#[test]
fn the_approval_view_warns_about_open_files() {
    let approved = node("https://api.example.com/v1");
    let mut open = approved.clone();
    open.isolation = Isolation::WithoutFilesystem;
    let warning = "without_filesystem — if this host cannot fence files, the driver can read every file of the daemon's user";

    let view = pending_view(&open, Some(&approved));
    let text = node_approval_view(&view.nodes[0], &view.requests[0]);
    assert!(text.contains(warning), "{text}");
    assert_eq!(
        node_diff(&approved, &open),
        vec!["+ isolation: \"without_filesystem\"".to_owned()]
    );
    assert!(node_text(&view.nodes[0], None).contains(warning));

    let view = pending_view(&approved, None);
    let text = node_approval_view(&view.nodes[0], &view.requests[0]);
    assert!(!text.contains("isolation"), "{text}");
}

fn stock() -> NodeManifest {
    toml::from_str(&format!(
        r#"name = "stock"
driver = "mcp"
class = "device"
max_confidentiality = "confidential"
[settings]
place = "shelf"
[box]
image = "sha256:{0}"
run = ["stock-mcp", "/data"]
[[box.folders]]
path = "/home/you/bakery"
at = "/data"
[[ops]]
name = "count"
tool = "count"
class = "observe"
mode = "count"
phrase = "Count {{product}}"
fingerprint = "sha256:{0}"
arguments = {{ product = "{{product}}" }}
[[ops]]
name = "discard"
tool = "discard"
class = "commit"
phrase = "Discard {{product}} of {{place}}"
to = "place"
fingerprint = "sha256:{0}"
arguments = {{ product = "{{product}}" }}
"#,
        "c".repeat(64)
    ))
    .unwrap()
}

#[test]
fn the_approval_view_says_what_a_local_server_runs_and_reaches() {
    let approved = stock();
    approved.check_ops().unwrap();
    let view = pending_view(&approved, None);
    for text in [
        node_approval_view(&view.nodes[0], &view.requests[0]),
        node_text(&view.nodes[0], None),
    ] {
        for expected in [
            "  server:              in a box without network, one for each job\n",
            &format!("    image:             sha256:{}\n", "c".repeat(64)),
            "    runs:              stock-mcp /data\n",
            "    memory:            256 MiB at most\n",
            "    folder:            reads /home/you/bakery, as /data\n",
            "    stock.count  observe, sends nothing out, mode count\n",
            "    stock.discard  commit, sends nothing out, and changes shelf for good\n",
        ] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }
    }
    let mut changed = approved.clone();
    let server_box = changed.server_box.as_mut().unwrap();
    server_box.folders[0].change = true;
    server_box.run.push("--all".to_owned());
    let view = pending_view(&changed, Some(&approved));
    let text = node_approval_view(&view.nodes[0], &view.requests[0]);
    assert!(
        text.contains("changes /home/you/bakery, as /data"),
        "{text}"
    );
    let changes = text.split_once("changes since").unwrap().1;
    assert!(
        changes.contains("box.folders") && changes.contains("box.run"),
        "{text}"
    );
}

#[test]
fn a_first_approval_has_no_diff_section() {
    let fresh = node("https://api.example.com/v1");
    let view = pending_view(&fresh, None);
    let text = node_approval_view(&view.nodes[0], &view.requests[0]);
    assert!(!text.contains("changes since"), "{text}");
    assert!(text.contains("max confidentiality"), "{text}");
}

#[test]
fn the_diff_is_empty_for_identical_manifests() {
    let manifest = node("https://api.example.com/v1");
    assert!(node_diff(&manifest, &manifest).is_empty());
}

#[test]
fn the_driver_approval_view_lists_operations_files_and_changes() {
    let manifest = node("https://api.example.com/v1");
    let mut view = pending_view(&manifest, None);
    let mut entry = view.drivers.remove(0);
    entry.manifest.ops.push(grusmi_abi::device::OpSpec {
        name: "thing.read".to_owned(),
        description: "Read a thing".to_owned(),
        parameters: json!({}),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: false,
        class: grusmi_abi::device::OpClass::Observe,
        mode: None,
        destinations: Vec::new(),
        phrases: Vec::new(),
        returns: None,
    });
    entry.approved = Some(grusmi_abi::registry::ApprovedDriver {
        manifest: entry.manifest.clone(),
        files: vec![FileEntry {
            path: "bin/driver".to_owned(),
            sha256: "9".repeat(64),
        }],
    });
    let request = view.requests.remove(1);
    let text = grusmi_cli::driver_approval_view(&entry, &request);
    assert!(text.contains("acme.thing"), "{text}");
    assert!(text.contains("thing.read"), "{text}");
    assert!(text.contains("bin/driver"), "{text}");
    assert!(text.contains("~ file bin/driver"), "{text}");
    assert!(text.contains(&request.digest), "{text}");
}

#[test]
fn a_driver_shows_its_phrases_and_what_its_operations_do() {
    let mut view = pending_view(&node("https://api.example.com/v1"), None);
    let mut entry = view.drivers.remove(0);
    let request = view.requests.remove(1);
    entry.manifest.ops = grusmi_testkit::mail_manifest().ops;
    let approving = grusmi_cli::driver_approval_view(&entry, &request);
    let showing = grusmi_cli::driver_text(&entry, None);
    for text in [approving, showing] {
        let lines: Vec<&str> = text.lines().collect();
        let first = lines
            .iter()
            .position(|line| line.contains("mail.send"))
            .unwrap();
        assert_eq!(
            lines[first..first + 2],
            [
                "    mail.send (emit, public, effects, exports, destination to, mode send): the mail.send operation",
                "      phrase: Send {content} to {to}",
            ],
            "{text}"
        );
    }
}

#[test]
fn the_registry_commands_parse_from_the_command_line() {
    use clap::Parser;
    let cli = grusmi_cli::Cli::try_parse_from([
        "grusmi", "node", "approve", "cloud", "--digest", "abc", "--json",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Command::Node {
            command: NodeCommand::Approve { ref name, digest: Some(ref digest) }
        } if name == "cloud" && digest == "abc"
    ));
    assert!(cli.json);
    for line in [
        vec!["grusmi", "driver", "install", "/pkg"],
        vec!["grusmi", "driver", "install", "/pkg", "--digest", "d"],
        vec!["grusmi", "driver", "show", "acme"],
        vec!["grusmi", "driver", "remove", "acme"],
        vec!["grusmi", "node", "add", "cloud.toml", "--digest", "d"],
        vec!["grusmi", "node", "show", "cloud"],
        vec!["grusmi", "node", "remove", "cloud"],
        vec!["grusmi", "driver", "list", "--json"],
        vec!["grusmi", "driver", "approve", "acme", "--digest", "d"],
        vec!["grusmi", "driver", "revoke", "d"],
        vec!["grusmi", "node", "add", "cloud.toml"],
        vec!["grusmi", "node", "list"],
        vec!["grusmi", "node", "deny", "cloud"],
    ] {
        assert!(
            grusmi_cli::Cli::try_parse_from(line.clone()).is_ok(),
            "{line:?}"
        );
    }
    assert!(grusmi_cli::Cli::try_parse_from(["grusmi", "node", "approve"]).is_err());
}

#[test]
fn the_driver_approval_view_says_what_every_operation_does_to_the_world() {
    let manifest = node("https://api.example.com/v1");
    let mut view = pending_view(&manifest, None);
    let mut entry = view.drivers.remove(0);
    entry.manifest.ops = vec![grusmi_abi::device::OpSpec {
        name: "mail.send".to_owned(),
        description: "Send a message".to_owned(),
        parameters: json!({}),
        confidentiality: Confidentiality::Public,
        exports: true,
        effects: true,
        class: grusmi_abi::device::OpClass::Emit,
        mode: None,
        destinations: vec!["to".to_owned(), "copy".to_owned()],
        phrases: Vec::new(),
        returns: None,
    }];
    let text = grusmi_cli::driver_approval_view(&entry, &view.requests.remove(1));
    let line =
        "    mail.send (emit, public, effects, exports, destination to and copy): Send a message\n";
    assert!(text.contains(line), "{text}");
}

#[test]
fn a_node_that_lets_operations_commit_says_it_where_it_is_approved_and_shown() {
    let quiet = node("https://api.example.com/v1");
    let mut paying = quiet.clone();
    paying.commit = vec!["bank.pay".to_owned(), "bank.close".to_owned()];
    let line =
        "  commit:              bank.pay, bank.close — a program can do what cannot be undone\n";
    for (manifest, shown) in [(&paying, true), (&quiet, false)] {
        let view = pending_view(manifest, None);
        let entry = &view.nodes[0];
        for text in [
            node_approval_view(entry, &view.requests[0]),
            grusmi_cli::node_text(entry, None),
        ] {
            assert_eq!(text.contains(line), shown, "{text}");
            assert_eq!(text.contains("commit"), shown, "{text}");
        }
    }
    assert_eq!(
        node_diff(&quiet, &paying),
        vec!["+ commit: [\"bank.pay\",\"bank.close\"]".to_owned()]
    );
}

#[test]
fn the_driver_approval_view_says_which_mode_gives_an_operation_to_an_agent() {
    let manifest = node("https://api.example.com/v1");
    let mut view = pending_view(&manifest, None);
    let mut entry = view.drivers.remove(0);
    let op = |name: &str, class, mode: Option<&str>| grusmi_abi::device::OpSpec {
        returns: None,
        name: name.to_owned(),
        description: "Do it".to_owned(),
        parameters: json!({}),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: class != grusmi_abi::device::OpClass::Observe,
        class,
        mode: mode.map(str::to_owned),
        destinations: Vec::new(),
        phrases: Vec::new(),
    };
    entry.manifest.ops = vec![
        op("game.look", grusmi_abi::device::OpClass::Observe, None),
        op(
            "game.place",
            grusmi_abi::device::OpClass::Change,
            Some("play"),
        ),
    ];
    let text = grusmi_cli::driver_approval_view(&entry, &view.requests.remove(1));
    for line in [
        "    game.look (observe, public, no effects): Do it\n",
        "    game.place (change, public, effects, mode play): Do it\n",
    ] {
        assert!(text.contains(line), "{text}");
    }
}

#[test]
fn a_node_that_accepts_images_says_it_where_it_is_approved() {
    let blind = node("https://api.example.com/v1");
    let mut seeing = blind.clone();
    seeing.core.as_mut().unwrap().images = true;
    let mut by_hand = blind.clone();
    by_hand.core.as_mut().unwrap().features = vec![Feature::new("vision")];
    let line = "  images:              accepted — a program can send it the pictures it reads\n";
    for (manifest, shown) in [(&seeing, true), (&by_hand, true), (&blind, false)] {
        let view = pending_view(manifest, None);
        let text = node_approval_view(&view.nodes[0], &view.requests[0]);
        assert_eq!(text.contains(line), shown, "{text}");
        assert_eq!(text.contains("images"), shown, "{text}");
        let text = node_text(&view.nodes[0], None);
        assert_eq!(text.contains(line), shown, "{text}");
        assert_eq!(text.contains("images"), shown, "{text}");
    }
}
