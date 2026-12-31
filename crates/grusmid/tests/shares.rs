mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use grusmi_abi::control::{
    Access, Call, Installed, JobStatus, JobSummary, ProgramRow, ProgramState, REJECTED, RpcError,
};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::review::{Action, DataFlow, Repeated, Review};
use grusmi_abi::{BlockCause, JobId};
use grusmid::{Described, Handle, Started, start};
use serde_json::{Value, from_value, json};
use support::{Mail, WithMail, exit, files_node, mail_node, operator, scripted, with_file};
use tempfile::TempDir;

const BRIEF: &str = "Program brief\nInput file (public): x, as a file name\n\nRead reports/{file}, into report\nSummarize {report}, into summary\nSend {summary} to team@example.com\nReturn summary\n";
const REFUSAL: &str =
    "line 6 sends reports/ to team@example.com; add: Share reports/ with team@example.com";

fn sharing(source: &str) -> String {
    source.replace("\n\nRead", "\nShare reports/ with team@example.com\n\nRead")
}

async fn daemon(state: &TempDir, level: &str, is_secret: bool) -> (Started, Arc<Mail>) {
    let mail = Arc::new(Mail::default());
    let (cores, _) = scripted(vec![("Program brief", vec![exit(0, "short")])]);
    let root = support::files_root(state);
    fs::create_dir_all(root.join("reports")).unwrap();
    fs::write(root.join("reports/a.txt"), "long").unwrap();
    let files = files_node(&root).trim_end().to_owned();
    let file = format!(
        "{files}\nconfidential = \"{is_secret}\"\n\n{}",
        mail_node(level, &[])
    );
    let options = with_file(state, &file);
    let daemon = start(options, WithMail(cores, mail.clone())).await.unwrap();
    assert_eq!(daemon.warnings, Vec::<String>::new());
    (daemon, mail)
}

async fn ask(handle: &Handle, call: Call) -> Result<Value, RpcError> {
    handle.registry(operator(), call).await
}

fn both(source: &str) -> [Call; 2] {
    [
        Call::ProgramCheck {
            source: source.to_owned(),
            parts: BTreeMap::new(),
        },
        Call::ProgramInstall {
            source: source.to_owned(),
            approve: None,
            parts: BTreeMap::new(),
        },
    ]
}

#[tokio::test]
async fn a_secret_that_leaves_is_not_installed_until_the_program_shares_it() {
    let state = TempDir::new().unwrap();
    let (daemon, _) = daemon(&state, "confidential", true).await;
    for call in both(BRIEF) {
        let refused = ask(&daemon.handle, call).await.unwrap_err();
        assert_eq!(refused, RpcError::new(REJECTED, REFUSAL));
    }
    let programs = daemon.handle.call(Call::Programs).await.unwrap();
    assert_eq!(programs, json!([]));
    for call in both(&sharing(BRIEF)) {
        let accepted = ask(&daemon.handle, call).await.unwrap();
        let installed: Installed = from_value(accepted).unwrap();
        assert_eq!(installed.name, "brief");
    }
}

#[tokio::test]
async fn a_refused_install_gives_every_missing_share_and_they_are_enough() {
    let state = TempDir::new().unwrap();
    let (daemon, _) = daemon(&state, "confidential", true).await;
    let source = BRIEF.replace(
        "Send {summary}",
        "Send {report} to ana@example.com\nSend {report} to team@example.com\nSend {summary}",
    );
    let shares = "Share reports/ with ana@example.com\nShare reports/ with team@example.com";
    let refusal = format!(
        "line 6 sends reports/ to ana@example.com\nline 7 sends reports/ to team@example.com\nadd:\n{shares}"
    );
    for call in both(&source) {
        let refused = ask(&daemon.handle, call).await.unwrap_err();
        assert_eq!(refused, RpcError::new(REJECTED, refusal.clone()));
    }
    let shared = source.replacen("\n\n", &format!("\n{shares}\n\n"), 1);
    for call in both(&shared) {
        ask(&daemon.handle, call).await.unwrap();
    }
}

#[tokio::test]
async fn what_a_public_node_gives_needs_no_share() {
    let state = TempDir::new().unwrap();
    let (daemon, _) = daemon(&state, "public", false).await;
    for call in both(BRIEF) {
        ask(&daemon.handle, call).await.unwrap();
    }
}

