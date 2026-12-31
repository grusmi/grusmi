mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use grusmi_abi::control::{
    Access, Call, Client, DIGEST_MISMATCH, INVALID_INPUT, Installed, JobEvent, JobStatus,
    JobSummary, Launched, NO_NODE, NOT_FOUND, ProgramRow, ProgramState, REJECTED, RpcError,
};
use grusmi_abi::exe::{Capability, Input};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::registry::RegistryView;
use grusmi_abi::{JobId, Pid, Schema};
use grusmi_lang::Phrases;
use grusmi_testkit::compile_granting;
use grusmid::{ApiError, Arguments, Attached, Handle, Launch, ProgramError, ProgramStore, start};
use serde_json::json;
use support::compile;
use support::{call, finished, install_program, options, scripted};
use tempfile::TempDir;

const TRIAGE: &str = "Program triage\nCan sys_mem_read, sys_mem_write\nInput t: a ticket\n\nDecide what {t} is: bug or question, into kind\nIf kind is question:\n  Answer {t} briefly, into answer\n  Return answer\nReturn \"routed\"\n";

fn ticket() -> Input {
    Input {
        name: "t".to_owned(),
        description: "a ticket".to_owned(),
        public: false,
        schema: Schema::Text,
    }
}

fn no_file_node(_: &str) -> bool {
    false
}

fn no_lock(_: &str) -> bool {
    false
}

fn changed() -> String {
    TRIAGE.replace("routed", "sent to the team")
}

fn client(uid: u32, exe: &str) -> Client {
    Client {
        uid,
        exe: Some(exe.to_owned()),
    }
}

fn operator() -> Client {
    client(1000, "/usr/bin/grusmi")
}

fn staged(store: &mut ProgramStore, source: &str) -> Installed {
    let executable = ProgramStore::build(
        compile_granting,
        source,
        &Phrases::builtin(),
        no_file_node,
        no_lock,
    )
    .unwrap();
    store.stage(executable).unwrap()
}

fn install(store: &mut ProgramStore, source: &str) -> Installed {
    let staged = staged(store, source);
    match staged.state {
        ProgramState::Pending => store.activate(&staged.name, &staged.digest).unwrap(),
        _ => staged,
    }
}

#[test]
fn installing_compiles_and_stores_the_executable() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();

    let installed = install(&mut store, TRIAGE);

    let executable = compile(TRIAGE).unwrap();
    assert_eq!(
        installed,
        Installed {
            name: "triage".to_owned(),
            digest: executable.digest(),
            can: vec!["sys_mem_read".to_owned(), "sys_mem_write".to_owned()],
            permissions: executable.permissions(),
            state: ProgramState::Approved,
            request: None,
            previous_can: None,
            pending_digest: None,
            unoffered: Vec::new(),
            review: None,
            previous_review: None,
            pauses: Vec::new(),
        }
    );
    assert_eq!(store.get("triage"), Some(&executable));
    assert_eq!(store.get("missing"), None);
    let reopened = ProgramStore::open(dir.path()).unwrap();
    assert_eq!(reopened.get("triage"), Some(&executable));
}

#[test]
fn a_format_one_program_asks_to_be_reinstalled() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("triage.json"),
        r#"{"format":1,"name":"triage","can":["fs.read"],"inputs":[],"body":[]}"#,
    )
    .unwrap();

    let mut store = ProgramStore::open(dir.path()).unwrap();
    assert_eq!(store.get("triage"), None);
    assert_eq!(
        store.problem("triage"),
        Some("program triage was compiled with format 1; reinstall it")
    );
    assert_eq!(store.rows().len(), 1);
    assert_eq!(store.rows()[0].state, ProgramState::Stale);

    install(&mut store, TRIAGE);
    assert_eq!(store.problem("triage"), None);
    assert_eq!(store.get("triage"), Some(&compile(TRIAGE).unwrap()));
}

#[test]
fn a_source_that_does_not_compile_is_rejected_with_its_line() {
    let dir = TempDir::new().unwrap();
    let store = ProgramStore::open(dir.path()).unwrap();

    let error = ProgramStore::build(
        compile_granting,
        "Program triage\nInput t: a ticket\n",
        &Phrases::builtin(),
        no_file_node,
        no_lock,
    )
    .unwrap_err();

    assert_eq!(error.to_string(), "line 2: the program has no body");
    assert_eq!(store.get("triage"), None);
}

#[test]
fn reinstalling_a_changed_program_leaves_its_clients_as_readers() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    let first = install(&mut store, TRIAGE);
    let caller = client(1000, "/usr/bin/caller");
    store
        .allow("triage", caller.clone(), Access::Launch)
        .unwrap();
    assert!(store.permits("triage", &caller, Access::Launch));

    let second = install(&mut store, &changed());

    assert_ne!(first.digest, second.digest);
    assert!(!store.permits("triage", &caller, Access::Launch));
    assert!(store.permits("triage", &caller, Access::Describe));
    assert_eq!(store.rows()[0].allowed, Vec::<Client>::new());
    assert_eq!(store.rows()[0].readers, vec![caller.clone()]);
    assert_eq!(store.rows()[0].digest, second.digest);
    let reopened = ProgramStore::open(dir.path()).unwrap();
    assert!(!reopened.permits("triage", &caller, Access::Launch));
    assert!(reopened.permits("triage", &caller, Access::Describe));
}

#[test]
fn reinstalling_the_same_program_keeps_its_clients() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    install(&mut store, TRIAGE);
    let caller = client(1000, "/usr/bin/caller");
    store
        .allow("triage", caller.clone(), Access::Launch)
        .unwrap();

    install(&mut store, TRIAGE);

    assert!(store.permits("triage", &caller, Access::Launch));
}

#[test]
fn allow_requires_an_installed_program() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();

    let error = store
        .allow("triage", client(1000, "/usr/bin/caller"), Access::Launch)
        .unwrap_err();

    assert_eq!(
        error,
        ProgramError::NotFound("program `triage` is not installed".to_owned())
    );
    let caller = client(1000, "/usr/bin/caller");
    assert!(!store.permits("triage", &caller, Access::Describe));
}

