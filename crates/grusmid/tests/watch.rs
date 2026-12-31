mod support;

use std::time::Duration;

use grusmi_abi::control::{Call, JobEvent, WatchEvent};
use grusmi_abi::inbox::{approval_id, question_id};
use grusmi_abi::{JobId, Pid};
use grusmid::{Handle, start};
use serde_json::json;
use support::{
    call, calls, exit, options, run_task, scripted, wait_until, with_file, with_files, write,
};
use tempfile::TempDir;
use tokio::sync::mpsc::Receiver;

async fn until_finished(events: &mut Receiver<WatchEvent>, jobs: usize) -> Vec<WatchEvent> {
    let mut seen = Vec::new();
    while seen
        .iter()
        .filter(|event| matches!(event, WatchEvent::Finished { .. }))
        .count()
        < jobs
    {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv())
            .await
            .expect("no watch event in time")
            .expect("the daemon closed the watch");
        seen.push(event);
    }
    seen
}

fn script() -> Vec<(&'static str, Vec<support::Reply>)> {
    vec![
        (
            "Consult",
            vec![
                calls(
                    0,
                    vec![("sys_request_human", json!({ "question": "Which file?" }))],
                ),
                calls(1, vec![("sys_exit", json!({ "result": "ok" }))]),
            ],
        ),
        (
            "Quiet",
            vec![calls(0, vec![("sys_exit", json!({ "result": "ok" }))])],
        ),
    ]
}

#[tokio::test]
async fn watch_follows_every_job_from_admission_to_its_end() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(script());
    let daemon = start(options(state.path()), cores).await.unwrap();
    let mut events = daemon.handle.watch().await.unwrap();
    run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    run_task(&daemon.handle, "quiet", "", "Quiet job").await;
    let mut seen = Vec::new();
    while !seen
        .iter()
        .any(|event| matches!(event, WatchEvent::Question { .. }))
    {
        seen.push(
            tokio::time::timeout(Duration::from_secs(20), events.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    daemon
        .handle
        .call(Call::Reply {
            job: JobId(1),
            text: "notes.txt".to_owned(),
            question: None,
            pid: None,
            public: false,
        })
        .await
        .unwrap();
    let done = seen
        .iter()
        .filter(|event| matches!(event, WatchEvent::Finished { .. }))
        .count();
    seen.extend(until_finished(&mut events, 2 - done).await);
    for job in [JobId(1), JobId(2)] {
        assert!(
            seen.iter()
                .any(|event| matches!(event, WatchEvent::Admitted { job: admitted, .. } if *admitted == job)),
            "{seen:?}"
        );
        assert!(
            seen.iter().any(|event| matches!(
                event,
                WatchEvent::Finished { job: ended, ok: true, calls, .. } if *ended == job && *calls > 0
            )),
            "{seen:?}"
        );
    }
    assert!(seen.contains(&WatchEvent::Question {
        job: JobId(1),
        pid: grusmi_abi::Pid(0),
        item: None,
        question: "Which file?".to_owned(),
        public_only: false,
    }));
    assert!(seen.contains(&WatchEvent::Admitted {
        job: JobId(2),
        title: "quiet".to_owned(),
    }));
}

#[tokio::test]
async fn a_watcher_that_leaves_does_not_stop_the_others() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(script());
    let daemon = start(options(state.path()), cores).await.unwrap();
    let gone = daemon.handle.watch().await.unwrap();
    let mut events = daemon.handle.watch().await.unwrap();
    drop(gone);
    run_task(&daemon.handle, "quiet", "", "Quiet job").await;
    let seen = until_finished(&mut events, 1).await;
    assert!(matches!(seen[0], WatchEvent::Admitted { .. }), "{seen:?}");
}

const GUARDED: &str = r#"
[profiles.guarded]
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

async fn next_matching(
    events: &mut Receiver<WatchEvent>,
    wanted: impl Fn(&WatchEvent) -> bool,
) -> WatchEvent {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv())
            .await
            .expect("no watch event in time")
            .expect("the daemon closed the watch");
        if wanted(&event) {
            return event;
        }
    }
}

