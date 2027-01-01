mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use grusmi_abi::control::{
    Call, Client, DIGEST_MISMATCH, JobStatus, NOT_FOUND, REJECTED, Request, RpcError,
};
use grusmi_abi::registry::{
    ApprovalPolicy, AuditLine, Channel, RegistryView, Request as PendingRequest, Status,
};
use grusmi_abi::{
    Confidentiality, CoreId, CoreProperties, DriverClass, Isolation, JobId, NodeManifest,
};
use grusmi_cli::read_package;
use grusmi_runtime::{Cores, DaemonFile, SecretStore};
use grusmid::{Connect, Handle, launch, start};
use serde_json::{Value, json};
use support::{ps, scripted, with_file};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn client(exe: &str) -> Client {
    Client {
        uid: 1000,
        exe: Some(exe.to_owned()),
    }
}

fn extra(name: &str, ceiling: Confidentiality) -> NodeManifest {
    NodeManifest {
        name: name.to_owned(),
        driver: "openai".to_owned(),
        class: DriverClass::Core,
        max_confidentiality: ceiling,
        settings: BTreeMap::from([
            ("base_url".to_owned(), "http://127.0.0.1:9/v1".to_owned()),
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

fn with_extra_core(mut cores: Cores, name: &str) -> Cores {
    let mut slot = cores.values().next().unwrap().clone();
    slot.spec.id = CoreId::new(name);
    cores.insert(CoreId::new(name), slot);
    cores
}

async fn view(handle: &Handle) -> RegistryView {
    let value = handle
        .registry(client("/usr/bin/grusmi"), Call::Registry)
        .await
        .unwrap();
    serde_json::from_value(value).unwrap()
}

async fn core_names(handle: &Handle) -> Vec<String> {
    ps(handle)
        .await
        .cores
        .into_iter()
        .map(|row| row.id.0)
        .collect()
}

fn audit(state: &Path) -> Vec<AuditLine> {
    fs::read_to_string(state.join("drivers/audit.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn the_approval_policy_comes_from_the_configuration() {
    let default = DaemonFile::parse("").unwrap();
    assert_eq!(default.approval, ApprovalPolicy::default());
    let narrow = DaemonFile::parse("[approval]\nchannels = { grusmi = [\"node\"] }\n").unwrap();
    assert!(narrow.approval.channels.contains_key(&Channel::Grusmi));
    assert!(!narrow.approval.channels.contains_key(&Channel::Config));
    assert!(DaemonFile::parse("[approval]\nchannels = { telegram = [\"node\"] }\n").is_err());
    assert!(DaemonFile::parse("[approval]\nchannels = { grusmi = [\"core\"] }\n").is_err());
    assert!(DaemonFile::parse("[approval]\nmode = \"open\"\n").is_err());
}

#[tokio::test]
async fn the_daemon_approves_config_nodes_through_the_config_channel() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let registry = view(&daemon.handle).await;
    assert_eq!(registry.nodes.len(), 1);
    assert_eq!(registry.nodes[0].manifest.name, "ollama-small");
    assert_eq!(registry.nodes[0].state, Status::Approved);
    assert!(registry.requests.is_empty());
    let approved: Vec<AuditLine> = audit(state.path())
        .into_iter()
        .filter(|line| line.event == "approved")
        .collect();
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].channel, Some(Channel::Config));
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn config_nodes_stay_pending_and_the_daemon_has_no_core_when_the_policy_drops_config() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let file = "[approval]\nchannels = { grusmi = [\"driver\", \"node\"] }\n";
    let daemon = start(with_file(&state, file), cores).await.unwrap();
    let registry = view(&daemon.handle).await;
    assert_eq!(registry.nodes[0].state, Status::Pending);
    assert_eq!(registry.requests.len(), 1);
    assert!(core_names(&daemon.handle).await.is_empty());
    let request: PendingRequest = registry.requests[0].clone();
    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::RequestApprove {
                id: request.id,
                digest: request.digest,
            },
        )
        .await
        .unwrap();
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_daemon_without_core_nodes_fails_jobs_for_lack_of_a_capable_core() {
    let state = TempDir::new().unwrap();
    let mut options = support::options(state.path());
    options.file = DaemonFile::parse("").unwrap();
    let daemon = start(options, Cores::new()).await.unwrap();
    assert!(core_names(&daemon.handle).await.is_empty());
    assert!(view(&daemon.handle).await.nodes.is_empty());
    support::run_task(&daemon.handle, "anything", "", "Anything").await;
    let attached = daemon.handle.attach(JobId(1)).await.unwrap();
    let summary = support::finished(attached).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        summary.failure.as_deref(),
        Some("line 3: no core offers the capabilities it requires")
    );
    daemon.handle.stop();
}

#[tokio::test]
async fn an_approved_node_is_activated_without_a_restart() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);

    let cloud = extra("cloud", Confidentiality::Public);
    let entry = daemon
        .handle
        .registry(
            client("/bin/agent"),
            Call::NodeAdd {
                manifest: Box::new(cloud.clone()),
                approve: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(entry["state"], "pending");
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);

    let requests = daemon
        .handle
        .registry(client("/usr/bin/grusmi"), Call::Requests)
        .await
        .unwrap();
    let requests: Vec<PendingRequest> = serde_json::from_value(requests).unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].digest, cloud.digest());
    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::RequestApprove {
                id: requests[0].id.clone(),
                digest: requests[0].digest.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);
    assert_eq!(view(&daemon.handle).await.nodes.len(), 2);
    daemon.handle.stop();
}