#[test]
fn allowed_clients_are_listed_once_and_survive_a_restart() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    let installed = install(&mut store, TRIAGE);
    let caller = client(1000, "/usr/bin/caller");
    for client in [
        caller.clone(),
        caller.clone(),
        client(1001, "/usr/bin/caller"),
    ] {
        store.allow("triage", client, Access::Launch).unwrap();
    }

    let reopened = ProgramStore::open(dir.path()).unwrap();

    assert_eq!(
        reopened.rows(),
        vec![ProgramRow {
            name: "triage".to_owned(),
            goal: None,
            inputs: vec![ticket()],
            digest: installed.digest,
            can: installed.can,
            permissions: installed.permissions,
            allowed: vec![caller, client(1001, "/usr/bin/caller")],
            readers: Vec::new(),
            state: ProgramState::Approved,
            problem: None,
            review: None,
            pauses: Vec::new(),
        }]
    );
    for stranger in [
        client(1002, "/usr/bin/caller"),
        client(1000, "/usr/bin/other"),
    ] {
        assert!(!reopened.permits("triage", &stranger, Access::Describe));
    }
}

#[test]
fn the_store_files_are_private() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    install(&mut store, TRIAGE);
    store
        .allow("triage", client(1000, "/usr/bin/caller"), Access::Launch)
        .unwrap();
    staged(&mut store, &changed());

    for file in ["triage.json", "triage.allow.json", "pending/triage.json"] {
        let mode = fs::metadata(dir.path().join(file))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{file}");
    }
}

#[test]
fn a_staged_version_waits_beside_the_approved_one() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    let first = install(&mut store, TRIAGE);
    let staged = staged(&mut store, &changed());

    assert_eq!(staged.state, ProgramState::Pending);
    assert_eq!(staged.previous_can, Some(first.can.clone()));
    assert_eq!(store.get("triage").unwrap().digest(), first.digest);
    let reopened = ProgramStore::open(dir.path()).unwrap();
    assert_eq!(reopened.staged_digest("triage"), Some(staged.digest));
}

#[test]
fn staging_the_approved_version_keeps_the_staged_update() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    let first = install(&mut store, TRIAGE);
    let update = staged(&mut store, &changed());

    let again = staged(&mut store, TRIAGE);

    assert_eq!(again.state, ProgramState::Approved);
    assert_eq!(again.digest, first.digest);
    assert_eq!(again.pending_digest, Some(update.digest.clone()));
    assert_eq!(store.staged_digest("triage"), Some(update.digest));
}

#[test]
fn a_staged_format_one_version_is_discarded_on_open() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("pending")).unwrap();
    fs::write(
        dir.path().join("pending/triage.json"),
        r#"{"format":1,"name":"triage","can":["fs.read"],"inputs":[],"body":[]}"#,
    )
    .unwrap();

    let store = ProgramStore::open(dir.path()).unwrap();

    assert_eq!(store.staged_digest("triage"), None);
    assert!(!dir.path().join("pending/triage.json").exists());
}

async fn registry_call<T: serde::de::DeserializeOwned>(handle: &Handle, call: Call) -> T {
    serde_json::from_value(handle.registry(operator(), call).await.unwrap()).unwrap()
}

async fn stage(handle: &Handle, source: &str) -> Installed {
    registry_call(
        handle,
        Call::ProgramInstall {
            source: source.to_owned(),
            approve: None,
            parts: BTreeMap::new(),
        },
    )
    .await
}

async fn rows(handle: &Handle) -> Vec<ProgramRow> {
    serde_json::from_value(handle.call(Call::Programs).await.unwrap()).unwrap()
}

async fn view(handle: &Handle) -> RegistryView {
    registry_call(handle, Call::Registry).await
}

async fn allow(handle: &Handle, program: &str, client: &Client) {
    handle
        .call(Call::Allow {
            program: program.to_owned(),
            uid: client.uid,
            exe: client.exe.clone(),
            access: Access::Launch,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn installing_a_program_leaves_it_pending_until_approved() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;

    let installed = stage(handle, TRIAGE).await;

    assert_eq!(installed.state, ProgramState::Pending);
    assert!(installed.request.is_some());
    let listed = rows(handle).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, ProgramState::Pending);
    assert_eq!(listed[0].digest, installed.digest);
    let described = handle.describe(operator(), "triage".to_owned()).await;
    assert!(
        matches!(described, Err(ApiError::PermissionDenied(_))),
        "{described:?}"
    );
    let rejected = handle
        .registry(
            operator(),
            Call::ProgramInstall {
                source: "Program x\n".to_owned(),
                approve: None,
                parts: BTreeMap::new(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(rejected.code, REJECTED);
    assert!(
        rejected.message.starts_with("line "),
        "{}",
        rejected.message
    );
}

#[tokio::test]
async fn approving_the_request_installs_the_program() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let installed = stage(handle, TRIAGE).await;

    handle
        .registry(
            operator(),
            Call::RequestApprove {
                id: installed.request.clone().unwrap(),
                digest: installed.digest.clone(),
            },
        )
        .await
        .unwrap();

    let caller = client(1000, "/usr/bin/caller");
    allow(handle, "triage", &caller).await;
    assert_eq!(
        rows(handle).await,
        vec![ProgramRow {
            name: "triage".to_owned(),
            goal: None,
            inputs: vec![ticket()],
            digest: installed.digest.clone(),
            can: installed.can.clone(),
            permissions: installed.permissions.clone(),
            allowed: vec![caller.clone()],
            readers: Vec::new(),
            state: ProgramState::Approved,
            problem: None,
            review: installed.review.clone(),
            pauses: Vec::new(),
        }]
    );
    let described = handle.describe(caller, "triage".to_owned()).await.unwrap();
    assert_eq!(described.executable.digest(), installed.digest);
    assert!(view(handle).await.requests.is_empty());
}

#[tokio::test]
async fn install_with_the_matching_digest_approves_in_the_same_call() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let digest = compile(TRIAGE).unwrap().digest();

    let installed: Installed = registry_call(
        handle,
        Call::ProgramInstall {
            source: TRIAGE.to_owned(),
            approve: Some(digest.clone()),
            parts: BTreeMap::new(),
        },
    )
    .await;

    assert_eq!(installed.state, ProgramState::Approved);
    assert_eq!(installed.digest, digest);
    assert_eq!(rows(handle).await[0].state, ProgramState::Approved);
    assert!(view(handle).await.requests.is_empty());
}

#[tokio::test]
async fn install_with_another_digest_is_a_mismatch_and_changes_nothing() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;

    let error = install_at(handle, TRIAGE, &"0".repeat(64)).await;

    assert_eq!(error.code, DIGEST_MISMATCH, "{}", error.message);
    assert!(rows(handle).await.is_empty());
    assert!(view(handle).await.requests.is_empty());
}

async fn install_at(handle: &Handle, source: &str, digest: &str) -> RpcError {
    handle
        .registry(
            operator(),
            Call::ProgramInstall {
                source: source.to_owned(),
                approve: Some(digest.to_owned()),
                parts: BTreeMap::new(),
            },
        )
        .await
        .unwrap_err()
}

#[tokio::test]
async fn a_wrong_digest_leaves_a_pending_update_of_someone_else_in_place() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, TRIAGE).await;
    let update = stage(handle, &changed()).await;
    let before = (rows(handle).await, view(handle).await.requests);

    let same = install_at(handle, TRIAGE, &"0".repeat(64)).await;
    let other = install_at(handle, &TRIAGE.replace("routed", "parked"), &"0".repeat(64)).await;

    assert_eq!(same.code, DIGEST_MISMATCH, "{}", same.message);
    assert_eq!(other.code, DIGEST_MISMATCH, "{}", other.message);
    let after = (rows(handle).await, view(handle).await.requests);
    assert_eq!(after, before);
    assert_eq!(after.0[1].digest, update.digest);
}

