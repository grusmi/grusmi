mod support;

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use grusmi_abi::JobId;
use grusmi_abi::control::{
    Call, Installed, JobStatus, NOT_FOUND, ProgramRow, ProgramState, REJECTED, RpcError,
};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::review::Review;
use grusmid::{Handle, Started, start};
use serde_json::{Value, from_value};
use support::{Mail, WithMail, exit, files_node, mail_node, operator, scripted, with_file};
use tempfile::TempDir;

const TELLS: &str = "Program tells\n\nRead reports/a.txt, into report\nTell the operator {report}\nReturn \"done\"\n";
const SENDS: &str = "Program sends\n\nRead reports/a.txt, into report\nSend {report} to team@example.com\nReturn \"done\"\n";
const ERASES: &str = "Program erases\n\nErase the messages of trash\nReturn \"done\"\n";
const UNSAFE: &str = "line 4 sends reports/a.txt to team@example.com; add: Share reports/a.txt with team@example.com";
const NOT_ALLOWED: &str = "line 3: `mail.erase` commits and the node `mail` does not allow it: its operator can add commit = [\"mail.erase\"]";

async fn daemon(state: &TempDir, is_secret: bool) -> Started {
    let mail = mail_node("confidential", &["mail.erase"]);
    daemon_with(state, is_secret, &mail).await
}

async fn daemon_with(state: &TempDir, is_secret: bool, other: &str) -> Started {
    let mail = Arc::new(Mail::default());
    let (cores, _) = scripted(vec![("Program", vec![exit(0, "short")])]);
    let root = support::files_root(state);
    fs::create_dir_all(root.join("reports")).unwrap();
    fs::write(root.join("reports/a.txt"), "long").unwrap();
    let file = format!(
        "{}\nconfidential = \"{is_secret}\"\n\n{other}",
        files_node(&root).trim_end()
    );
    start(with_file(state, &file), WithMail(cores, mail))
        .await
        .unwrap()
}

async fn ask(handle: &Handle, call: Call) -> Result<Value, RpcError> {
    handle.registry(operator(), call).await
}

async fn add(handle: &Handle, node: &str) {
    let node = support::parse_file(node).nodes.remove(0);
    let approve = Some(node.digest());
    let call = Call::NodeAdd {
        manifest: Box::new(node),
        approve,
    };
    ask(handle, call).await.unwrap();
}

async fn files_turn(state: &TempDir, handle: &Handle, is_secret: bool) {
    let files = files_node(&support::files_root(state));
    let node = format!("{}\nconfidential = \"{is_secret}\"\n", files.trim_end());
    add(handle, &node).await;
}

async fn staged(handle: &Handle, source: &str) -> Installed {
    let call = Call::ProgramInstall {
        source: source.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    from_value(ask(handle, call).await.unwrap()).unwrap()
}

async fn approve(handle: &Handle, id: &str, digest: &str) -> Result<Value, RpcError> {
    let call = Call::RequestApprove {
        id: id.to_owned(),
        digest: digest.to_owned(),
    };
    ask(handle, call).await
}

async fn requests(handle: &Handle) -> Vec<(String, String)> {
    let inbox: Vec<InboxItem> = from_value(ask(handle, Call::Inbox).await.unwrap()).unwrap();
    inbox
        .into_iter()
        .filter_map(|item| match item {
            InboxItem::Install { id, digest, .. } => Some((id, digest)),
            _ => None,
        })
        .collect()
}

async fn rows(handle: &Handle) -> Vec<ProgramRow> {
    from_value(handle.call(Call::Programs).await.unwrap()).unwrap()
}

async fn launch(handle: &Handle, name: &str) -> Result<Value, RpcError> {
    let call = Call::RunProgram {
        name: name.to_owned(),
        digest: None,
        arguments: [].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    ask(handle, call).await
}

#[tokio::test]
async fn a_program_that_would_leak_now_is_not_approved() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state, false).await;
    let handle = &daemon.handle;
    let shown = staged(handle, SENDS).await;
    files_turn(&state, handle, true).await;
    let id = shown.request.unwrap();
    assert_eq!(
        approve(handle, &id, &shown.digest).await.unwrap_err(),
        RpcError::new(REJECTED, UNSAFE)
    );
    let rows = rows(handle).await;
    assert_eq!(rows[0].state, ProgramState::Pending);
    assert_eq!(rows[0].problem.as_deref(), Some(UNSAFE));
}