#[tokio::test]
async fn approval_events_carry_their_call() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![(
        "Migrate",
        vec![write(0, "migrations/001.sql", "x"), exit(1, "done")],
    )]);
    let daemon = start(with_files(&state, GUARDED), cores).await.unwrap();
    let mut events = daemon.handle.watch().await.unwrap();
    run_task(&daemon.handle, "migrate", "fs.write", "Migrate").await;
    let event = next_matching(&mut events, |event| {
        matches!(event, WatchEvent::Approval { .. })
    })
    .await;
    assert_eq!(
        event,
        WatchEvent::Approval {
            job: JobId(1),
            pid: Pid(0),
            item: None,
            request: "fs.write migrations/001.sql (rule migrations)".to_owned(),
            call: "call_0_0".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_blocked_leak_reaches_the_operator() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("secret.txt"), "classified").unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n[[nodes]]\nname = \"http\"\ndriver = \"http\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nhosts = \"example.com\"\n\n[users.cli]\ncapabilities = [\"tool:*\"]\n",
        root.path()
    );
    let (cores, _) = scripted(vec![(
        "Leaky",
        vec![
            call(0, "fs.read", json!({ "path": "secret.txt" })),
            call(1, "http.get", json!({ "url": "http://example.com/" })),
            exit(2, "done"),
        ],
    )]);
    let daemon = start(with_file(&state, &file), support::WithHttp(cores))
        .await
        .unwrap();
    let mut events = daemon.handle.watch().await.unwrap();
    support::run(
        &daemon.handle,
        "leaky",
        "Program leaky\nCan fs.read, http.get on example.com\nShare fs with example.com\n\nLeaky, into result\nReturn result\n",
    )
    .await;
    let event = next_matching(&mut events, |event| {
        matches!(event, WatchEvent::Leak { .. })
    })
    .await;
    assert_eq!(
        event,
        WatchEvent::Leak {
            job: JobId(1),
            tool: "http.get".to_owned(),
        }
    );
}

async fn until_pending(handle: &Handle) {
    wait_until(handle, |result| {
        result.jobs.iter().any(|row| row.question.is_some())
    })
    .await;
}

#[tokio::test]
async fn a_question_raised_before_watching_is_replayed() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(script());
    let daemon = start(options(state.path()), cores).await.unwrap();
    run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    until_pending(&daemon.handle).await;

    let mut events = daemon.handle.watch().await.unwrap();

    let first = tokio::time::timeout(Duration::from_secs(20), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        first,
        WatchEvent::Question {
            job: JobId(1),
            pid: grusmi_abi::Pid(0),
            item: None,
            question: "Which file?".to_owned(),
            public_only: false,
        }
    );
}

#[tokio::test]
async fn an_approval_raised_before_watching_is_replayed_with_its_call() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![(
        "Migrate",
        vec![write(0, "migrations/001.sql", "x"), exit(1, "done")],
    )]);
    let daemon = start(with_files(&state, GUARDED), cores).await.unwrap();
    run_task(&daemon.handle, "migrate", "fs.write", "Migrate").await;
    until_pending(&daemon.handle).await;

    let mut events = daemon.handle.watch().await.unwrap();

    let first = tokio::time::timeout(Duration::from_secs(20), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        first,
        WatchEvent::Approval {
            job: JobId(1),
            pid: Pid(0),
            item: None,
            request: "fs.write migrations/001.sql (rule migrations)".to_owned(),
            call: "call_0_0".to_owned(),
        }
    );
}

#[tokio::test]
async fn an_answered_question_is_not_replayed() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(script());
    let daemon = start(options(state.path()), cores).await.unwrap();
    run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    until_pending(&daemon.handle).await;
    daemon
        .handle
        .call(Call::Reply {
            job: JobId(1),
            text: "notes.txt".to_owned(),
            question: None,
            pid: None,
            public: false,
        })
        .await
        .unwrap();

    let attached = daemon.handle.attach(JobId(1)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), attached.done)
        .await
        .unwrap()
        .unwrap();

    let mut events = daemon.handle.watch().await.unwrap();
    run_task(&daemon.handle, "quiet", "", "Quiet job").await;

    let seen = until_finished(&mut events, 1).await;
    assert!(
        seen.iter()
            .all(|event| !matches!(event, WatchEvent::Question { .. })),
        "{seen:?}"
    );
}