#[tokio::test]
async fn reinstalling_the_approved_version_keeps_a_pending_update() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let first = install_program(handle, TRIAGE).await;
    let update = stage(handle, &changed()).await;

    let again = stage(handle, TRIAGE).await;

    assert_eq!(again.state, ProgramState::Approved);
    assert_eq!(again.digest, first.digest);
    assert_eq!(again.pending_digest, Some(update.digest.clone()));
    let requests = view(handle).await.requests;
    assert_eq!(requests.len(), 1);
    assert_eq!(Some(requests[0].id.clone()), update.request);
    assert_eq!(rows(handle).await[1].state, ProgramState::Pending);
}

#[tokio::test]
async fn reinstalling_the_approved_digest_creates_no_request() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, TRIAGE).await;

    let again = stage(handle, TRIAGE).await;

    assert_eq!(again.state, ProgramState::Approved);
    assert_eq!(again.request, None);
    assert_eq!(again.pending_digest, None);
    assert!(view(handle).await.requests.is_empty());
}

#[tokio::test]
async fn allowing_an_unknown_or_only_pending_program_is_not_found() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    stage(handle, TRIAGE).await;

    for program in ["triage", "missing"] {
        let error = handle
            .call(Call::Allow {
                program: program.to_owned(),
                uid: 1000,
                exe: Some("/usr/bin/caller".to_owned()),
                access: Access::Launch,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, NOT_FOUND, "{program}: {}", error.message);
    }
}

fn launch_of(digest: &str) -> Launch {
    Launch {
        program: "triage".to_owned(),
        digest: digest.to_owned(),
        arguments: Arguments::Text(BTreeMap::from([("t".to_owned(), "a ticket".to_owned())])),
        request_id: String::new(),
        public: Vec::new(),
        confidential: Vec::new(),
    }
}

#[tokio::test]
async fn a_revoked_program_digest_cannot_run_until_a_new_one_is_approved() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let first = install_program(handle, TRIAGE).await;
    let caller = client(1000, "/usr/bin/caller");
    allow(handle, "triage", &caller).await;

    handle
        .registry(
            operator(),
            Call::Revoke {
                digest: first.digest.clone(),
            },
        )
        .await
        .unwrap();

    let described = handle.describe(caller.clone(), "triage".to_owned()).await;
    assert!(
        matches!(&described, Err(ApiError::FailedPrecondition(message)) if message.contains("revoked")),
        "{described:?}"
    );
    let launched = handle
        .launch(caller.clone(), launch_of(&first.digest))
        .await;
    assert!(
        matches!(&launched, Err(ApiError::FailedPrecondition(message)) if message.contains("revoked")),
        "{launched:?}"
    );
    let reinstalled = handle
        .registry(
            operator(),
            Call::ProgramInstall {
                source: TRIAGE.to_owned(),
                approve: None,
                parts: BTreeMap::new(),
            },
        )
        .await
        .unwrap_err();
    assert!(
        reinstalled.message.contains("revoked"),
        "{}",
        reinstalled.message
    );

    let second = install_program(handle, &changed()).await;
    allow(handle, "triage", &caller).await;
    let described = handle.describe(caller, "triage".to_owned()).await.unwrap();
    assert_eq!(described.executable.digest(), second.digest);
}

#[tokio::test]
async fn a_pending_update_keeps_the_approved_version_and_its_clients() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let first = install_program(handle, TRIAGE).await;
    let caller = client(1000, "/usr/bin/caller");
    allow(handle, "triage", &caller).await;

    let update = stage(handle, &changed()).await;

    assert_eq!(update.state, ProgramState::Pending);
    assert_eq!(update.previous_can, Some(first.can.clone()));
    let described = handle
        .describe(caller.clone(), "triage".to_owned())
        .await
        .unwrap();
    assert_eq!(described.executable.digest(), first.digest);
    handle
        .registry(
            operator(),
            Call::RequestApprove {
                id: update.request.clone().unwrap(),
                digest: update.digest.clone(),
            },
        )
        .await
        .unwrap();
    let refused = handle
        .launch(caller.clone(), launch_of(&update.digest))
        .await;
    assert!(
        matches!(refused, Err(ApiError::PermissionDenied(_))),
        "{refused:?}"
    );
    let listed = rows(handle).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].digest, update.digest);
    assert!(listed[0].allowed.is_empty());
    assert_eq!(listed[0].readers, vec![caller]);
}

#[tokio::test]
async fn denying_a_program_request_discards_the_staged_version() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let installed = stage(handle, TRIAGE).await;

    handle
        .registry(
            operator(),
            Call::RequestDeny {
                id: installed.request.clone().unwrap(),
            },
        )
        .await
        .unwrap();

    assert!(rows(handle).await.is_empty());
    assert!(view(handle).await.requests.is_empty());
    assert!(!state.path().join("programs/pending/triage.json").exists());
}