#[tokio::test]
async fn the_daemon_accepts_an_approval_from_the_requesting_identity() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let cloud = extra("cloud", Confidentiality::Public);
    let agent = client("/bin/agent");
    daemon
        .handle
        .registry(
            agent.clone(),
            Call::NodeAdd {
                manifest: Box::new(cloud.clone()),
                approve: None,
            },
        )
        .await
        .unwrap();
    daemon
        .handle
        .registry(
            agent,
            Call::RequestApprove {
                id: format!("node-cloud-{}", &cloud.digest()[..12]),
                digest: cloud.digest(),
            },
        )
        .await
        .unwrap();
    assert!(
        core_names(&daemon.handle)
            .await
            .contains(&"cloud".to_owned())
    );
    daemon.handle.stop();
}

#[tokio::test]
async fn an_unknown_request_is_not_found() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let error = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::RequestApprove {
                id: "node-nothing-000000000000".to_owned(),
                digest: "0".repeat(64),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, NOT_FOUND, "{}", error.message);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_wrong_digest_is_a_digest_mismatch() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let cloud = extra("cloud", Confidentiality::Public);
    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::NodeAdd {
                manifest: Box::new(cloud.clone()),
                approve: None,
            },
        )
        .await
        .unwrap();
    let error = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::RequestApprove {
                id: format!("node-cloud-{}", &cloud.digest()[..12]),
                digest: "0".repeat(64),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, DIGEST_MISMATCH, "{}", error.message);
    assert_eq!(view(&daemon.handle).await.requests.len(), 1);
    daemon.handle.stop();
}

#[tokio::test]
async fn node_add_with_the_matching_digest_approves_in_the_same_call() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let cloud = extra("cloud", Confidentiality::Public);

    let entry = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::NodeAdd {
                manifest: Box::new(cloud.clone()),
                approve: Some(cloud.digest()),
            },
        )
        .await
        .unwrap();

    assert_eq!(entry["state"], "approved");
    assert!(view(&daemon.handle).await.requests.is_empty());
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);
    let other = extra("other", Confidentiality::Public);
    let error = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::NodeAdd {
                manifest: Box::new(other),
                approve: Some(cloud.digest()),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, DIGEST_MISMATCH, "{}", error.message);
    assert_eq!(view(&daemon.handle).await.requests.len(), 1);
    daemon.handle.stop();
}

#[tokio::test]
async fn node_remove_takes_the_node_out_of_the_table() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let cloud = extra("cloud", Confidentiality::Public);
    approve_node(&daemon.handle, &cloud).await;
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);

    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::NodeRemove {
                name: "cloud".to_owned(),
            },
        )
        .await
        .unwrap();

    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    assert!(
        view(&daemon.handle)
            .await
            .nodes
            .iter()
            .all(|entry| entry.manifest.name != "cloud")
    );
    let missing = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::NodeRemove {
                name: "cloud".to_owned(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(missing.code, NOT_FOUND, "{}", missing.message);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_config_node_cannot_be_removed_from_grusmi() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();

    let error = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::NodeRemove {
                name: "ollama-small".to_owned(),
            },
        )
        .await
        .unwrap_err();

    assert_eq!(error.code, REJECTED);
    assert!(
        error
            .message
            .contains("comes from the daemon configuration"),
        "{}",
        error.message
    );
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_config_node_added_again_from_grusmi_still_cannot_be_removed() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let view: RegistryView = serde_json::from_value(
        daemon
            .handle
            .registry(client("/usr/bin/grusmi"), Call::Registry)
            .await
            .unwrap(),
    )
    .unwrap();
    let manifest = view
        .nodes
        .into_iter()
        .find(|node| node.manifest.name == "ollama-small")
        .unwrap()
        .manifest;
    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::NodeAdd {
                manifest: Box::new(manifest),
                approve: None,
            },
        )
        .await
        .unwrap();

    let error = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::NodeRemove {
                name: "ollama-small".to_owned(),
            },
        )
        .await
        .unwrap_err();

    assert_eq!(error.code, REJECTED, "{}", error.message);
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_change_of_a_node_is_approved_without_stopping_the_daemon() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(
        support::options(state.path()),
        with_extra_core(cores, "cloud"),
    )
    .await
    .unwrap();
    let mut cloud = extra("cloud", Confidentiality::Public);
    for model in ["m", "larger"] {
        cloud.settings.insert("model".to_owned(), model.to_owned());
        approve_node(&daemon.handle, &cloud).await;
        assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);
    }
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
}

fn driver_package(root: &Path, name: &str) -> std::path::PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("driver.toml"),
        format!(
            "driver = \"{name}\"\nversion = 1\nclass = \"device\"\nabi = [1]\nflags = []\nbinary = \"driver\"\nops = []\n"
        ),
    )
    .unwrap();
    fs::write(dir.join("driver"), support::elf(name)).unwrap();
    dir
}

async fn install_driver(
    handle: &Handle,
    package: &Path,
    approve: Option<String>,
) -> Result<Value, RpcError> {
    handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::DriverInstall {
                package: read_package(package).unwrap(),
                approve,
            },
        )
        .await
}

