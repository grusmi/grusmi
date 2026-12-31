mod support;

use std::fs;
use std::path::Path;
use std::time::Duration;

use grusmi_abi::control::{Call, JobRow, JobStatus, NO_SUCH_JOB, NOT_WAITING, PsResult};
use grusmi_abi::{Budget, Input, JobId, LogLine};
use grusmid::{Handle, start};
use serde_json::{Value, json};
use support::{
    calls, configured, exit, files_root, finished, options, run_task, scripted, with_files,
};
use tempfile::TempDir;

async fn rows(handle: &Handle) -> Vec<JobRow> {
    serde_json::from_value::<PsResult>(handle.call(Call::Ps).await.unwrap())
        .unwrap()
        .jobs
}

async fn wait_for(handle: &Handle, state: &str) -> JobRow {
    for _ in 0..500 {
        if let Some(row) = rows(handle)
            .await
            .into_iter()
            .find(|row| row.state == state)
        {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no job reached `{state}`: {:?}", rows(handle).await);
}

fn fix() -> Vec<support::Reply> {
    vec![
        calls(
            0,
            vec![(
                "fs.write",
                json!({ "path": "notes.txt", "content": "fixed\n" }),
            )],
        ),
        calls(1, vec![("sys_exit", json!({ "result": "fixed" }))]),
    ]
}

#[tokio::test]
async fn a_launched_job_leaves_its_files() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Fix", fix())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let job = run_task(&daemon.handle, "fix", "fs.write", "Fix notes").await;
    assert_eq!(job, JobId(1));
    let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
    let dir = state.path().join("jobs").join("1");
    for file in ["owner.json", "summary.json"] {
        assert!(dir.join(file).exists(), "missing {file}");
    }
    assert_eq!(
        fs::read_to_string(files_root(&state).join("notes.txt")).unwrap(),
        "fixed\n"
    );
    assert_eq!(rows(&daemon.handle).await[0].state, "done");
}

#[tokio::test]
async fn questions_show_in_ps_until_they_are_answered() {
    let state = TempDir::new().unwrap();
    let ask = calls(
        0,
        vec![("sys_request_human", json!({ "question": "Which file?" }))],
    );
    let exit = calls(1, vec![("sys_exit", json!({ "result": "ok" }))]);
    let (cores, _) = scripted(vec![("Consult", vec![ask, exit])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    let attached = daemon.handle.attach(JobId(1)).await.unwrap();
    let row = wait_for(&daemon.handle, "waiting").await;
    assert_eq!(row.question.as_deref(), Some("Which file?"));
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
    assert_eq!(finished(attached).await.status, JobStatus::Done);
}

#[tokio::test]
async fn a_job_that_repeats_itself_shows_stalled_with_its_calls() {
    let state = TempDir::new().unwrap();
    let mut replies: Vec<support::Reply> = (0..4)
        .map(|step| calls(step, vec![("fs.read", json!({ "path": "notes.txt" }))]))
        .collect();
    replies.push(calls(
        4,
        vec![("sys_request_human", json!({ "question": "Stuck?" }))],
    ));
    replies.push(calls(5, vec![("sys_exit", json!({ "result": "ok" }))]));
    let (cores, _) = scripted(vec![("Loop", replies)]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run_task(
        &daemon.handle,
        "looping",
        "fs.read, sys_request_human",
        "Loop on notes",
    )
    .await;
    let attached = daemon.handle.attach(JobId(1)).await.unwrap();
    let row = wait_for(&daemon.handle, "stalled").await;
    assert!(row.stalled);
    assert_eq!(row.calls, 5);
    daemon
        .handle
        .call(Call::Reply {
            job: JobId(1),
            text: "try another file".to_owned(),
            question: None,
            pid: None,
            public: false,
        })
        .await
        .unwrap();
    assert_eq!(finished(attached).await.status, JobStatus::Done);
}

#[tokio::test]
async fn killing_a_running_job_ends_it_at_once() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Slow", Vec::new())]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    run_task(&daemon.handle, "slow", "", "Slow work").await;
    let attached = daemon.handle.attach(JobId(1)).await.unwrap();
    wait_for(&daemon.handle, "calling").await;
    daemon
        .handle
        .call(Call::Kill { job: JobId(1) })
        .await
        .unwrap();
    let summary = tokio::time::timeout(Duration::from_secs(2), attached.done)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.status, JobStatus::Killed);
    assert_eq!(rows(&daemon.handle).await[0].state, "killed");
}

#[tokio::test]
async fn trace_returns_only_the_lines_of_its_job() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Fix", fix()), ("Other", fix())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run_task(&daemon.handle, "fix", "fs.write", "Fix notes").await;
    run_task(&daemon.handle, "other", "fs.write", "Other notes").await;
    for job in [1, 2] {
        finished(daemon.handle.attach(JobId(job)).await.unwrap()).await;
    }
    let value = daemon
        .handle
        .call(Call::Trace { job: JobId(2) })
        .await
        .unwrap();
    let lines: Vec<LogLine> = serde_json::from_value(value).unwrap();
    assert!(matches!(lines[0], LogLine::Header { .. }));
    let arrivals: Vec<JobId> = lines
        .iter()
        .filter_map(|line| match line {
            LogLine::Input {
                input: Input::JobSubmitted { job, .. },
                ..
            } => Some(*job),
            _ => None,
        })
        .collect();
    assert_eq!(arrivals, [JobId(2)]);
    assert!(lines.len() > 5, "{lines:?}");
}

#[tokio::test]
async fn bad_requests_are_rejected_with_their_codes() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Fix", fix())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let handle = &daemon.handle;
    let code = |result: Result<Value, grusmi_abi::control::RpcError>| result.unwrap_err().code;
    let missing = JobId(10);
    assert_eq!(
        code(handle.call(Call::Kill { job: missing }).await),
        NO_SUCH_JOB
    );
    assert_eq!(
        code(handle.call(Call::Trace { job: missing }).await),
        NO_SUCH_JOB
    );
    assert_eq!(
        handle.attach(missing).await.err().unwrap().code,
        NO_SUCH_JOB
    );
    assert!(!state.path().join("jobs").exists());
    let job = run_task(handle, "slow", "", "Slow work").await;
    let reply = Call::Reply {
        job,
        text: "hi".to_owned(),
        question: None,
        pid: None,
        public: false,
    };
    assert_eq!(code(handle.call(reply).await), NOT_WAITING);
}