#[tokio::test]
async fn a_folder_scope_installs_only_on_an_op_of_a_file_node() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"docs\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    let (cores, _) = scripted(vec![]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    let install = |source: &str| {
        daemon.handle.registry(
            operator(),
            Call::ProgramInstall {
                source: source.to_owned(),
                approve: None,
                parts: BTreeMap::new(),
            },
        )
    };
    install("Program scoped\nCan docs.read in api/\n\nOpen the doc, into t\nReturn t\n")
        .await
        .unwrap();
    let refused =
        install("Program other\nCan fs.read in docs/\n\nOpen the doc, into t\nReturn t\n")
            .await
            .unwrap_err();
    assert_eq!(refused.code, NO_NODE);
    assert!(refused.message.contains("fs.read"), "{}", refused.message);
    let unscoped =
        install("Program loose\nCan docs.read\n\nOpen the doc, into t\nReturn t\n").await;
    assert!(unscoped.is_ok(), "{unscoped:?}");
}

#[tokio::test]
async fn the_nodes_of_the_daemon_teach_the_words_of_a_program() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let nodes: String = ["docs", "notes"]
        .iter()
        .map(|name| {
            format!(
                "[[nodes]]\nname = \"{name}\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
                root.path()
            )
        })
        .collect();
    let (cores, _) = scripted(vec![]);
    let daemon = start(support::with_file(&state, &nodes), cores)
        .await
        .unwrap();
    let install = |line: &str| {
        daemon.handle.registry(
            operator(),
            Call::ProgramInstall {
                source: format!("Program reader\n\n{line}, into t\nReturn t\n"),
                approve: None,
                parts: BTreeMap::new(),
            },
        )
    };
    let refused = install("Read api/a.txt").await.unwrap_err();
    assert_eq!(
        refused.message,
        "line 3: docs and notes offer this action: choose one with , using docs or , using notes"
    );
    let installed = install("Read api/a.txt, using docs").await.unwrap();
    assert_eq!(installed["can"], json!(["docs.read in api/a.txt"]));
    assert_eq!(installed["unoffered"], json!([]));
}

