mod support;

use grusmi_abi::control::{Call, Client, JobStatus, NOT_WAITING, WatchEvent};
use grusmi_abi::registry::{Channel, Origin};
use grusmi_abi::{JobId, LogLine, Pid, TraceEvent};
use grusmi_runtime::DaemonFile;
use grusmid::registry::Registry;
use grusmid::{Handle, start};
use serde_json::json;
use support::{
    call, exit, files_root, finished, run_task, scripted, wait_until, with_file, with_files, write,
};
use tempfile::TempDir;

const GUARDED: &str = r#"
[profiles.guarded]
[[profiles.guarded.rules]]
name = "ci-config"
op = "fs.write"
path = ".github/**"
action = "deny"

[[profiles.guarded.rules]]
name = "migrations"
op = "fs.write"
path = "migrations/**"
action = "ask"
timeout = "10m"

[users.cli]
capabilities = ["tool:*", "resource:*"]
profile = "guarded"
"#;

const WATCHED: &str = r#"
[profiles.watched]
mode = "complain"
[[profiles.watched.rules]]
name = "ci-config"
op = "fs.write"
path = ".github/**"
action = "deny"

[users.cli]
capabilities = ["tool:*", "resource:*"]
profile = "watched"
"#;

const WORKFLOW: &str = ".github/scripts/ci.yml";
const MIGRATION: &str = "migrations/001.sql";

fn writes(path: &str) -> Vec<support::Reply> {
    vec![write(0, path, "x"), exit(1, "done")]
}

fn blocked_writes(path: &str) -> Vec<support::Reply> {
    let despite = json!({ "result": "done", "despite": [format!("fs.write {path}")] });
    vec![write(0, path, "x"), call(1, "sys_exit", despite)]
}

fn holds(state: &TempDir, path: &str) -> bool {
    files_root(state).join(path).exists()
}

async fn trace(handle: &Handle) -> Vec<LogLine> {
    serde_json::from_value(handle.call(Call::Trace { job: JobId(1) }).await.unwrap()).unwrap()
}

#[tokio::test]
async fn a_denied_write_never_reaches_the_folder() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("CI", blocked_writes(WORKFLOW))]);
    let daemon = start(with_files(&state, GUARDED), cores).await.unwrap();
    run_task(&daemon.handle, "ci", "fs.write", "CI change").await;
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(!holds(&state, WORKFLOW));
    assert!(trace(&daemon.handle).await.iter().any(|line| matches!(
        line,
        LogLine::Trace {
            event: TraceEvent::PolicyDecided { rule: Some(rule), .. },
            ..
        } if rule == "ci-config"
    )));
}

#[tokio::test]
async fn an_approved_write_waits_for_the_person_and_then_runs() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Migrate", writes(MIGRATION))]);
    let daemon = start(with_files(&state, GUARDED), cores).await.unwrap();
    let mut events = daemon.handle.watch().await.unwrap();
    run_task(&daemon.handle, "migrate", "fs.write", "Migrate").await;
    let attached = daemon.handle.attach(JobId(1)).await.unwrap();
    let result = wait_until(&daemon.handle, |result| {
        result
            .jobs
            .first()
            .is_some_and(|row| row.state == "approval")
    })
    .await;
    let request = "fs.write migrations/001.sql (rule migrations)";
    assert_eq!(
        result.jobs[0].question,
        Some(format!(
            "approve {request}? (grusmi inbox answer {} --approve)",
            grusmi_abi::inbox::approval_id(JobId(1), Pid(0), request, "call_0_0")
        ))
    );
    let approve = |pid: u64, request: &str, call: &str| Call::Approve {
        job: JobId(1),
        pid: Pid(pid),
        request: request.to_owned(),
        call: call.to_owned(),
        deny: false,
    };
    for other in [
        approve(0, request, "nope"),
        approve(0, "fs.write migrations/002.sql", "call_0_0"),
        approve(7, request, "call_0_0"),
    ] {
        let refused = daemon.handle.call(other.clone()).await.unwrap_err();
        assert_eq!(refused.code, NOT_WAITING, "{other:?}");
    }
    let asked = approve(0, request, "call_0_0");
    daemon.handle.call(asked).await.unwrap();
    let summary = finished(attached).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(holds(&state, MIGRATION));
    let mut approvals = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(event, WatchEvent::Approval { .. }) {
            approvals += 1;
        }
    }
    assert_eq!(approvals, 1);
}