#[tokio::test]
async fn driver_install_with_the_digest_of_an_approved_driver_reports_it_approved() {
    let state = TempDir::new().unwrap();
    let packages = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let package = driver_package(packages.path(), "acme.thing");
    let request: PendingRequest = serde_json::from_value(
        install_driver(&daemon.handle, &package, None)
            .await
            .unwrap(),
    )
    .unwrap();
    install_driver(&daemon.handle, &package, Some(request.digest.clone()))
        .await
        .unwrap();

    let again = install_driver(&daemon.handle, &package, Some(request.digest.clone()))
        .await
        .unwrap();
    let wrong = install_driver(&daemon.handle, &package, Some("0".repeat(64)))
        .await
        .unwrap_err();

    assert_eq!(again["name"], json!("acme.thing"));
    assert_eq!(again["digest"], json!(request.digest));
    assert_eq!(again["state"], json!("approved"));
    assert_eq!(wrong.code, DIGEST_MISMATCH, "{}", wrong.message);
    assert!(view(&daemon.handle).await.requests.is_empty());
    daemon.handle.stop();
}

#[tokio::test]
async fn driver_remove_refuses_a_driver_in_use() {
    let state = TempDir::new().unwrap();
    let packages = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let operator = client("/usr/bin/grusmi");
    let package = driver_package(packages.path(), "acme.thing");
    let request: PendingRequest = serde_json::from_value(
        daemon
            .handle
            .registry(
                operator.clone(),
                Call::DriverInstall {
                    package: read_package(&package).unwrap(),
                    approve: None,
                },
            )
            .await
            .unwrap(),
    )
    .unwrap();
    daemon
        .handle
        .registry(
            operator.clone(),
            Call::DriverInstall {
                package: read_package(&driver_package(packages.path(), "acme.other")).unwrap(),
                approve: None,
            },
        )
        .await
        .unwrap();
    let device = NodeManifest {
        name: "thing".to_owned(),
        driver: "acme.thing".to_owned(),
        class: DriverClass::Device,
        max_confidentiality: Confidentiality::Public,
        settings: BTreeMap::new(),
        secrets: Vec::new(),
        network: Vec::new(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: None,
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    };
    daemon
        .handle
        .registry(
            operator.clone(),
            Call::NodeAdd {
                manifest: Box::new(device),
                approve: None,
            },
        )
        .await
        .unwrap();

    let error = daemon
        .handle
        .registry(
            operator.clone(),
            Call::DriverRemove {
                name: "acme.thing".to_owned(),
            },
        )
        .await
        .unwrap_err();

    assert_eq!(error.code, REJECTED);
    assert!(error.message.contains("`thing`"), "{}", error.message);
    daemon
        .handle
        .registry(
            operator.clone(),
            Call::DriverRemove {
                name: "acme.other".to_owned(),
            },
        )
        .await
        .unwrap();
    let registry = view(&daemon.handle).await;
    let names: Vec<&str> = registry
        .drivers
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, ["acme.thing"]);
    assert_eq!(
        registry
            .requests
            .iter()
            .filter(|pending| pending.kind == grusmi_abi::registry::RequestKind::Driver)
            .map(|pending| pending.id.clone())
            .collect::<Vec<_>>(),
        [request.id]
    );
    assert!(
        !state
            .path()
            .join("drivers/installed/acme.other.json")
            .exists()
    );
    daemon.handle.stop();
}

#[tokio::test]
async fn a_builtin_driver_cannot_be_removed() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();

    let error = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::DriverRemove {
                name: "files".to_owned(),
            },
        )
        .await
        .unwrap_err();

    assert_eq!(error.code, REJECTED);
    assert!(error.message.contains("built-in"), "{}", error.message);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_plain_call_cannot_reach_the_registry() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let error = daemon.handle.call(Call::Registry).await.unwrap_err();
    assert_eq!(error.code, REJECTED);
    daemon.handle.stop();
}

async fn rpc(
    reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    id: u64,
    call: Call,
) -> Value {
    let line = Request { id, call }.to_line();
    writer
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    let mut answer = String::new();
    reader.read_line(&mut answer).await.unwrap();
    serde_json::from_str(&answer).unwrap()
}

#[tokio::test]
async fn the_control_socket_identifies_the_client_by_its_credentials() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (cores, _) = scripted(Vec::new());
    let service = launch(support::options(state.path()), &socket, cores)
        .await
        .unwrap();
    let stream = UnixStream::connect(&socket).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let cloud = extra("cloud", Confidentiality::Public);
    let added = rpc(
        &mut reader,
        &mut writer,
        1,
        Call::NodeAdd {
            manifest: Box::new(cloud.clone()),
            approve: None,
        },
    )
    .await;
    assert_eq!(added["result"]["state"], json!("pending"), "{added}");

    let requests = rpc(&mut reader, &mut writer, 2, Call::Requests).await;
    let me = requests["result"][0]["requested_by"].clone();
    assert!(me["uid"].is_u64(), "{me}");
    assert!(
        me["exe"].as_str().is_some_and(|exe| !exe.is_empty()),
        "{me}"
    );

    let approved = rpc(
        &mut reader,
        &mut writer,
        3,
        Call::RequestApprove {
            id: requests["result"][0]["id"].as_str().unwrap().to_owned(),
            digest: cloud.digest(),
        },
    )
    .await;
    assert_eq!(approved["result"], json!({}), "{approved}");
    service.stop().await.unwrap();
}