#[tokio::test]
async fn removing_a_program_drops_it_its_clients_and_its_request() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, TRIAGE).await;
    let caller = client(1000, "/usr/bin/caller");
    allow(handle, "triage", &caller).await;
    stage(handle, &changed()).await;

    handle
        .registry(
            operator(),
            Call::ProgramRemove {
                name: "triage".to_owned(),
            },
        )
        .await
        .unwrap();

    assert!(rows(handle).await.is_empty());
    assert!(view(handle).await.requests.is_empty());
    let gone = handle.describe(caller.clone(), "triage".to_owned()).await;
    assert!(
        matches!(gone, Err(ApiError::PermissionDenied(_))),
        "{gone:?}"
    );
    install_program(handle, TRIAGE).await;
    let refused = handle.describe(caller, "triage".to_owned()).await;
    assert!(
        matches!(refused, Err(ApiError::PermissionDenied(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn removing_an_unknown_program_is_not_found() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();

    let error = daemon
        .handle
        .registry(
            operator(),
            Call::ProgramRemove {
                name: "missing".to_owned(),
            },
        )
        .await
        .unwrap_err();

    assert_eq!(error.code, NOT_FOUND, "{}", error.message);
}

#[tokio::test]
async fn a_format_one_program_is_listed_as_stale() {
    let state = TempDir::new().unwrap();
    fs::create_dir_all(state.path().join("programs")).unwrap();
    fs::write(
        state.path().join("programs/triage.json"),
        r#"{"format":1,"name":"triage","can":["fs.read"],"inputs":[],"body":[]}"#,
    )
    .unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();

    let listed = rows(&daemon.handle).await;

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "triage");
    assert_eq!(listed[0].state, ProgramState::Stale);
    let problem = listed[0].problem.clone().unwrap_or_default();
    assert!(problem.contains("reinstall it"), "{problem}");
}

#[tokio::test]
async fn a_program_request_without_its_staged_version_is_dropped_on_start() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    stage(&daemon.handle, TRIAGE).await;
    support::crash(daemon).await;
    fs::remove_file(state.path().join("programs/pending/triage.json")).unwrap();

    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();

    assert!(view(&daemon.handle).await.requests.is_empty());
    assert!(rows(&daemon.handle).await.is_empty());
}

const NOTES: &str = "Program notes\nCan fs.write in notes/\n\nWrite a note, into t\nReturn t\n";

#[tokio::test]
async fn a_failed_job_lists_its_scope_denials() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    let (cores, _) = scripted(vec![(
        "Program notes, line 4",
        vec![
            call(
                0,
                "fs.write",
                json!({ "path": "note.txt", "content": "hello" }),
            ),
            call(1, "sys_exit", json!({ "result": "blocked", "code": 1 })),
        ],
    )]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    let handle = &daemon.handle;
    let installed = install_program(handle, NOTES).await;
    let caller = client(1000, "/usr/bin/caller");
    allow(handle, "notes", &caller).await;

    let job = handle
        .launch(
            caller.clone(),
            Launch {
                program: "notes".to_owned(),
                digest: installed.digest,
                arguments: Arguments::Text(BTreeMap::new()),
                request_id: String::new(),
                public: Vec::new(),
                confidential: Vec::new(),
            },
        )
        .await
        .unwrap();
    let summary = finished(handle.wait(caller, job).await.unwrap()).await;

    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(summary.denied, vec!["fs.write note.txt".to_owned()]);
    assert!(!root.path().join("note.txt").exists());
}

#[tokio::test]
async fn a_restarted_daemon_keeps_the_scope_denials_of_a_job() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    let (cores, _) = scripted(vec![(
        "Program notes, line 4",
        vec![
            call(
                0,
                "fs.write",
                json!({ "path": "note.txt", "content": "hello" }),
            ),
            call(1, "sys_exit", json!({ "result": "blocked", "code": 1 })),
        ],
    )]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    install_program(&daemon.handle, NOTES).await;
    let launched: Launched = registry_call(&daemon.handle, run_program("notes", None, &[])).await;
    let before = finished(daemon.handle.attach(launched.job).await.unwrap()).await;
    support::crash(daemon).await;

    let (cores, _) = scripted(vec![]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    let after = finished(daemon.handle.attach(launched.job).await.unwrap()).await;

    assert_eq!(after.denied, vec!["fs.write note.txt".to_owned()]);
    assert_eq!(after, before);
    assert_eq!(grusmi_cli::exit_code(&after), 3);
}

const LINKED: &str =
    "Program linked\nCan fs.read in docs/\n\nOpen the file, into text\nReturn text\n";

#[tokio::test]
async fn a_restarted_daemon_reads_back_a_path_that_went_through_a_link() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    std::fs::create_dir_all(root.path().join("docs/real")).unwrap();
    std::fs::write(root.path().join("docs/real/a.txt"), "hello").unwrap();
    std::os::unix::fs::symlink("real", root.path().join("docs/link")).unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    let (cores, _) = scripted(vec![(
        "Program linked, line 4",
        vec![
            call(0, "fs.read", json!({ "path": "docs/link/a.txt" })),
            call(1, "sys_exit", json!({ "result": "read" })),
        ],
    )]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    install_program(&daemon.handle, LINKED).await;
    let launched: Launched = registry_call(&daemon.handle, run_program("linked", None, &[])).await;
    let before = finished(daemon.handle.attach(launched.job).await.unwrap()).await;
    assert_eq!(before.status, JobStatus::Done);
    support::crash(daemon).await;
    let recorded = std::fs::read_to_string(state.path().join("wal.jsonl")).unwrap();
    assert!(recorded.contains(r#""resolved":{"0":"docs/real/a.txt"}"#));

    let (cores, _) = scripted(vec![]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    let after = finished(daemon.handle.attach(launched.job).await.unwrap()).await;
    assert_eq!(after, before);
}

const STALLED_TURNS: usize = 7;

#[tokio::test]
async fn a_denial_in_the_step_that_ends_the_job_is_listed() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    let denied_write = || {
        call(
            0,
            "fs.write",
            json!({ "path": "note.txt", "content": "hello" }),
        )
    };
    let (cores, _) = scripted(vec![(
        "Program notes, line 4",
        (0..STALLED_TURNS).map(|_| denied_write()).collect(),
    )]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    let handle = &daemon.handle;
    let installed = install_program(handle, NOTES).await;
    let caller = client(1000, "/usr/bin/caller");
    allow(handle, "notes", &caller).await;

    let job = handle
        .launch(
            caller.clone(),
            Launch {
                program: "notes".to_owned(),
                digest: installed.digest,
                arguments: Arguments::Text(BTreeMap::new()),
                request_id: String::new(),
                public: Vec::new(),
                confidential: Vec::new(),
            },
        )
        .await
        .unwrap();
    let summary = finished(handle.wait(caller, job).await.unwrap()).await;

    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        summary.denied,
        vec!["fs.write note.txt".to_owned(); STALLED_TURNS]
    );
}

const TWO: &str = "Program two\n\nSay hello\nSay goodbye, into b\nReturn b\n";
const FIRST: &str = "Program two, line 3";
const SECOND: &str = "Program two, line 4";

fn say(_: &str, _: usize, step: usize, _: &[String]) -> support::Reply {
    support::exit(step, "hi")
}

fn instruction_steps(events: &[JobEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            JobEvent::InstructionStarted { line, .. } => Some(format!("start L{line}")),
            JobEvent::InstructionEnded { line, .. } => Some(format!("end L{line}")),
            JobEvent::ScopeDenied { line, op, .. } => Some(format!("denied {op} {line:?}")),
            _ => None,
        })
        .collect()
}

async fn drain(mut attached: Attached) -> (Vec<JobEvent>, JobSummary) {
    let summary = tokio::time::timeout(std::time::Duration::from_secs(20), &mut attached.done)
        .await
        .expect("the job did not finish in time")
        .expect("the daemon dropped the job");
    let mut events = Vec::new();
    while let Ok(event) = attached.events.try_recv() {
        events.push(event);
    }
    (events, summary)
}

async fn launch_two(handle: &Handle) -> JobId {
    let installed = install_program(handle, TWO).await;
    let caller = client(1000, "/usr/bin/caller");
    allow(handle, "two", &caller).await;
    handle
        .launch(
            caller,
            Launch {
                program: "two".to_owned(),
                digest: installed.digest,
                arguments: Arguments::Text(BTreeMap::new()),
                request_id: String::new(),
                public: Vec::new(),
                confidential: Vec::new(),
            },
        )
        .await
        .unwrap()
}

async fn served(pool: &support::Pool, title: &str) {
    for _ in 0..500 {
        if !pool.served(title).is_empty() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("`{title}` never reached the model");
}

#[tokio::test]
async fn a_watcher_receives_instruction_events_before_the_summary() {
    let state = TempDir::new().unwrap();
    let (cores, pool) = support::pool("", say);
    pool.hold(FIRST);
    let daemon = start(support::with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    let job = launch_two(handle).await;
    let attached = handle.attach(job).await.unwrap();
    pool.release(FIRST);
    let (events, summary) = drain(attached).await;
    assert_eq!(summary.status, JobStatus::Done);
    assert_eq!(
        instruction_steps(&events),
        ["start L3", "end L3", "start L4", "end L4"]
    );
}

#[tokio::test]
async fn attaching_late_replays_the_instructions_already_run() {
    let state = TempDir::new().unwrap();
    let (cores, pool) = support::pool("", say);
    pool.hold(SECOND);
    let daemon = start(support::with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    let job = launch_two(handle).await;
    served(&pool, SECOND).await;
    let attached = handle.attach(job).await.unwrap();
    pool.release(SECOND);
    let (events, _) = drain(attached).await;
    assert_eq!(
        instruction_steps(&events),
        ["start L3", "end L3", "start L4", "end L4"]
    );
    let JobEvent::InstructionStarted { pid, text, .. } = &events
        .iter()
        .find(|event| matches!(event, JobEvent::InstructionStarted { line: 3, .. }))
        .unwrap()
    else {
        unreachable!();
    };
    assert_eq!((*pid, text.as_str()), (Pid(0), "Say hello"));
}

#[tokio::test]
async fn a_scope_denial_reaches_the_watcher_under_its_line() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    let (cores, _) = scripted(vec![(
        "Program notes, line 4",
        vec![
            call(
                0,
                "fs.write",
                json!({ "path": "note.txt", "content": "hello" }),
            ),
            call(1, "sys_exit", json!({ "result": "blocked", "code": 1 })),
        ],
    )]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    let handle = &daemon.handle;
    let installed = install_program(handle, NOTES).await;
    let caller = client(1000, "/usr/bin/caller");
    allow(handle, "notes", &caller).await;
    let job = handle
        .launch(
            caller.clone(),
            Launch {
                program: "notes".to_owned(),
                digest: installed.digest,
                arguments: Arguments::Text(BTreeMap::new()),
                request_id: String::new(),
                public: Vec::new(),
                confidential: Vec::new(),
            },
        )
        .await
        .unwrap();
    let (events, summary) = drain(handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        instruction_steps(&events),
        ["start L4", "denied fs.write Some(4)", "end L4"]
    );
}

fn run_program(name: &str, digest: Option<&str>, arguments: &[(&str, &str)]) -> Call {
    Call::RunProgram {
        name: name.to_owned(),
        digest: digest.map(str::to_owned),
        arguments: arguments
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        confidential: Vec::new(),
        request_id: None,
    }
}

async fn run_error(handle: &Handle, call: Call) -> RpcError {
    handle.registry(operator(), call).await.unwrap_err()
}

#[tokio::test]
async fn the_operator_runs_an_approved_program_without_allow() {
    let state = TempDir::new().unwrap();
    let (cores, _) = support::pool("", say);
    let daemon = start(support::with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    let installed = install_program(handle, TWO).await;
    let launched: Launched = registry_call(handle, run_program("two", None, &[])).await;
    assert_eq!(launched.program, "two");
    assert_eq!(launched.digest, installed.digest);
    let summary = finished(handle.attach(launched.job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
    assert_eq!(summary.output.as_deref(), Some("hi"));
}

#[tokio::test]
async fn run_program_with_another_digest_is_a_mismatch() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, TRIAGE).await;
    let error = run_error(
        handle,
        run_program("triage", Some("0000"), &[("t", "a ticket")]),
    )
    .await;
    assert_eq!(error.code, DIGEST_MISMATCH, "{error:?}");
    assert!(error.message.ends_with("nothing was run"), "{error:?}");
    assert!(!error.message.contains("approved"), "{error:?}");
}

#[tokio::test]
async fn a_format_one_program_cannot_be_run() {
    let state = TempDir::new().unwrap();
    let programs = state.path().join("programs");
    fs::create_dir_all(&programs).unwrap();
    fs::write(
        programs.join("two.json"),
        r#"{"format":1,"name":"two","can":[],"inputs":[],"body":[]}"#,
    )
    .unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let error = run_error(&daemon.handle, run_program("two", None, &[])).await;
    assert_eq!(error.code, REJECTED, "{error:?}");
    assert!(
        error
            .message
            .contains("compiled with format 1; reinstall it"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_pending_program_cannot_be_run() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    stage(handle, TRIAGE).await;
    let error = run_error(handle, run_program("triage", None, &[("t", "x")])).await;
    assert_eq!(error.code, NOT_FOUND, "{error:?}");
}

#[tokio::test]
async fn a_revoked_program_cannot_be_run() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let installed = install_program(handle, TRIAGE).await;
    handle
        .registry(
            operator(),
            Call::Revoke {
                digest: installed.digest.clone(),
            },
        )
        .await
        .unwrap();
    let error = run_error(handle, run_program("triage", None, &[("t", "x")])).await;
    assert_eq!(error.code, REJECTED, "{error:?}");
}

#[tokio::test]
async fn a_missing_input_is_invalid_input() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, TRIAGE).await;
    let error = run_error(handle, run_program("triage", None, &[])).await;
    assert_eq!(error.code, INVALID_INPUT, "{error:?}");
    let mut call = run_program("triage", None, &[("t", "x")]);
    if let Call::RunProgram { confidential, .. } = &mut call {
        confidential.push("nope".to_owned());
    }
    assert_eq!(run_error(handle, call).await.code, INVALID_INPUT);
}

#[tokio::test]
async fn the_same_request_id_returns_the_same_job() {
    let state = TempDir::new().unwrap();
    let (cores, _) = support::pool("", say);
    let daemon = start(support::with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, TWO).await;
    let mut call = run_program("two", None, &[]);
    if let Call::RunProgram { request_id, .. } = &mut call {
        *request_id = Some("once".to_owned());
    }
    let first: Launched = registry_call(handle, call.clone()).await;
    let second: Launched = registry_call(handle, call).await;
    assert_eq!(first.job, second.job);
}

#[tokio::test]
async fn the_operator_finds_a_repeated_request_after_the_program_changed() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let source = "Program sure\nInput ok: a mark, as yes or no\nInput n: a count, as an integer\n\nIf ok is yes:\n  Return n\nReturn n\n";
    let digest = install_program(handle, source).await.digest;
    let once = |digest: Option<&str>, ok: &str, n: &str| {
        let mut call = run_program("sure", digest, &[("ok", ok), ("n", n)]);
        if let Call::RunProgram { request_id, .. } = &mut call {
            *request_id = Some("once".to_owned());
        }
        call
    };
    let first: Launched = registry_call(handle, once(None, "yes", "4")).await;
    install_program(handle, &source.replace("a count", "a size")).await;

    let again: Launched = registry_call(handle, once(None, "yes", "4.0")).await;
    let named: Launched = registry_call(handle, once(Some(&digest), "yes", "4")).await;

    assert_eq!((&again.job, &again.digest), (&first.job, &digest));
    assert_eq!((&named.job, &named.digest), (&first.job, &digest));
    for other in [once(None, "no", "4"), once(None, "yes", "5")] {
        let error = run_error(handle, other).await;
        assert!(error.message.contains("already used"), "{error:?}");
    }
}

#[tokio::test]
async fn a_failed_program_has_a_reason_and_no_output() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![(
        "Program pick, line 3",
        vec![
            support::exit(0, "bogus"),
            support::exit(1, "bogus"),
            support::exit(2, "bogus"),
        ],
    )]);
    let daemon = start(support::with_file(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(
        handle,
        "Program pick\n\nDecide if it is late: yes or no, into a\nReturn a\n",
    )
    .await;
    let launched: Launched = registry_call(handle, run_program("pick", None, &[])).await;
    let summary = finished(handle.attach(launched.job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(summary.output, None);
    let reason = summary.failure.unwrap_or_default();
    assert!(
        reason.contains("line 3") && reason.contains("must be one of yes or no"),
        "{reason}"
    );
}

fn blocked_then_exit(_: &str, _: usize, step: usize, _: &[String]) -> support::Reply {
    match step {
        0 => call(
            step,
            "fs.write",
            json!({ "path": "notes/note.txt", "content": "hello" }),
        ),
        _ => call(step, "sys_exit", json!({ "result": "blocked", "code": 1 })),
    }
}

#[tokio::test]
async fn the_events_of_a_job_arrive_whole_and_in_order() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    fs::create_dir_all(root.path().join("notes")).unwrap();
    fs::create_dir(root.path().join("other")).unwrap();
    fs::write(root.path().join("other/note.txt"), "secret").unwrap();
    fs::hard_link(
        root.path().join("other/note.txt"),
        root.path().join("notes/note.txt"),
    )
    .unwrap();
    let (cores, pool) = support::pool(&file, blocked_then_exit);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    let handle = &daemon.handle;
    install_program(handle, NOTES).await;
    for round in 0..40 {
        pool.hold("Program notes");
        let launched: Launched = registry_call(handle, run_program("notes", None, &[])).await;
        let attached = handle.attach(launched.job).await.unwrap();
        pool.release("Program notes");
        let (events, _) = drain(attached).await;
        let steps: Vec<&str> = events
            .iter()
            .map(|event| match event {
                JobEvent::InstructionStarted { .. } => "started",
                JobEvent::TurnStarted { .. } => "turn",
                JobEvent::ToolStarted { .. } => "tool started",
                JobEvent::ToolFinished { .. } => "tool finished",
                JobEvent::ScopeDenied { .. } => "denied",
                JobEvent::InstructionEnded { .. } => "ended",
                _ => "other",
            })
            .skip_while(|step| *step != "tool started")
            .collect();
        assert_eq!(
            steps,
            ["tool started", "tool finished", "denied", "turn", "ended"],
            "round {round}: {events:?}"
        );
    }
}

#[test]
fn a_launcher_can_describe() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    install(&mut store, TRIAGE);
    let caller = client(1000, "/usr/bin/caller");

    store
        .allow("triage", caller.clone(), Access::Launch)
        .unwrap();

    assert!(store.permits("triage", &caller, Access::Describe));
    assert!(store.permits("triage", &caller, Access::Launch));
}

#[test]
fn allowing_again_replaces_the_access() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    install(&mut store, TRIAGE);
    let caller = client(1000, "/usr/bin/caller");
    for (access, launches) in [
        (Access::Describe, false),
        (Access::Launch, true),
        (Access::Describe, false),
    ] {
        store.allow("triage", caller.clone(), access).unwrap();

        for store in [&store, &ProgramStore::open(dir.path()).unwrap()] {
            assert!(store.permits("triage", &caller, Access::Describe));
            assert_eq!(store.permits("triage", &caller, Access::Launch), launches);
            let row = &store.rows()[0];
            assert_eq!(row.allowed.len() + row.readers.len(), 1, "{row:?}");
        }
    }
}

#[test]
fn an_old_allow_file_still_allows_launching() {
    let dir = TempDir::new().unwrap();
    install(&mut ProgramStore::open(dir.path()).unwrap(), TRIAGE);
    fs::write(
        dir.path().join("triage.allow.json"),
        r#"[{"uid":1000,"exe":"/usr/bin/caller"}]"#,
    )
    .unwrap();

    let store = ProgramStore::open(dir.path()).unwrap();

    let caller = client(1000, "/usr/bin/caller");
    assert!(store.permits("triage", &caller, Access::Launch));
}

#[test]
fn reinstalling_a_stale_program_leaves_its_clients_as_readers() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("triage.json"),
        r#"{"format":1,"name":"triage","can":["fs.read"],"inputs":[],"body":[]}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("triage.allow.json"),
        r#"[{"uid":1000,"exe":"/usr/bin/caller"}]"#,
    )
    .unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();

    install(&mut store, TRIAGE);

    let caller = client(1000, "/usr/bin/caller");
    assert!(store.permits("triage", &caller, Access::Describe));
    assert!(!store.permits("triage", &caller, Access::Launch));
}

fn whole_uid(uid: u32) -> Client {
    Client { uid, exe: None }
}

#[test]
fn an_old_allow_file_keeps_its_meaning() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    install(&mut store, TRIAGE);
    let old = r#"[{"uid":1000,"exe":"/usr/bin/caller"}]"#;
    fs::write(dir.path().join("triage.allow.json"), old).unwrap();

    let store = ProgramStore::open(dir.path()).unwrap();

    let caller = client(1000, "/usr/bin/caller");
    assert!(store.permits("triage", &caller, Access::Launch));
    assert!(!store.permits("triage", &whole_uid(1000), Access::Describe));
    assert!(!store.permits("triage", &client(1000, "/bin/other"), Access::Describe));
}

#[test]
fn the_widest_of_the_permits_that_cover_a_client_counts() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    install(&mut store, TRIAGE);
    let caller = client(1002, "/usr/bin/caller");
    for (permitted, access) in [
        (caller.clone(), Access::Describe),
        (whole_uid(1002), Access::Launch),
    ] {
        store.allow("triage", permitted, access).unwrap();
    }
    assert!(store.permits("triage", &caller, Access::Launch));
    assert!(store.permits("triage", &whole_uid(1002), Access::Launch));
    assert!(!store.permits("triage", &whole_uid(1003), Access::Describe));
}

