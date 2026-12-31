mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use grusmi_abi::control::{Call, JobStatus, PsResult, REJECTED, RpcError};
use grusmi_abi::{Input, JobId, LogLine, Pid};
use grusmi_hal::DeviceDriver;
use grusmi_proto::v1::{Agent, DescribeReply, Resource, Sending};
use grusmi_runtime::External;
use grusmid::{Described, Handle, Started, start};
use serde_json::json;
use support::{
    Mail, Reply, WithMail, assert_replays_with, call, crash, exit, finished, mail_node, operator,
    run, scripted, wait_until, wal, with_file,
};
use tempfile::TempDir;

const HERALD: &str = "Program herald\nShare mail with team@example.com\n\nAgent using mail to send to team@example.com, up to 20 actions and 2 messages, into notes:\n  Tell the team.\nReturn notes\n";

fn send(step: usize, content: &str) -> Reply {
    call(step, "mail.send", json!({ "content": content }))
}

async fn daemon(state: &TempDir, mail: &Arc<Mail>, replies: Vec<Reply>) -> Started {
    let node = mail_node("public", &[]);
    let (cores, _) = scripted(vec![("herald", replies)]);
    start(with_file(state, &node), WithMail(cores, mail.clone()))
        .await
        .unwrap()
}

fn is_calling(result: &PsResult) -> bool {
    result.jobs.iter().any(|row| row.state == "calling")
}

fn delivered(state: &TempDir) -> usize {
    let is_answer = |line: &&LogLine| {
        matches!(
            line,
            LogLine::Input {
                input: Input::ToolCompleted { pid: Pid(_), .. },
                ..
            }
        )
    };
    wal(state).iter().filter(is_answer).count()
}

fn sent(mail: &Mail) -> Vec<serde_json::Value> {
    mail.sent().into_iter().map(|call| call.arguments).collect()
}

#[tokio::test]
async fn a_restart_gives_no_messages_back() {
    let state = TempDir::new().unwrap();
    let mail = Arc::new(Mail::default());
    let first = daemon(&state, &mail, vec![send(0, "one")]).await;
    run(&first.handle, "herald", HERALD).await;
    wait_until(&first.handle, |_| delivered(&state) == 1).await;
    wait_until(&first.handle, is_calling).await;
    crash(first).await;

    let replies = vec![send(1, "two"), send(2, "three"), exit(3, "told")];
    let second = daemon(&state, &mail, replies).await;
    let summary = finished(second.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(
        sent(&mail),
        ["one", "two"].map(|content| json!({ "content": content, "to": "team@example.com" }))
    );
    assert!(mail.sent().iter().all(|call| call.scope.is_empty()));
    let external = External {
        devices: [("mail".to_owned(), mail as Arc<dyn DeviceDriver>)].into(),
        ..External::default()
    };
    assert_replays_with(&state, &external);
}

fn described(source: &str) -> DescribeReply {
    let ops = grusmi_testkit::mail_manifest().ops;
    let phrases = grusmi_lang::Phrases::new(&ops).unwrap();
    let executable = grusmi_lang::compile(source, &phrases).unwrap();
    let review =
        grusmi_abi::review::review(&executable, &|name| ops.iter().find(|op| op.name == name));
    grusmid::describe_reply(&Described { executable, review })
}

async fn check(handle: &Handle, source: String) -> Result<serde_json::Value, RpcError> {
    let call = Call::ProgramCheck {
        source,
        parts: BTreeMap::new(),
    };
    handle.registry(operator(), call).await
}

#[tokio::test]
async fn an_agent_only_writes_to_whom_the_node_admits() {
    let state = TempDir::new().unwrap();
    let daemon = daemon(&state, &Arc::new(Mail::default()), Vec::new()).await;
    assert!(check(&daemon.handle, HERALD.to_owned()).await.is_ok());
    let source = HERALD
        .replace(
            "send to team@example.com",
            "send to team@example.com and eva@example.com",
        )
        .replace("\n\nAgent", "\nShare mail with eva@example.com\n\nAgent");
    assert_eq!(
        check(&daemon.handle, source).await.unwrap_err(),
        RpcError::new(
            REJECTED,
            "line 5: the node `mail` does not admit eva@example.com for `mail.send`: its operator can add it to the setting `to`"
        )
    );
}

#[test]
fn describing_a_loop_tells_to_whom_it_sends_and_how_many_messages() {
    let source = "Program tell\nInput cities (public): x, as a list of text\n\nFor each city in {cities}, up to 20 messages:\n  Send {city} to a@x.com\nReturn \"done\"\n";
    assert_eq!(
        described(source).sending,
        [Sending {
            line: 4,
            to: vec!["a@x.com".to_owned()],
            most: 20,
        }]
    );
}

#[test]
fn describing_an_agent_tells_to_whom_it_writes_and_how_many_times() {
    let mut models = described(HERALD).models;
    assert_eq!(
        models.remove(0).agent,
        Some(Agent {
            resources: vec![
                Resource {
                    place: "mail".to_owned(),
                    modes: vec!["observe".to_owned()],
                    destinations: Vec::new(),
                },
                Resource {
                    place: "mail".to_owned(),
                    modes: vec!["send".to_owned()],
                    destinations: vec!["team@example.com".to_owned()],
                },
            ],
            actions: Some(20),
            minutes: None,
            messages: Some(2),
            sends_to: vec!["team@example.com".to_owned()],
        })
    );
}