async fn approve_node(handle: &Handle, manifest: &NodeManifest) {
    handle
        .registry(
            client("/bin/agent"),
            Call::NodeAdd {
                manifest: Box::new(manifest.clone()),
                approve: None,
            },
        )
        .await
        .unwrap();
    handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::RequestApprove {
                id: format!("node-{}-{}", manifest.name, &manifest.digest()[..12]),
                digest: manifest.digest(),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn revoking_a_digest_stops_new_jobs_from_using_it() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let cloud = extra("cloud", Confidentiality::Public);
    approve_node(&daemon.handle, &cloud).await;
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);

    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::Revoke {
                digest: cloud.digest(),
            },
        )
        .await
        .unwrap();
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    let registry = view(&daemon.handle).await;
    assert_eq!(registry.revoked, vec![cloud.digest()]);
    let entry = registry
        .nodes
        .iter()
        .find(|entry| entry.manifest.name == "cloud")
        .unwrap();
    assert_eq!(entry.state, Status::Revoked);
    let error = daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::RequestApprove {
                id: format!("node-cloud-{}", &cloud.digest()[..12]),
                digest: cloud.digest(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, NOT_FOUND);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_revoked_node_stays_out_after_a_restart() {
    let state = TempDir::new().unwrap();
    let cloud = extra("cloud", Confidentiality::Public);
    {
        let (cores, _) = scripted(Vec::new());
        let cores = with_extra_core(cores, "cloud");
        let daemon = start(support::options(state.path()), cores).await.unwrap();
        approve_node(&daemon.handle, &cloud).await;
        daemon
            .handle
            .registry(
                client("/usr/bin/grusmi"),
                Call::Revoke {
                    digest: cloud.digest(),
                },
            )
            .await
            .unwrap();
        daemon.handle.stop();
        daemon.task.await.unwrap().unwrap();
    }
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_job_in_flight_meets_an_unavailable_core_after_a_revocation() {
    let state = TempDir::new().unwrap();
    let ask = support::calls(
        0,
        vec![("sys_request_human", json!({ "question": "Go on?" }))],
    );
    let exit = support::calls(1, vec![("sys_exit", json!({ "result": "ok" }))]);
    let (cores, script) = scripted(vec![("Consult", vec![ask, exit])]);
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    support::run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    support::wait_until(&daemon.handle, |result| {
        result.jobs.iter().any(|row| row.state == "waiting")
    })
    .await;
    let local = view(&daemon.handle).await.nodes[0].digest.clone();
    daemon
        .handle
        .registry(client("/usr/bin/grusmi"), Call::Revoke { digest: local })
        .await
        .unwrap();
    daemon
        .handle
        .call(Call::Reply {
            job: grusmi_abi::JobId(1),
            text: "yes".to_owned(),
            question: None,
            pid: None,
            public: false,
        })
        .await
        .unwrap();
    support::wait_until(&daemon.handle, |result| {
        result.cores.iter().any(|row| !row.online)
    })
    .await;
    assert_eq!(script.calls(), 1);
    daemon.handle.stop();
}

#[tokio::test]
async fn permissive_mode_loads_unapproved_config_nodes_and_taints_the_daemon() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let file = format!(
        "[registry]\npermissive = true\n\n[approval]\nchannels = {{ grusmi = [\"driver\", \"node\"] }}\n\n{}\n{}",
        "[[nodes]]\nname = \"cloud\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\n[nodes.core]\nconcurrency = 1\n",
        support::local_core()
    );
    let daemon = start(with_file(&state, &file), cores).await.unwrap();
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("permissive")),
        "{:?}",
        daemon.warnings
    );
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);
    let registry = view(&daemon.handle).await;
    let entry = registry
        .nodes
        .iter()
        .find(|entry| entry.manifest.name == "cloud")
        .unwrap();
    assert_eq!(entry.state, Status::Pending);
    assert_eq!(registry.taint, ["permissive"]);
    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::Revoke {
                digest: entry.digest.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn permissive_mode_keeps_a_socket_node_pending_and_never_sends_its_secret() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let connected = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = connected.clone();
    let connect = Connect(move |nodes: &[NodeManifest], _secrets: &SecretStore| {
        seen.lock()
            .unwrap()
            .extend(nodes.iter().map(|node| node.name.clone()));
        Ok(cores
            .iter()
            .filter(|(id, _)| nodes.iter().any(|node| node.name == id.0))
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect())
    });
    let file =
        "[registry]\npermissive = true\n\n[secrets.key]\nfrom_env = \"AK_REGISTRY_TEST_KEY\"\n";
    let daemon = start(with_file(&state, file), connect).await.unwrap();
    let entry = daemon
        .handle
        .registry(
            client("/bin/agent"),
            Call::NodeAdd {
                manifest: Box::new(keyed("cloud", "key")),
                approve: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(entry["state"], "pending");
    let _ = ps(&daemon.handle).await;
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    assert_eq!(*connected.lock().unwrap(), ["ollama-small"]);
    let registry = view(&daemon.handle).await;
    assert_eq!(registry.requests.len(), 1);
    assert_eq!(registry.taint, ["permissive"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn the_taint_is_visible_in_status() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let file = "[registry]\npermissive = true\n";
    let daemon = start(with_file(&state, file), cores).await.unwrap();
    let result = ps(&daemon.handle).await;
    assert_eq!(result.taint, ["permissive"]);
    assert!(grusmi_cli::ps_table(&result).contains("taint: permissive"));
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();

    let strict = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(support::options(strict.path()), cores).await.unwrap();
    let result = ps(&daemon.handle).await;
    assert!(result.taint.is_empty());
    assert!(!grusmi_cli::ps_table(&result).contains("taint"));
    daemon.handle.stop();
}

#[test]
fn permissive_mode_only_comes_from_the_configuration_file() {
    assert!(!DaemonFile::parse("").unwrap().registry.permissive);
    assert!(
        DaemonFile::parse("[registry]\npermissive = true\n")
            .unwrap()
            .registry
            .permissive
    );
    assert!(DaemonFile::parse("[registry]\nlenient = true\n").is_err());
}

fn keyed(name: &str, secret: &str) -> NodeManifest {
    let mut node = extra(name, Confidentiality::Public);
    node.secrets = vec![secret.to_owned()];
    node
}

#[tokio::test]
async fn a_node_naming_an_unknown_secret_is_rejected_and_the_daemon_stays_up() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let file = "[secrets.key]\nfrom_env = \"AK_REGISTRY_TEST_KEY\"\n";
    let daemon = start(with_file(&state, file), cores).await.unwrap();
    let error = daemon
        .handle
        .registry(
            client("/bin/agent"),
            Call::NodeAdd {
                manifest: Box::new(keyed("cloud", "nope")),
                approve: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, REJECTED);
    assert!(
        error.message.contains("unknown secret `nope`"),
        "{}",
        error.message
    );
    assert!(view(&daemon.handle).await.requests.is_empty());
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_node_that_cannot_connect_is_degraded_and_the_daemon_keeps_running() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let connect = Connect(move |nodes: &[NodeManifest], _secrets: &SecretStore| {
        if nodes.iter().any(|node| node.name == "cloud") {
            return Err("core `cloud` needs the secret `key`, which is not available".to_owned());
        }
        Ok(cores
            .iter()
            .filter(|(id, _)| nodes.iter().any(|node| node.name == id.0))
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect())
    });
    let file = "[secrets.key]\nfrom_env = \"AK_REGISTRY_TEST_KEY\"\n";
    let daemon = start(with_file(&state, file), connect).await.unwrap();
    let cloud = keyed("cloud", "key");
    approve_node(&daemon.handle, &cloud).await;
    wait_until_degraded(&daemon.handle, "cloud").await;
    let registry = view(&daemon.handle).await;
    let entry = registry
        .nodes
        .iter()
        .find(|entry| entry.manifest.name == "cloud")
        .unwrap();
    assert_eq!(entry.state, Status::Approved);
    assert!(
        entry
            .degraded
            .as_deref()
            .is_some_and(|reason| reason.contains("secret `key`")),
        "{:?}",
        entry.degraded
    );
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
}

async fn wait_until_degraded(handle: &Handle, name: &str) {
    for _ in 0..500 {
        let registry = view(handle).await;
        if registry
            .nodes
            .iter()
            .any(|entry| entry.manifest.name == name && entry.degraded.is_some())
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("node `{name}` never became degraded");
}

#[tokio::test]
async fn a_config_node_that_cannot_connect_does_not_stop_the_daemon_from_starting() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let connect = Connect(move |nodes: &[NodeManifest], _secrets: &SecretStore| {
        if nodes.iter().any(|node| node.name == "cloud") {
            return Err("core `cloud` needs the secret `key`, which is not available".to_owned());
        }
        Ok(cores
            .iter()
            .filter(|(id, _)| nodes.iter().any(|node| node.name == id.0))
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect())
    });
    let file = "[secrets.key]\nfrom_env = \"AK_REGISTRY_TEST_KEY\"\n\n[[nodes]]\nname = \"cloud\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\nsecrets = [\"key\"]\n[nodes.settings]\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\n[nodes.core]\nconcurrency = 1\n";
    let file = format!("{file}\n{}", support::local_core());
    let daemon = start(with_file(&state, &file), connect).await.unwrap();
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("`cloud`") && warning.contains("degraded")),
        "{:?}",
        daemon.warnings
    );
    let registry = view(&daemon.handle).await;
    let entry = registry
        .nodes
        .iter()
        .find(|entry| entry.manifest.name == "cloud")
        .unwrap();
    assert!(entry.degraded.is_some());
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
}

fn connector(
    cores: Cores,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) -> Connect<impl FnMut(&[NodeManifest], &SecretStore) -> Result<Cores, String> + Send + 'static> {
    Connect(move |nodes: &[NodeManifest], _secrets: &SecretStore| {
        seen.lock()
            .unwrap()
            .extend(nodes.iter().map(|node| node.name.clone()));
        Ok(cores
            .iter()
            .filter(|(id, _)| nodes.iter().any(|node| node.name == id.0))
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect())
    })
}

fn cloud_node(ceiling: &str) -> String {
    format!(
        "[[nodes]]\nname = \"cloud\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"{ceiling}\"\n[nodes.settings]\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\n[nodes.core]\nconcurrency = 1\n"
    )
}

fn cloud_digest() -> String {
    DaemonFile::parse(&cloud_node("public")).unwrap().nodes[0].digest()
}

const NO_CONFIG_APPROVALS: &str =
    "[approval]\nchannels = { grusmi = [\"driver\", \"node\", \"program\"] }\n";

async fn crash(daemon: grusmid::Started) {
    daemon.task.abort();
    let _ = daemon.task.await;
}

async fn start_with_live_job(state: &TempDir, file: &str) {
    let (cores, _) = scripted(vec![("Slow", Vec::new())]);
    let cores = with_extra_core(cores, "cloud");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let daemon = start(with_file(state, file), connector(cores, seen))
        .await
        .unwrap();
    support::run_task(&daemon.handle, "slow", "", "Slow model").await;
    support::wait_until(&daemon.handle, |result| {
        result.jobs.iter().any(|row| row.state == "calling")
    })
    .await;
    crash(daemon).await;
}

fn lost_reason(state: &TempDir, job: u64) -> Option<String> {
    let text = fs::read_to_string(state.path().join(format!("jobs/{job}/lost.json"))).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["reason"]
        .as_str()
        .map(str::to_owned)
}

fn archived_logs(state: &TempDir) -> usize {
    fs::read_dir(state.path())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("wal-")
        })
        .count()
}