#[test]
fn permits_left_by_a_removed_program_never_reach_a_new_one() {
    let dir = TempDir::new().unwrap();
    let orphan = dir.path().join("triage.allow.json");
    fs::write(&orphan, r#"[{"uid":1000,"exe":"/usr/bin/caller"}]"#).unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();

    install(&mut store, TRIAGE);

    let caller = client(1000, "/usr/bin/caller");
    for store in [&store, &ProgramStore::open(dir.path()).unwrap()] {
        assert!(!store.permits("triage", &caller, Access::Describe));
        assert!(store.rows()[0].readers.is_empty());
    }
    assert!(!orphan.exists());
}

#[test]
fn a_program_loses_its_permits_before_its_executable() {
    let dir = TempDir::new().unwrap();
    let mut store = ProgramStore::open(dir.path()).unwrap();
    install(&mut store, TRIAGE);
    let caller = client(1000, "/usr/bin/caller");
    store
        .allow("triage", caller.clone(), Access::Launch)
        .unwrap();
    let executable = dir.path().join("triage.json");
    fs::remove_file(&executable).unwrap();
    fs::create_dir(&executable).unwrap();

    assert!(store.remove("triage").is_err());

    assert!(!dir.path().join("triage.allow.json").exists());
    assert!(!store.permits("triage", &caller, Access::Describe));
}

#[test]
fn a_lock_class_must_exist_to_install_the_program_that_names_it() {
    let source = "Program ship\nCan sys_acquire on deploy\n\nShip it\n";
    let error = ProgramStore::build(
        compile_granting,
        source,
        &Phrases::builtin(),
        no_file_node,
        no_lock,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "`sys_acquire on deploy` needs a lock in [resources.deploy]"
    );
    let executable = ProgramStore::build(
        compile_granting,
        source,
        &Phrases::builtin(),
        no_file_node,
        |class| class == "deploy",
    )
    .unwrap();
    assert_eq!(executable.can_text(), vec!["sys_acquire on deploy"]);
}

const BASIC: &str = "Program basic\nCan fs.read\n\nOpen it, into t\nReturn t\n";

async fn checked(handle: &Handle, source: &str) -> Installed {
    registry_call(
        handle,
        Call::ProgramCheck {
            source: source.to_owned(),
            parts: BTreeMap::new(),
        },
    )
    .await
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.insert(path.clone(), Vec::new());
            found.extend(snapshot(&path));
        } else {
            found.insert(path.clone(), fs::read(&path).unwrap_or_default());
        }
    }
    found
}