#[tokio::test]
async fn job_ids_continue_after_existing_job_directories() {
    let state = TempDir::new().unwrap();
    fs::create_dir_all(state.path().join("jobs").join("7")).unwrap();
    let (cores, _) = scripted(vec![("Fix", fix())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let job = run_task(&daemon.handle, "fix", "fs.write", "Fix notes").await;
    assert_eq!(job, JobId(8));
}

#[tokio::test]
async fn ps_reports_the_job_budget_and_the_warning() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Fix", fix())]);
    let daemon = start(
        with_files(
            &state,
            "[kernel.budget]\nsoft_tokens = 100\nhard_tokens = 5000\n",
        ),
        cores,
    )
    .await
    .unwrap();
    run_task(&daemon.handle, "fix", "fs.write", "Fix notes").await;
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    let row = rows(&daemon.handle).await.remove(0);
    assert_eq!(
        (row.tokens, row.budget, row.warned),
        (
            240,
            Some(Budget {
                soft_tokens: 100,
                hard_tokens: 5_000,
            }),
            true
        )
    );
}

#[tokio::test]
async fn a_missing_credential_is_named_at_the_start() {
    let state = TempDir::new().unwrap();
    let file = "[secrets.openai]\nfrom_credential = \"openai\"\n";
    let daemon = start(configured(&state, file), scripted(Vec::new()).0)
        .await
        .unwrap();
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("`openai`") && warning.contains("systemd credential")),
        "{:?}",
        daemon.warnings
    );
}

#[tokio::test]
async fn a_relative_state_dir_gives_absolute_job_folders() {
    let state = TempDir::new_in(".").unwrap();
    let relative = Path::new(state.path().file_name().unwrap());
    let (cores, _) = scripted(vec![("Rest", vec![exit(0, "done")])]);
    let daemon = start(options(relative), cores).await.unwrap();
    let job = run_task(&daemon.handle, "rest", "", "Rest").await;
    let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
    assert!(Path::new(&summary.dir).is_absolute(), "{summary:?}");
    assert!(Path::new(&summary.dir).join("summary.json").exists());
}