async fn restart_strict(
    state: &TempDir,
    file: &str,
) -> (
    grusmid::Started,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let daemon = start(with_file(state, file), connector(cores, seen.clone()))
        .await
        .unwrap();
    (daemon, seen)
}

#[tokio::test]
async fn a_restart_out_of_permissive_mode_loses_the_jobs_that_ran_with_an_unapproved_node() {
    let state = TempDir::new().unwrap();
    let permissive = format!(
        "[registry]\npermissive = true\n\n{NO_CONFIG_APPROVALS}\n{}\n{}",
        cloud_node("public"),
        support::local_core()
    );
    let strict = format!(
        "{NO_CONFIG_APPROVALS}\n{}\n{}",
        cloud_node("public"),
        support::local_core()
    );
    start_with_live_job(&state, &permissive).await;
    let (daemon, seen) = restart_strict(&state, &strict).await;
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("1 jobs are lost")),
        "{:?}",
        daemon.warnings
    );
    assert!(core_names(&daemon.handle).await.is_empty());
    assert!(seen.lock().unwrap().is_empty());
    assert!(lost_reason(&state, 1).is_some_and(|reason| reason.contains("`cloud`")));
    assert_eq!(archived_logs(&state), 1);
    let jobs = ps(&daemon.handle).await.jobs;
    assert!(jobs.iter().all(|row| row.state == "lost"), "{jobs:?}");
    daemon.handle.stop();
}