fn with_files(state: &TempDir, root: &TempDir) -> grusmid::DaemonOptions {
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    support::with_file(state, &file)
}

#[tokio::test]
async fn checking_writes_nothing() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    stage(handle, TRIAGE).await;
    let inbox: Vec<InboxItem> = registry_call(handle, Call::Inbox).await;
    let before = snapshot(state.path());
    assert!(before.keys().any(|path| path.ends_with("audit.jsonl")));

    let check = checked(handle, &changed()).await;

    assert_eq!(check.state, ProgramState::Pending);
    assert_eq!(check.request, None);
    assert_eq!(snapshot(state.path()), before);
    let after: Vec<InboxItem> = registry_call(handle, Call::Inbox).await;
    assert_eq!(after, inbox);
}

#[tokio::test]
async fn the_check_and_the_install_give_the_same_digest() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    for source in [TRIAGE.to_owned(), changed()] {
        let check = checked(handle, &source).await;
        let staged = stage(handle, &source).await;
        assert_eq!(
            check,
            Installed {
                request: None,
                ..staged
            }
        );
        install_program(handle, &source).await;
    }
    let again = checked(handle, &changed()).await;
    assert_eq!(again.state, ProgramState::Approved);
}

#[tokio::test]
async fn the_check_shows_what_changed() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, TRIAGE).await;
    let wider = TRIAGE.replace("sys_mem_write", "sys_request_human");
    let check = checked(handle, &wider).await;
    assert_eq!(check.can, ["sys_mem_read", "sys_request_human"]);
    assert_eq!(
        check.previous_can,
        Some(vec!["sys_mem_read".to_owned(), "sys_mem_write".to_owned()])
    );
}

