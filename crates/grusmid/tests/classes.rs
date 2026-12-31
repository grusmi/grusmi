mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use grusmi_abi::control::{Call, Installed, JobStatus, ProgramState, REJECTED, RpcError};
use grusmid::{Handle, Started, start};
use serde_json::from_value;
use support::{Mail, WithMail, mail_node, operator, scripted, with_file};
use tempfile::TempDir;

const CLEANER: &str = "Program cleaner\n\nSend \"hello\" to ana@example.com\nErase the messages of trash\nReturn \"done\"\n";
const REFUSAL: &str = "line 4: `mail.erase` commits and the node `mail` does not allow it: its operator can add commit = [\"mail.erase\"]";

async fn daemon(state: &TempDir, commit: &[&str]) -> (Started, Arc<Mail>) {
    let mail = Arc::new(Mail::default());
    let (cores, _) = scripted(Vec::new());
    let options = with_file(state, &mail_node("public", commit));
    let daemon = start(options, WithMail(cores, mail.clone())).await.unwrap();
    (daemon, mail)
}

async fn install(handle: &Handle, source: &str) -> Result<Installed, RpcError> {
    let call = Call::ProgramInstall {
        source: source.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    let answer = handle.registry(operator(), call).await?;
    Ok(from_value(answer).unwrap())
}

#[tokio::test]
async fn a_program_that_commits_needs_the_leave_of_the_node() {
    let state = TempDir::new().unwrap();
    let (daemon, _) = daemon(&state, &[]).await;

    let check = Call::ProgramCheck {
        source: CLEANER.to_owned(),
        parts: BTreeMap::new(),
    };
    let checked = daemon.handle.registry(operator(), check).await;
    assert_eq!(checked.unwrap_err(), RpcError::new(REJECTED, REFUSAL));
    let refused = install(&daemon.handle, CLEANER).await;
    assert_eq!(refused.unwrap_err(), RpcError::new(REJECTED, REFUSAL));

    let quiet = CLEANER.replace("Erase the messages of trash\n", "");
    let staged = install(&daemon.handle, &quiet).await.unwrap();
    assert_eq!(staged.state, ProgramState::Pending);
}

#[tokio::test]
async fn a_program_that_commits_installs_where_the_operator_allowed_it() {
    let state = TempDir::new().unwrap();
    let (daemon, mail) = daemon(&state, &["mail.erase"]).await;

    let installed = support::install_program(&daemon.handle, CLEANER).await;
    assert_eq!(installed.state, ProgramState::Approved);
    let job = support::run_installed(&daemon.handle, "cleaner").await;
    let ended = support::finished(daemon.handle.attach(job).await.unwrap()).await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    let ops: Vec<String> = mail.sent().into_iter().map(|call| call.op).collect();
    assert_eq!(ops, ["mail.send", "mail.erase"]);
}

#[tokio::test]
async fn a_node_that_allows_something_that_does_not_commit_is_degraded() {
    let state = TempDir::new().unwrap();
    let (daemon, _) = daemon(&state, &["mail.send"]).await;
    let refused = install(&daemon.handle, CLEANER).await.unwrap_err();
    assert_eq!(refused.code, REJECTED);
    assert!(
        refused
            .message
            .contains("Send is an action and no node here offers it"),
        "{refused:?}"
    );
    let warning = daemon
        .warnings
        .iter()
        .find(|warning| warning.contains("`mail`"));
    assert!(
        warning.is_some_and(|warning| warning.contains("allows `mail.send` to commit")),
        "{:?}",
        daemon.warnings
    );
}