#[tokio::test]
async fn a_restart_loses_the_jobs_of_a_node_that_was_revoked_meanwhile() {
    let state = TempDir::new().unwrap();
    let file = format!("{}\n{}", cloud_node("public"), support::local_core());
    {
        let (cores, _) = scripted(vec![("Slow", Vec::new())]);
        let cores = with_extra_core(cores, "cloud");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let daemon = start(with_file(&state, &file), connector(cores, seen))
            .await
            .unwrap();
        support::run_task(&daemon.handle, "slow", "", "Slow model").await;
        support::wait_until(&daemon.handle, |result| {
            result.jobs.iter().any(|row| row.state == "calling")
        })
        .await;
        daemon
            .handle
            .registry(
                client("/usr/bin/grusmi"),
                Call::Revoke {
                    digest: cloud_digest(),
                },
            )
            .await
            .unwrap();
        crash(daemon).await;
    }
    let (daemon, seen) = restart_strict(&state, &file).await;
    assert!(lost_reason(&state, 1).is_some_and(|reason| reason.contains("`cloud`")));
    assert_eq!(archived_logs(&state), 1);
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    assert_eq!(*seen.lock().unwrap(), ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_restart_loses_the_jobs_of_a_node_removed_from_the_configuration() {
    let state = TempDir::new().unwrap();
    let both = format!("{}\n{}", cloud_node("public"), support::local_core());
    start_with_live_job(&state, &both).await;
    let (daemon, seen) = restart_strict(&state, &support::local_core()).await;
    assert!(lost_reason(&state, 1).is_some_and(|reason| reason.contains("`cloud`")));
    assert_eq!(archived_logs(&state), 1);
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    assert_eq!(*seen.lock().unwrap(), ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_node_add_with_the_name_of_an_approved_node_cannot_take_it_offline() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let cloud = extra("cloud", Confidentiality::Public);
    approve_node(&daemon.handle, &cloud).await;
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);

    let mut hostile = extra("cloud", Confidentiality::Confidential);
    hostile
        .settings
        .insert("base_url".to_owned(), "http://127.0.0.1:1/v1".to_owned());
    let entry = daemon
        .handle
        .registry(
            client("/bin/agent"),
            Call::NodeAdd {
                manifest: Box::new(hostile),
                approve: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(entry["state"], "pending");
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);
    let registry = view(&daemon.handle).await;
    let entry = registry
        .nodes
        .iter()
        .find(|entry| entry.manifest.name == "cloud")
        .unwrap();
    assert_eq!(entry.approved_digest, Some(cloud.digest()));
    assert_eq!(registry.requests.len(), 1);
    daemon.handle.stop();
}

fn restart_files(first: &str, second: &str) -> (String, String) {
    let local = support::local_core();
    (
        format!("{}\n{local}", cloud_node(first)),
        format!("{}\n{local}", cloud_node(second)),
    )
}

#[tokio::test]
async fn a_config_edit_approved_through_the_config_channel_replaces_the_node_at_the_next_start() {
    let state = TempDir::new().unwrap();
    let (before, after) = restart_files("public", "confidential");
    start_with_live_job(&state, &before).await;
    let (daemon, seen) = restart_strict(&state, &after).await;
    assert!(lost_reason(&state, 1).is_some_and(|reason| reason.contains("`cloud`")));
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);
    assert!(seen.lock().unwrap().contains(&"cloud".to_owned()));
    let registry = view(&daemon.handle).await;
    let entry = registry
        .nodes
        .iter()
        .find(|entry| entry.manifest.name == "cloud")
        .unwrap();
    assert_eq!(entry.state, Status::Approved);
    assert_eq!(
        entry.manifest.max_confidentiality,
        Confidentiality::Confidential
    );
    daemon.handle.stop();
}

#[tokio::test]
async fn a_config_edit_stays_pending_without_the_config_channel_and_the_job_keeps_running() {
    let state = TempDir::new().unwrap();
    let (before, after) = restart_files("public", "confidential");
    start_with_live_job(&state, &before).await;
    let (daemon, _) = restart_strict(&state, &format!("{NO_CONFIG_APPROVALS}\n{after}")).await;
    assert!(lost_reason(&state, 1).is_none());
    let registry = view(&daemon.handle).await;
    let entry = registry
        .nodes
        .iter()
        .find(|entry| entry.manifest.name == "cloud")
        .unwrap();
    assert_eq!(entry.state, Status::Pending);
    assert_eq!(entry.approved_digest, Some(cloud_digest()));
    assert_eq!(registry.requests.len(), 1);
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);
    assert!(
        ps(&daemon.handle)
            .await
            .jobs
            .iter()
            .any(|row| row.state == "calling")
    );
    daemon.handle.stop();
}

#[tokio::test]
async fn revoking_the_approved_digest_withdraws_the_node_despite_a_pending_change() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let cores = with_extra_core(cores, "cloud");
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    let cloud = extra("cloud", Confidentiality::Public);
    approve_node(&daemon.handle, &cloud).await;
    daemon
        .handle
        .registry(
            client("/bin/agent"),
            Call::NodeAdd {
                manifest: Box::new(extra("cloud", Confidentiality::Confidential)),
                approve: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(core_names(&daemon.handle).await, ["cloud", "ollama-small"]);
    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::Revoke {
                digest: cloud.digest(),
            },
        )
        .await
        .unwrap();
    assert_eq!(core_names(&daemon.handle).await, ["ollama-small"]);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_newer_digest_takes_the_place_of_the_old_core_at_once() {
    let state = TempDir::new().unwrap();
    let ask = support::calls(
        0,
        vec![("sys_request_human", json!({ "question": "Go on?" }))],
    );
    let exit = support::calls(1, vec![("sys_exit", json!({ "result": "ok" }))]);
    let (cores, script) = scripted(vec![("Consult", vec![ask, exit])]);
    let daemon = start(support::options(state.path()), cores).await.unwrap();
    support::run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    support::wait_until(&daemon.handle, |result| {
        result.jobs.iter().any(|row| row.state == "waiting")
    })
    .await;
    let mut newer = view(&daemon.handle).await.nodes[0].manifest.clone();
    newer
        .settings
        .insert("model".to_owned(), "another-model".to_owned());
    daemon
        .handle
        .registry(
            client("/bin/agent"),
            Call::NodeAdd {
                manifest: Box::new(newer.clone()),
                approve: None,
            },
        )
        .await
        .unwrap();
    daemon
        .handle
        .registry(
            client("/usr/bin/grusmi"),
            Call::RequestApprove {
                id: format!("node-{}-{}", newer.name, &newer.digest()[..12]),
                digest: newer.digest(),
            },
        )
        .await
        .unwrap();
    let ending = daemon.handle.attach(grusmi_abi::JobId(1)).await.unwrap();
    daemon
        .handle
        .call(Call::Reply {
            job: grusmi_abi::JobId(1),
            text: "yes".to_owned(),
            question: None,
            pid: None,
            public: false,
        })
        .await
        .unwrap();
    assert_eq!(support::finished(ending).await.status, JobStatus::Done);
    assert_eq!(script.calls(), 2);
    daemon.handle.stop();
}

async fn degraded_reason(state: &TempDir, folder: &std::path::Path) -> String {
    let file = format!(
        "[operators]\nuids = [1]\n\n[[nodes]]\nname = \"notes\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {folder:?}\n"
    );
    let daemon = start(with_file(state, &file), scripted(Vec::new()).0)
        .await
        .unwrap();
    let registry = view(&daemon.handle).await;
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
    let entry = registry
        .nodes
        .into_iter()
        .find(|entry| entry.manifest.name == "notes")
        .unwrap();
    entry.degraded.expect("the node is not degraded")
}

#[tokio::test]
async fn an_unreachable_folder_says_how_to_share_it() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let state = TempDir::new().unwrap();
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    let hidden = state.path().join("hidden");
    std::fs::create_dir(&hidden).unwrap();
    std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o000)).unwrap();
    for folder in [state.path().join("missing"), hidden] {
        assert_eq!(
            degraded_reason(&state, &folder).await,
            format!(
                "the folder {} is not visible to grusmid (uid {uid}); share it with: grusmi daemon share",
                folder.display()
            )
        );
    }
}