async fn pending_on_attach(handle: &Handle) -> Vec<JobEvent> {
    let mut attached = handle.attach(JobId(1)).await.unwrap();
    let mut seen = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(300), attached.events.recv()).await
    {
        if matches!(event, JobEvent::Question { .. } | JobEvent::Approval { .. }) {
            seen.push(event);
        }
    }
    seen
}

#[tokio::test]
async fn attaching_shows_the_question_already_pending() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(script());
    let daemon = start(options(state.path()), cores).await.unwrap();
    run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    until_pending(&daemon.handle).await;

    assert_eq!(
        pending_on_attach(&daemon.handle).await,
        [JobEvent::Question {
            job: JobId(1),
            pid: grusmi_abi::Pid(0),
            item: None,
            question: "Which file?".to_owned(),
            public_only: false,
        }]
    );
}

#[tokio::test]
async fn attaching_shows_the_approval_already_pending() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![(
        "Migrate",
        vec![write(0, "migrations/001.sql", "x"), exit(1, "done")],
    )]);
    let daemon = start(with_files(&state, GUARDED), cores).await.unwrap();
    run_task(&daemon.handle, "migrate", "fs.write", "Migrate").await;
    until_pending(&daemon.handle).await;

    assert_eq!(
        pending_on_attach(&daemon.handle).await,
        [JobEvent::Approval {
            job: JobId(1),
            pid: Pid(0),
            item: None,
            request: "fs.write migrations/001.sql (rule migrations)".to_owned(),
            call: "call_0_0".to_owned(),
            operation: "fs.write".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        }]
    );
}

async fn resolved_after(attached: &mut grusmid::Attached) -> String {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), attached.events.recv())
            .await
            .expect("nothing said that the item was resolved")
            .expect("the daemon closed the observer");
        if let JobEvent::Resolved { job, id } = event {
            assert_eq!(job, JobId(1));
            return id;
        }
    }
}

#[tokio::test]
async fn an_observer_learns_that_a_question_was_answered() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(script());
    let daemon = start(options(state.path()), cores).await.unwrap();
    run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    until_pending(&daemon.handle).await;
    let mut attached = daemon.handle.attach(JobId(1)).await.unwrap();
    daemon
        .handle
        .call(Call::Reply {
            job: JobId(1),
            text: "notes.txt".to_owned(),
            question: None,
            pid: None,
            public: false,
        })
        .await
        .unwrap();
    assert_eq!(
        resolved_after(&mut attached).await,
        question_id(JobId(1), grusmi_abi::Pid(0), "Which file?")
    );
}

#[tokio::test]
async fn an_observer_learns_that_an_approval_was_decided_or_expired() {
    let expiring = GUARDED.replace("10m", "1s");
    for (rules, decided) in [(GUARDED, true), (expiring.as_str(), false)] {
        let state = TempDir::new().unwrap();
        let (cores, _) = scripted(vec![(
            "Migrate",
            vec![write(0, "migrations/001.sql", "x"), exit(1, "done")],
        )]);
        let daemon = start(with_files(&state, rules), cores).await.unwrap();
        run_task(&daemon.handle, "migrate", "fs.write", "Migrate").await;
        let mut attached = daemon.handle.attach(JobId(1)).await.unwrap();
        if decided {
            until_pending(&daemon.handle).await;
            support::decide(&daemon.handle, JobId(1), false).await;
        }
        assert_eq!(
            resolved_after(&mut attached).await,
            approval_id(
                JobId(1),
                Pid(0),
                "fs.write migrations/001.sql (rule migrations)",
                "call_0_0"
            )
        );
    }
}