async fn briefed() -> (JobStatus, Option<String>, Vec<Value>) {
    let state = TempDir::new().unwrap();
    let (daemon, mail) = daemon(&state, "confidential", true).await;
    support::install_program(&daemon.handle, &sharing(BRIEF)).await;
    let run = Call::RunProgram {
        name: "brief".to_owned(),
        digest: None,
        arguments: [("file".to_owned(), "a.txt".to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = ask(&daemon.handle, run).await.unwrap();
    let job = from_value(launched["job"].clone()).unwrap();
    let ended = support::finished(daemon.handle.attach(job).await.unwrap()).await;
    let sent = mail.sent().into_iter().map(|call| call.arguments).collect();
    (ended.status, ended.failure, sent)
}

#[tokio::test]
async fn a_shared_secret_leaves_only_through_a_node_that_admits_it() {
    let (status, failure, sent) = briefed().await;
    assert_eq!(status, JobStatus::Done, "{failure:?}");
    assert_eq!(
        sent,
        [json!({ "content": "short", "to": "team@example.com" })]
    );

    let state = TempDir::new().unwrap();
    let (daemon, _) = daemon(&state, "public", true).await;
    let refusal =
        "line 7 sends reports/ to team@example.com and the node `mail` takes only public data";
    for call in both(&sharing(BRIEF)) {
        let refused = ask(&daemon.handle, call).await.unwrap_err();
        assert_eq!(refused, RpcError::new(REJECTED, refusal));
    }
}

const PATIENT: &str = "Program patient\nShare operator with team@example.com\n\nRead reports/a.txt, into report\nAsk the operator \"Send it?\", as yes or no, into go\nIf go is yes:\n  Send {report} to team@example.com\nReturn \"done\"\n";

async fn waits_for_an_answer(handle: &Handle) -> JobId {
    let job = support::run_installed(handle, "patient").await;
    is_waiting(handle, job).await;
    job
}

async fn is_waiting(handle: &Handle, job: JobId) {
    support::wait_until(handle, |seen| {
        let mut rows = seen.jobs.iter();
        rows.any(|row| row.job == job && row.state == "waiting")
    })
    .await;
}

async fn replies_yes(handle: &Handle, job: JobId) {
    let reply = Call::Reply {
        job,
        text: "yes".to_owned(),
        question: None,
        pid: None,
        public: true,
    };
    handle.call(reply).await.unwrap();
}

async fn says_yes(handle: &Handle, job: JobId) -> JobSummary {
    replies_yes(handle, job).await;
    support::finished(handle.attach(job).await.unwrap()).await
}

async fn turns_confidential(state: &TempDir, handle: &Handle) {
    add_folder(handle, "files", &support::files_root(state), true).await;
}

async fn add_folder(handle: &Handle, name: &str, root: &Path, confidential: bool) {
    let file = files_node(root).replace("\"files\"\ndriver", &format!("\"{name}\"\ndriver"));
    let file = format!("{}\nconfidential = \"{confidential}\"\n", file.trim_end());
    let node = support::parse_file(&file).nodes.remove(0);
    let approve = Some(node.digest());
    let add = Call::NodeAdd {
        manifest: Box::new(node),
        approve,
    };
    ask(handle, add).await.unwrap();
}

#[tokio::test]
async fn a_running_job_stops_at_the_way_out_when_its_source_turns_confidential() {
    for turns in [false, true] {
        let state = TempDir::new().unwrap();
        let (daemon, mail) = daemon(&state, "confidential", false).await;
        let handle = &daemon.handle;
        support::install_program(handle, PATIENT).await;
        let job = waits_for_an_answer(handle).await;
        if turns {
            turns_confidential(&state, handle).await;
        }
        let ended = says_yes(handle, job).await;
        assert_eq!(mail.sent().is_empty(), turns, "{ended:?}");
        let status = if turns {
            JobStatus::Failed
        } else {
            JobStatus::Done
        };
        assert_eq!(ended.status, status, "{ended:?}");
        if turns {
            assert_eq!(ended.blocked[0].block.cause, BlockCause::Leak);
        }
    }
}

#[tokio::test]
async fn a_running_job_stops_when_its_source_turns_confidential_with_another_name() {
    let state = TempDir::new().unwrap();
    let docs = TempDir::new().unwrap();
    fs::write(docs.path().join("a.txt"), "the price is 5").unwrap();
    let (daemon, mail) = daemon(&state, "confidential", false).await;
    let handle = &daemon.handle;
    add_folder(handle, "docs", docs.path(), false).await;
    let source = PATIENT.replace("Read reports/a.txt", "Read a.txt, using docs");
    support::install_program(handle, &source).await;
    let job = waits_for_an_answer(handle).await;
    let name = "docs".to_owned();
    ask(handle, Call::NodeRemove { name }).await.unwrap();
    add_folder(handle, "vault", docs.path(), true).await;

    let ended = says_yes(handle, job).await;

    assert_eq!(ended.status, JobStatus::Failed, "{ended:?}");
    assert_eq!(ended.blocked[0].block.cause, BlockCause::Leak);
    assert!(mail.sent().is_empty());
}

const COPIER: &str = "Program patient\nShare briefs/ with team@example.com\nShare operator with team@example.com\n\nRead reports/a.txt, into report\nSave {report} to briefs/out.txt\nAsk the operator \"Go on?\", as yes or no, into go\nIf go is yes:\n  Read briefs/out.txt, into copy\n  Ask the operator \"Sure?\", as yes or no, into sure\n  If sure is yes:\n    Send {copy} to team@example.com\nReturn \"done\"\n";

#[tokio::test]
async fn a_copy_keeps_its_source_after_a_restart() {
    let state = TempDir::new().unwrap();
    let (first, _) = daemon(&state, "confidential", false).await;
    support::install_program(&first.handle, COPIER).await;
    let job = waits_for_an_answer(&first.handle).await;
    first.handle.stop();
    first.task.await.unwrap().unwrap();

    let (second, mail) = daemon(&state, "confidential", false).await;
    is_waiting(&second.handle, job).await;
    replies_yes(&second.handle, job).await;
    support::wait_until(&second.handle, |seen| format!("{seen:?}").contains("Sure?")).await;
    turns_confidential(&state, &second.handle).await;
    let ended = says_yes(&second.handle, job).await;
    let failure = ended.failure.clone().unwrap_or_default();
    assert!(
        failure.starts_with("line 12: blocked: mail.send"),
        "{ended:?}"
    );
    assert_eq!(ended.blocked[0].block.cause, BlockCause::Leak);
    assert!(mail.sent().is_empty());
}

#[tokio::test]
async fn an_installed_program_does_not_start_again_after_its_source_turns_confidential() {
    let state = TempDir::new().unwrap();
    let (daemon, mail) = daemon(&state, "confidential", false).await;
    let handle = &daemon.handle;
    support::install_program(handle, PATIENT).await;
    assert_eq!(problem(handle).await, None);
    turns_confidential(&state, handle).await;
    let refusal = "line 7 sends reports/a.txt to team@example.com; add: Share reports/a.txt with team@example.com";
    let refusal = format!("program `patient`: {refusal}");
    let run = Call::RunProgram {
        name: "patient".to_owned(),
        digest: None,
        arguments: [].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    assert_eq!(
        ask(handle, run).await.unwrap_err(),
        RpcError::new(REJECTED, refusal.clone())
    );
    assert!(mail.sent().is_empty());
    assert_eq!(problem(handle).await, Some(refusal));
}

async fn problem(handle: &Handle) -> Option<String> {
    let rows = handle.call(Call::Programs).await.unwrap();
    let rows: Vec<ProgramRow> = from_value(rows).unwrap();
    assert_eq!(rows[0].state, ProgramState::Approved);
    rows[0].problem.clone()
}

async fn asked(handle: &Handle, source: &str) -> Installed {
    let install = Call::ProgramInstall {
        source: source.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    from_value(ask(handle, install).await.unwrap()).unwrap()
}

#[tokio::test]
async fn who_approves_sees_what_leaves_everywhere_and_what_a_share_changes() {
    let state = TempDir::new().unwrap();
    let (daemon, _) = daemon(&state, "confidential", true).await;
    let handle = &daemon.handle;
    let staged = asked(handle, &sharing(BRIEF)).await;
    let review = staged.review.clone().unwrap();
    assert_eq!(staged.previous_review, None);
    let deeds: Vec<String> = review.actions.iter().map(Action::label).collect();
    assert_eq!(
        deeds,
        [
            "observe fs.read in reports/",
            "emit mail.send to team@example.com"
        ]
    );
    let secret = &review.flows[0];
    assert!(secret.confidential && secret.untrusted);
    assert_eq!(secret.shares, ["Share reports/ with team@example.com"]);

    let inbox: Vec<InboxItem> = from_value(ask(handle, Call::Inbox).await.unwrap()).unwrap();
    let InboxItem::Install {
        review: waiting, ..
    } = &inbox[0]
    else {
        panic!("{inbox:?}");
    };
    assert_eq!(waiting.as_deref(), Some(&review));

    support::install_program(handle, &sharing(BRIEF)).await;
    let rows: Vec<ProgramRow> = from_value(handle.call(Call::Programs).await.unwrap()).unwrap();
    assert_eq!(rows[0].review.as_ref(), Some(&review));

    let wider = sharing(BRIEF).replace("\n\nRead", "\nShare model with team@example.com\n\nRead");
    let update = asked(handle, &wider).await;
    assert_eq!(update.previous_review.as_ref(), Some(&review));
    assert_eq!(
        update.review.unwrap().changes_since(&review),
        [
            "+ leaves: public model to team@example.com, untrusted (Share model with team@example.com)",
            "- leaves: public model to team@example.com, untrusted",
        ]
    );
}

#[tokio::test]
async fn a_program_describes_what_it_sends_to_whom_may_run_it() {
    let state = TempDir::new().unwrap();
    let (daemon, _) = daemon(&state, "confidential", true).await;
    let handle = &daemon.handle;
    support::install_program(handle, &sharing(BRIEF)).await;
    let client = operator();
    let allow = Call::Allow {
        program: "brief".to_owned(),
        uid: client.uid,
        exe: client.exe.clone(),
        access: Access::Describe,
    };
    handle.call(allow).await.unwrap();
    let described = handle.describe(client, "brief".to_owned()).await.unwrap();
    assert!(described.review.flows[0].confidential);
    let reply = grusmid::describe_reply(&described);
    let secret = &reply.flows[0];
    assert_eq!(
        (secret.source.as_str(), secret.destination.as_str()),
        ("reports/", "team@example.com")
    );
    assert!(secret.confidential && secret.untrusted);
    assert_eq!(secret.shares, ["Share reports/ with team@example.com"]);
    assert_eq!(secret.lines, [7]);
    assert_eq!(reply.actions[1].destinations, ["team@example.com"]);
}

#[test]
fn a_description_tells_which_lines_of_a_flow_repeat() {
    let flow = DataFlow {
        source: "reports/".to_owned(),
        destination: "team@example.com".to_owned(),
        confidential: false,
        untrusted: false,
        shares: Vec::new(),
        lines: vec![5, 8],
    };
    let review = Review {
        flows: vec![flow],
        repeats: vec![Repeated {
            line: 8,
            what: "Send {summary}".to_owned(),
        }],
        ..Review::default()
    };
    let executable = support::compile("Program brief\nReturn \"sent\"\n").unwrap();
    let reply = grusmid::describe_reply(&Described { executable, review });
    assert_eq!(reply.flows[0].lines, [5, 8]);
    assert_eq!(reply.flows[0].repeats, [8]);
}

#[test]
fn a_description_tells_the_public_inputs_and_the_shares_that_nothing_uses() {
    let source = "Program brief\nInput city (public): x\nInput pin: x\n\nTell the operator {city}\nTell the operator {pin}\nReturn \"sent\"\n";
    let executable = support::compile(source).unwrap();
    let review = Review {
        unused_shares: vec!["Share pin with a.com".to_owned()],
        ..Review::default()
    };
    let reply = grusmid::describe_reply(&Described { executable, review });
    let public: Vec<(&str, bool)> = reply
        .inputs
        .iter()
        .map(|input| (input.name.as_str(), input.public))
        .collect();
    assert_eq!(public, [("city", true), ("pin", false)]);
    assert_eq!(reply.unused_shares, ["Share pin with a.com"]);
}