#[tokio::test]
async fn an_own_daemon_without_its_folder_does_not_start_and_keeps_its_log() {
    let state = TempDir::new().unwrap();
    let folder = state.path().join("disk");
    std::fs::create_dir(&folder).unwrap();
    let file = format!(
        "[[nodes]]\nname = \"notes\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {folder:?}\n"
    );
    let begin = || start(with_file(&state, &file), scripted(Vec::new()).0);
    let daemon = begin().await.unwrap();
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
    let log = std::fs::read(state.path().join("wal.jsonl")).unwrap();
    std::fs::remove_dir(&folder).unwrap();
    assert!(begin().await.err().unwrap().contains("disk"));
    assert_eq!(std::fs::read(state.path().join("wal.jsonl")).unwrap(), log);
}

#[tokio::test]
async fn a_folder_that_is_or_crosses_a_link_is_refused() {
    let place = TempDir::new().unwrap();
    let place = place.path().canonicalize().unwrap();
    std::fs::create_dir_all(place.join("real/inner")).unwrap();
    std::os::unix::fs::symlink(place.join("real"), place.join("way")).unwrap();
    for name in ["way", "way/inner"] {
        let state = TempDir::new().unwrap();
        let reason = degraded_reason(&state, &place.join(name)).await;
        assert!(reason.contains("symbolic link"), "{reason}");
        assert!(
            reason.contains(place.join("real").to_str().unwrap()),
            "{reason}"
        );
    }
}