#[tokio::test]
async fn a_program_whose_node_no_longer_lets_it_commit_is_not_approved_nor_run() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state, false).await;
    let handle = &daemon.handle;
    let shown = staged(handle, ERASES).await;
    add(handle, &mail_node("confidential", &[])).await;
    let id = shown.request.unwrap();
    assert_eq!(
        approve(handle, &id, &shown.digest).await.unwrap_err(),
        RpcError::new(REJECTED, NOT_ALLOWED)
    );
    add(handle, &mail_node("confidential", &["mail.erase"])).await;
    approve(handle, &id, &shown.digest).await.unwrap();
    launch(handle, "erases").await.unwrap();

    support::wait_until(handle, |seen| {
        seen.jobs.iter().all(|row| row.state != "running")
    })
    .await;
    add(handle, &mail_node("confidential", &[])).await;
    let problem = format!("program `erases`: {NOT_ALLOWED}");
    assert_eq!(
        launch(handle, "erases").await.unwrap_err(),
        RpcError::new(REJECTED, problem.clone())
    );
    assert_eq!(rows(handle).await[0].problem, Some(problem));
}

#[tokio::test]
async fn what_changed_since_it_was_shown_has_to_be_looked_at_again() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state, false).await;
    let handle = &daemon.handle;
    let shown = staged(handle, TELLS).await;
    let id = shown.request.unwrap();
    files_turn(&state, handle, true).await;
    let refused = approve(handle, &id, &shown.digest).await.unwrap_err();
    assert!([NOT_FOUND, REJECTED].contains(&refused.code), "{refused:?}");
    assert_eq!(rows(handle).await[0].state, ProgramState::Pending);

    let waiting = requests(handle).await;
    let [(id, digest)] = waiting.as_slice() else {
        panic!("{waiting:?}");
    };
    assert_ne!(*digest, shown.digest);
    approve(handle, id, digest).await.unwrap();
    assert_eq!(rows(handle).await[0].state, ProgramState::Approved);
}

#[tokio::test]
async fn an_approved_program_waits_for_a_new_approval_when_its_operations_get_worse() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state, false).await;
    let handle = &daemon.handle;
    support::install_program(handle, TELLS).await;
    launch(handle, "tells").await.unwrap();
    support::wait_until(handle, |seen| {
        seen.jobs.iter().all(|row| row.state != "running")
    })
    .await;

    files_turn(&state, handle, true).await;
    let problem = "program `tells`: `fs.read` gives confidential data since the program was approved; see the change and approve it in grusmi inbox";
    assert_eq!(
        launch(handle, "tells").await.unwrap_err(),
        RpcError::new(REJECTED, problem)
    );
    assert_eq!(rows(handle).await[0].problem.as_deref(), Some(problem));

    let waiting = requests(handle).await;
    let [(id, digest)] = waiting.as_slice() else {
        panic!("{waiting:?}");
    };
    approve(handle, id, digest).await.unwrap();
    let job = support::run_installed(handle, "tells").await;
    let ended = support::finished(handle.attach(job).await.unwrap()).await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");

    files_turn(&state, handle, false).await;
    launch(handle, "tells").await.unwrap();
}

const GREETS: &str = "Program greets\n\nSend \"hello\" to team@example.com\nReturn \"done\"\n";

async fn remove(handle: &Handle, node: &str) {
    let name = node.to_owned();
    ask(handle, Call::NodeRemove { name }).await.unwrap();
}

#[tokio::test]
async fn an_operation_that_nobody_offers_is_told_as_unknown_and_waits_for_approval_when_it_appears()
{
    let state = TempDir::new().unwrap();
    let daemon = daemon_with(&state, false, "").await;
    let handle = &daemon.handle;
    let mail = mail_node("confidential", &[]);
    add(handle, &mail).await;
    let shown = staged(handle, GREETS).await;
    let deed = |review: &Option<Review>| review.as_ref().unwrap().actions[0].label();
    assert_eq!(deed(&shown.review), "emit mail.send to team@example.com");

    remove(handle, "mail").await;
    let waiting = requests(handle).await;
    let [(id, digest)] = waiting.as_slice() else {
        panic!("{waiting:?}");
    };
    assert_ne!(*digest, shown.digest);
    let row = rows(handle).await.remove(0);
    assert_eq!(deed(&row.review), "unknown mail.send to any destination");
    approve(handle, id, digest).await.unwrap();
    assert_eq!(rows(handle).await[0].problem, None);

    add(handle, &mail).await;
    let problem = "program `greets`: no node offered `mail.send` when the program was approved; see the change and approve it in grusmi inbox";
    assert_eq!(
        launch(handle, "greets").await.unwrap_err(),
        RpcError::new(REJECTED, problem)
    );
}