#[tokio::test]
async fn the_check_refuses_what_the_install_refuses() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let handle = &daemon.handle;
    let installed = install_program(handle, TRIAGE).await;
    handle
        .registry(
            operator(),
            Call::Revoke {
                digest: installed.digest,
            },
        )
        .await
        .unwrap();
    let scoped = "Program scoped\nCan docs.read in api/\n\nOpen it, into t\nReturn t\n";
    for (source, code) in [
        ("Program x\n", REJECTED),
        (TRIAGE, REJECTED),
        (scoped, NO_NODE),
    ] {
        let mut errors = Vec::new();
        for call in [
            Call::ProgramCheck {
                source: source.to_owned(),
                parts: BTreeMap::new(),
            },
            Call::ProgramInstall {
                source: source.to_owned(),
                approve: None,
                parts: BTreeMap::new(),
            },
        ] {
            errors.push(handle.registry(operator(), call).await.unwrap_err());
        }
        assert_eq!(errors[0].code, code, "{:?}", errors[0]);
        assert_eq!(errors[0], errors[1]);
    }
}

#[tokio::test]
async fn an_operation_without_a_node_is_a_warning() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![]);
    let daemon = start(with_files(&state, &root), cores).await.unwrap();
    let handle = &daemon.handle;
    assert_eq!(checked(handle, BASIC).await.unoffered, Vec::<String>::new());
    let wider = "Program basic\nCan docs.write, fs.read, jira.comment\n\nTell the operator \"hi\"\nReturn \"hi\"\n".to_owned();
    let check = checked(handle, &wider).await;
    assert_eq!(check.unoffered, ["docs.write", "jira.comment"]);
    assert_eq!(stage(handle, &wider).await.unoffered, check.unoffered);
    let approved: Installed = registry_call(
        handle,
        Call::ProgramInstall {
            source: wider,
            approve: Some(check.digest),
            parts: BTreeMap::new(),
        },
    )
    .await;
    assert_eq!(approved.unoffered, check.unoffered);
}

#[test]
fn a_commit_that_no_line_uses_needs_the_leave_of_its_node_too() {
    let refusal = |op: &str| (op == "mail.erase").then(|| "`mail.erase` commits".to_owned());
    let mut executable = compile("Program quiet\n\nReturn \"x\"\n").unwrap();
    assert_eq!(ProgramStore::check_commits(&executable, refusal), Ok(()));
    executable.can.push("mail.erase".parse().unwrap());
    assert_eq!(
        ProgramStore::check_commits(&executable, refusal),
        Err(ProgramError::Invalid("`mail.erase` commits".to_owned()))
    );
}

#[test]
fn a_kernel_call_needs_no_node() {
    let mut executable = compile(BASIC).unwrap();
    executable.can = ["fs.read", "fs.read in a/", "http.get"]
        .iter()
        .map(|text| text.parse().unwrap())
        .collect();
    for op in ["sys_clone", "sys_admin.notify"] {
        executable.can.push(Capability {
            op: op.to_owned(),
            scope: None,
        });
    }
    assert_eq!(
        ProgramStore::unoffered(&executable, |op| op == "http.get"),
        ["fs.read", "sys_admin.notify"]
    );
}