#[tokio::test]
async fn a_denied_approval_answers_eacces_and_writes_nothing() {
    let state = TempDir::new().unwrap();
    let (cores, script) = scripted(vec![("Migrate", blocked_writes(MIGRATION))]);
    let daemon = start(with_files(&state, GUARDED), cores).await.unwrap();
    run_task(&daemon.handle, "migrate", "fs.write", "Migrate").await;
    let attached = daemon.handle.attach(JobId(1)).await.unwrap();
    wait_until(&daemon.handle, |result| {
        result
            .jobs
            .first()
            .is_some_and(|row| row.state == "approval")
    })
    .await;
    support::decide(&daemon.handle, JobId(1), true).await;
    let summary = finished(attached).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(!holds(&state, MIGRATION));
    assert!(
        script
            .answers("Migrate")
            .iter()
            .any(|answer| answer.contains("EACCES: policy rule `migrations` was not approved")),
        "{:?}",
        script.answers("Migrate")
    );
}

#[tokio::test]
async fn complain_mode_writes_and_records_what_it_would_block() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("CI", writes(WORKFLOW))]);
    let daemon = start(with_files(&state, WATCHED), cores).await.unwrap();
    run_task(&daemon.handle, "ci", "fs.write", "CI change").await;
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(holds(&state, WORKFLOW));
    let complaints: Vec<Option<String>> = trace(&daemon.handle)
        .await
        .into_iter()
        .filter_map(|line| match line {
            LogLine::Trace {
                event: TraceEvent::PolicyWouldBlock { operation, .. },
                ..
            } => Some(operation.path),
            _ => None,
        })
        .collect();
    assert!(
        complaints.contains(&Some(WORKFLOW.to_owned())),
        "{complaints:?}"
    );
}

const DOCS_RULE: &str = "[profiles.p]\n[[profiles.p.rules]]\nname = \"no-writes\"\nop = \"docs.write\"\naction = \"deny\"\n\n[users.cli]\ncapabilities = [\"tool:*\", \"resource:*\"]\nprofile = \"p\"\n\n";

fn grusmi() -> Client {
    Client {
        uid: 1_000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    }
}

fn docs_node(root: &TempDir) -> String {
    format!(
        "[[nodes]]\nname = \"docs\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path().display().to_string()
    )
}

const DOCS_GAP: &str = "profile `p`: rule `no-writes` names `docs.write`, which no node offers";

#[tokio::test]
async fn a_daemon_warns_when_its_profile_names_an_operation_of_no_node() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(Vec::new());
    let daemon = start(with_file(&state, DOCS_RULE), cores).await.unwrap();
    assert!(
        daemon.warnings.iter().any(|warning| warning == DOCS_GAP),
        "{:?}",
        daemon.warnings
    );
}

#[tokio::test]
async fn a_profile_can_name_the_operations_of_a_node_added_with_grusmi() {
    let state = TempDir::new().unwrap();
    let docs = TempDir::new().unwrap();
    let node = DaemonFile::parse(&docs_node(&docs))
        .unwrap()
        .nodes
        .remove(0);
    let origin = Origin {
        channel: Channel::Grusmi,
        client: grusmi(),
    };
    let mut registry = Registry::open(&state.path().join("drivers")).unwrap();
    registry.add_node(node, origin).unwrap();
    drop(registry);
    let (cores, _) = scripted(Vec::new());
    let daemon = start(with_file(&state, DOCS_RULE), cores).await.unwrap();
    assert!(
        !daemon.warnings.iter().any(|warning| warning == DOCS_GAP),
        "{:?}",
        daemon.warnings
    );
    let removed = daemon
        .handle
        .registry(
            grusmi(),
            Call::NodeRemove {
                name: "docs".to_owned(),
            },
        )
        .await
        .unwrap();
    assert_eq!(removed["warnings"], serde_json::json!([DOCS_GAP]));
    daemon.handle.stop();
    let _ = daemon.task.await;
    let (cores, _) = scripted(Vec::new());
    let restarted = start(with_file(&state, DOCS_RULE), cores).await.unwrap();
    assert!(
        restarted.warnings.iter().any(|warning| warning == DOCS_GAP),
        "{:?}",
        restarted.warnings
    );
}

#[tokio::test]
async fn removing_a_node_warns_only_about_the_rules_that_lose_it() {
    let state = TempDir::new().unwrap();
    let docs = TempDir::new().unwrap();
    let rule = DOCS_RULE.replace("docs.write", "other.write");
    let mut registry = Registry::open(&state.path().join("drivers")).unwrap();
    let node = DaemonFile::parse(&docs_node(&docs))
        .unwrap()
        .nodes
        .remove(0);
    registry
        .add_node(
            node,
            Origin {
                channel: Channel::Grusmi,
                client: grusmi(),
            },
        )
        .unwrap();
    drop(registry);
    let (cores, _) = scripted(Vec::new());
    let daemon = start(with_file(&state, &rule), cores).await.unwrap();
    let removed = daemon
        .handle
        .registry(
            grusmi(),
            Call::NodeRemove {
                name: "docs".to_owned(),
            },
        )
        .await
        .unwrap();
    assert_eq!(removed["warnings"], serde_json::json!([]));
}