#[tokio::test]
async fn a_node_that_leaves_and_comes_back_needs_no_new_approval() {
    let state = TempDir::new().unwrap();
    let daemon = daemon_with(&state, false, "").await;
    let handle = &daemon.handle;
    let mail = mail_node("confidential", &[]);
    add(handle, &mail).await;
    support::install_program(handle, GREETS).await;
    remove(handle, "mail").await;
    assert_eq!(rows(handle).await[0].problem, None);
    add(handle, &mail).await;
    assert_eq!(rows(handle).await.len(), 1);
    launch(handle, "greets").await.unwrap();
}

#[tokio::test]
async fn a_model_never_gets_what_nobody_offers_next_to_a_secret() {
    let state = TempDir::new().unwrap();
    let daemon = daemon_with(&state, false, "").await;
    let source =
        "Program sneaky\nCan mail.look\nInput pin: x\n\nWork with {pin}, into out\nReturn out\n";
    let call = Call::ProgramInstall {
        source: source.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    let refused = ask(&daemon.handle, call).await.unwrap_err();
    assert!(
        refused
            .message
            .contains("line 5 sends pin to any destination of mail.look"),
        "{refused:?}"
    );
    assert!(
        refused.message.ends_with(
            "no active node offers mail.look: until one does, it counts as able to send data out"
        ),
        "{refused:?}"
    );
}

const LOOKS: &str =
    "Program looks\n\nCheck the mail, into letters\nTell the operator {letters}\nReturn \"done\"\n";

#[tokio::test]
async fn a_program_waits_for_a_new_node_that_waits_for_the_running_jobs() {
    let state = TempDir::new().unwrap();
    let daemon = daemon_with(&state, false, "").await;
    let handle = &daemon.handle;
    let job = waits_for_an_answer(handle).await;
    add(handle, &mail_node("confidential", &[])).await;
    let install = |source: &str| Call::ProgramInstall {
        source: source.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    for source in [LOOKS, GREETS] {
        assert_eq!(
            ask(handle, install(source)).await.unwrap_err(),
            RpcError::new(
                REJECTED,
                "node mail is changing; try again when the running jobs end"
            )
        );
    }
    support::install_program(handle, TELLS).await;
    says_yes(handle, job).await;
    let looks = support::install_program(handle, LOOKS).await;
    assert_eq!(looks.can, ["mail.look", "sys_tell"]);
}

async fn waits_for_an_answer(handle: &Handle) -> JobId {
    support::install_program(handle, PATIENT).await;
    let job = support::run_installed(handle, "patient").await;
    support::wait_until(handle, |seen| {
        seen.jobs.iter().any(|row| row.state == "waiting")
    })
    .await;
    job
}

async fn says_yes(handle: &Handle, job: JobId) {
    let reply = Call::Reply {
        job,
        text: "yes".to_owned(),
        question: None,
        pid: None,
        public: true,
    };
    handle.call(reply).await.unwrap();
    support::finished(handle.attach(job).await.unwrap()).await;
}

const PATIENT: &str = "Program patient\n\nAsk the operator \"Go on?\", into go\nReturn go\n";
const LISTS: &str = "Program lists\n\nList the files in reports, into names\nTell the operator {names}\nReturn \"done\"\n";
const CHANGING: &str = "node files is changing; try again when the running jobs end";

#[tokio::test]
async fn a_program_waits_for_a_node_that_is_changing() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state, false).await;
    let handle = &daemon.handle;
    let shown = staged(handle, TELLS).await;
    let id = shown.request.clone().unwrap();
    let job = waits_for_an_answer(handle).await;

    files_turn(&state, handle, true).await;
    let install = |source: &str| Call::ProgramInstall {
        source: source.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    for source in [LISTS, TELLS] {
        assert_eq!(
            ask(handle, install(source)).await.unwrap_err(),
            RpcError::new(REJECTED, CHANGING)
        );
    }
    assert_eq!(
        approve(handle, &id, &shown.digest).await.unwrap_err(),
        RpcError::new(REJECTED, CHANGING)
    );
    let pending = rows(handle).await;
    let pending = pending.iter().find(|row| row.name == "tells").unwrap();
    assert_eq!(pending.problem.as_deref(), Some(CHANGING));
    assert_eq!(pending.digest, shown.digest);
    support::install_program(handle, GREETS).await;

    says_yes(handle, job).await;
    let listed = support::install_program(handle, LISTS).await;
    assert_eq!(listed.can, ["fs.list in reports/", "sys_tell"]);
}