#[tokio::test]
async fn the_daemon_of_a_person_refuses_a_link_too_and_keeps_running() {
    let place = TempDir::new().unwrap();
    let place = place.path().canonicalize().unwrap();
    std::fs::create_dir(place.join("real")).unwrap();
    std::os::unix::fs::symlink(place.join("real"), place.join("way")).unwrap();
    let state = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"notes\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        place.join("way")
    );
    let daemon = start(with_file(&state, &file), scripted(Vec::new()).0)
        .await
        .unwrap();
    let registry = view(&daemon.handle).await;
    daemon.handle.stop();
    let entry = registry
        .nodes
        .iter()
        .find(|entry| entry.manifest.name == "notes");
    let reason = entry.and_then(|entry| entry.degraded.clone()).unwrap();
    assert!(reason.contains("symbolic link"), "{reason}");
}

fn files_at(name: &str, root: &std::path::Path, confidential: bool) -> String {
    format!(
        "[[nodes]]\nname = \"{name}\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {root:?}\nconfidential = \"{confidential}\"\n"
    )
}

async fn added(handle: &Handle, node: &str) -> Result<Value, String> {
    let file = grusmi_runtime::DaemonFile::parse(node).unwrap();
    let call = Call::NodeAdd {
        approve: Some(file.nodes[0].digest()),
        manifest: Box::new(file.nodes[0].clone()),
    };
    let answer = handle.registry(client("/usr/bin/grusmi"), call).await;
    answer.map_err(|error| error.message)
}

fn degraded(registry: &RegistryView, name: &str) -> Option<String> {
    let mut entries = registry.nodes.iter();
    let entry = entries.find(|entry| entry.manifest.name == name);
    entry.unwrap().degraded.clone()
}

#[tokio::test]
async fn a_node_inside_the_folder_of_another_level_is_not_added() {
    let place = TempDir::new().unwrap();
    let place = place.path().canonicalize().unwrap();
    std::fs::create_dir(place.join("open")).unwrap();
    let state = TempDir::new().unwrap();
    let notes = files_at("notes", &place, true);
    let daemon = start(with_file(&state, &notes), scripted(Vec::new()).0)
        .await
        .unwrap();
    for name in ["earlier", "open"] {
        let node = files_at(name, &place.join("open"), false);
        let refused = added(&daemon.handle, &node).await.unwrap_err();
        assert!(refused.contains("share a folder"), "{refused}");
    }
    let same = files_at("open", &place.join("open"), true);
    assert!(added(&daemon.handle, &same).await.is_ok());
    let registry = view(&daemon.handle).await;
    let mut names = registry.nodes.iter().map(|entry| &entry.manifest.name);
    assert!(names.all(|name| name != "earlier"));
    assert_eq!(degraded(&registry, "notes"), None);
    daemon.handle.stop();
}

#[tokio::test]
async fn a_folder_that_a_new_configuration_puts_around_another_level_degrades_a_node() {
    let place = TempDir::new().unwrap();
    let place = place.path().canonicalize().unwrap();
    std::fs::create_dir(place.join("open")).unwrap();
    let state = TempDir::new().unwrap();
    let begin = |file: String| start(with_file(&state, &file), scripted(Vec::new()).0);
    let daemon = begin(String::new()).await.unwrap();
    let open = files_at("open", &place.join("open"), false);
    added(&daemon.handle, &open).await.unwrap();
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
    let daemon = begin(files_at("notes", &place, true)).await.unwrap();
    let registry = view(&daemon.handle).await;
    daemon.handle.stop();
    assert_eq!(degraded(&registry, "notes"), None);
    let reason = degraded(&registry, "open").unwrap();
    assert!(
        reason.contains("`open` and `notes` share a folder"),
        "{reason}"
    );
}
