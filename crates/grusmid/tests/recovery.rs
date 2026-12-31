mod support;

use std::time::Duration;

use grusmi_abi::control::{Access, Call, Client, JobRow, JobStatus, PsResult};
use grusmi_abi::{Input, JobId, LogLine, NodeManifest, Output, to_jsonl};
use grusmi_core::KERNEL_SEMANTICS;
use grusmi_runtime::{SecretStore, UserFile};
use grusmid::{ApiError, Arguments, Connect, Handle, Launch, Started, start};
use serde_json::json;
use support::{
    assert_replays, calls, crash, files_root, finished, options, run_task, scripted, wal,
    with_files,
};
use tempfile::TempDir;

async fn wait_for(handle: &Handle, state: &str) -> JobRow {
    for _ in 0..500 {
        let rows: Vec<JobRow> =
            serde_json::from_value::<PsResult>(handle.call(Call::Ps).await.unwrap())
                .unwrap()
                .jobs;
        if let Some(row) = rows.into_iter().find(|row| row.state == state) {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no job reached `{state}`");
}

fn exit() -> support::Reply {
    calls(1, vec![("sys_exit", json!({ "result": "done" }))])
}

#[tokio::test]
async fn a_turn_in_flight_is_asked_again_exactly_once() {
    let state = TempDir::new().unwrap();
    let (cores, before) = scripted(vec![("Slow", Vec::new())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run_task(&daemon.handle, "slow", "fs.write", "Slow model").await;
    wait_for(&daemon.handle, "calling").await;
    crash(daemon).await;
    let write = calls(
        0,
        vec![(
            "fs.write",
            json!({ "path": "notes.txt", "content": "fixed\n" }),
        )],
    );
    let (cores, after) = scripted(vec![("Slow", vec![write, exit()])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
    assert_eq!((before.calls(), after.calls()), (1, 2));
    assert_replays(&state);
}

#[tokio::test]
async fn a_turn_whose_core_is_down_at_restart_is_not_asked_again() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Slow", Vec::new())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run_task(&daemon.handle, "slow", "fs.write", "Slow model").await;
    wait_for(&daemon.handle, "calling").await;
    crash(daemon).await;
    let (cores, after) = scripted(vec![("Slow", vec![exit()])]);
    after.go_down();
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(after.calls(), 0);
    crash(daemon).await;
}

#[tokio::test]
async fn a_large_log_is_archived_when_the_daemon_starts_without_live_jobs() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Quick", vec![exit()])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run_task(&daemon.handle, "quick", "", "Quick fix").await;
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
    crash(daemon).await;
    let mut small = with_files(&state, "");
    small.rotate_at = 1_024;
    let (cores, _) = scripted(Vec::new());
    let daemon = start(small, cores).await.unwrap();
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("1024 bytes")),
        "{:?}",
        daemon.warnings
    );
    assert_eq!(wal(&state).len(), 1);
    let archived = std::fs::read_dir(state.path())
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("wal-"))
        .count();
    assert_eq!(archived, 1);
    let rows: PsResult =
        serde_json::from_value(daemon.handle.call(Call::Ps).await.unwrap()).unwrap();
    assert!(rows.jobs.is_empty(), "{:?}", rows.jobs);
    let next = run_task(&daemon.handle, "quick", "", "Quick again").await;
    assert_eq!(next, JobId(2));
}

#[tokio::test]
async fn live_jobs_of_a_log_that_no_longer_replays_show_as_lost() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Slow", Vec::new())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run_task(&daemon.handle, "slow", "fs.write", "Slow model").await;
    wait_for(&daemon.handle, "calling").await;
    crash(daemon).await;
    let mut lines = wal(&state);
    let Some(LogLine::Header { workload, .. }) = lines.first_mut() else {
        panic!("no header");
    };
    *workload = workload.replace(
        &format!("semantics = {KERNEL_SEMANTICS}\n"),
        "semantics = 99\n",
    );
    std::fs::write(state.path().join("wal.jsonl"), to_jsonl(&lines)).unwrap();
    let (cores, after) = scripted(Vec::new());
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("1 jobs are lost")),
        "{:?}",
        daemon.warnings
    );
    let row = wait_for(&daemon.handle, "lost").await;
    assert_eq!((row.job, row.title.as_str()), (JobId(1), "slow"));
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Lost);
    let failure = summary.failure.unwrap();
    assert!(failure.contains("kernel semantics 99"), "{failure}");
    assert_eq!(after.calls(), 0);
    let next = run_task(&daemon.handle, "slow", "fs.write", "Slow again").await;
    assert_eq!(next, JobId(2));
}

async fn until_a_call_is_recorded(daemon: &Started, state: &TempDir) {
    support::wait_until(&daemon.handle, |_| {
        wal(state).iter().any(|line| {
            matches!(
                line,
                LogLine::Input {
                    input: Input::ToolCompleted { .. },
                    ..
                }
            )
        })
    })
    .await;
}

#[tokio::test]
async fn a_read_in_flight_runs_again_and_recorded_turns_are_not_asked_again() {
    let state = TempDir::new().unwrap();
    let read = calls(0, vec![("fs.read", json!({ "path": "notes.txt" }))]);
    let (cores, _) = scripted(vec![("Open", vec![read])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    std::fs::write(files_root(&state).join("notes.txt"), "todo").unwrap();
    run_task(&daemon.handle, "reader", "fs.read", "Open the notes").await;
    until_a_call_is_recorded(&daemon, &state).await;
    crash(daemon).await;
    cut_after_tool_run(&state);
    let (cores, after) = scripted(vec![("Open", vec![exit()])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
    assert_eq!(after.calls(), 1);
    let completed = wal(&state)
        .iter()
        .filter(|line| {
            matches!(line, LogLine::Input { input: Input::ToolCompleted { call_id, .. }, .. } if call_id == "call_0_0")
        })
        .count();
    assert_eq!(completed, 1);
    assert_replays(&state);
}

#[tokio::test]
async fn a_pending_question_survives_a_crash() {
    let state = TempDir::new().unwrap();
    let ask = calls(
        0,
        vec![("sys_request_human", json!({ "question": "Which file?" }))],
    );
    let (cores, _) = scripted(vec![("Consult", vec![ask])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run_task(&daemon.handle, "ask", "sys_request_human", "Consult first").await;
    wait_for(&daemon.handle, "waiting").await;
    crash(daemon).await;
    let (cores, after) = scripted(vec![("Consult", vec![exit()])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let row = wait_for(&daemon.handle, "waiting").await;
    assert_eq!(row.question.as_deref(), Some("Which file?"));
    assert_eq!(after.calls(), 0);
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
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
    assert_eq!(after.calls(), 1);
    let next = run_task(&daemon.handle, "ask", "sys_request_human", "Consult again").await;
    assert_eq!(next, JobId(2));
}

#[tokio::test]
async fn live_jobs_keep_the_recorded_cores_after_a_config_change() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Slow", Vec::new())]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    run_task(&daemon.handle, "slow", "", "Slow model").await;
    wait_for(&daemon.handle, "calling").await;
    crash(daemon).await;
    let mut changed = options(state.path());
    changed.file = support::parse_file("[kernel]\nquantum_turns = 3\n");
    let (cores, after) = scripted(vec![("Slow", vec![exit()])]);
    let requested = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requested.clone();
    let connect = Connect(move |nodes: &[NodeManifest], _secrets: &SecretStore| {
        seen.lock()
            .unwrap()
            .extend(nodes.iter().map(|node| node.name.clone()));
        Ok(cores.clone())
    });
    let daemon = start(changed, connect).await.unwrap();
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains("still use")),
        "{:?}",
        daemon.warnings
    );
    assert_eq!(*requested.lock().unwrap(), ["ollama-small"]);
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
    assert_eq!(after.calls(), 1);
}

fn cut_after_tool_run(state: &TempDir) {
    let log = wal(state);
    let last = log
        .iter()
        .position(|line| {
            matches!(
                line,
                LogLine::Output {
                    output: Output::RunTool { .. },
                    ..
                }
            )
        })
        .unwrap();
    std::fs::write(state.path().join("wal.jsonl"), to_jsonl(&log[..=last])).unwrap();
}

#[tokio::test]
async fn a_write_interrupted_by_a_crash_is_repeated_only_with_an_approval() {
    for allow in [true, false] {
        let state = TempDir::new().unwrap();
        let write = calls(
            0,
            vec![(
                "fs.write",
                json!({ "path": "notes.txt", "content": "fixed\n" }),
            )],
        );
        let (cores, _) = scripted(vec![("Write", vec![write])]);
        let daemon = start(with_files(&state, ""), cores).await.unwrap();
        run_task(&daemon.handle, "writer", "fs.write", "Write notes").await;
        until_a_call_is_recorded(&daemon, &state).await;
        crash(daemon).await;
        cut_after_tool_run(&state);
        let despite = json!({ "result": "kept", "despite": ["fs.write notes.txt"] });
        let last = if allow {
            exit()
        } else {
            calls(1, vec![("sys_exit", despite)])
        };
        let (cores, _) = scripted(vec![("Write", vec![last])]);
        let daemon = start(with_files(&state, ""), cores).await.unwrap();
        wait_for(&daemon.handle, "approval").await;
        support::decide(&daemon.handle, JobId(1), !allow).await;
        let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
        assert_eq!(summary.status, JobStatus::Done);
        let log = wal(&state);
        let runs = log
            .iter()
            .filter(|line| {
                matches!(
                    line,
                    LogLine::Output {
                        output: Output::RunTool { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(runs, if allow { 2 } else { 1 });
        let traced = daemon
            .handle
            .call(Call::Trace { job: JobId(1) })
            .await
            .unwrap();
        assert!(traced.to_string().contains("tool_interrupted"), "{traced}");
        assert_replays(&state);
    }
}

#[tokio::test]
async fn a_suspended_job_that_waits_to_repeat_a_write_shows_the_approval() {
    let state = TempDir::new().unwrap();
    let turn = || {
        calls(
            0,
            vec![
                (
                    "fs.write",
                    json!({ "path": "notes.txt", "content": "fixed\n" }),
                ),
                ("sys_request_human", json!({ "question": "Go on?" })),
            ],
        )
    };
    let file = "[kernel]\nsuspend_after = \"200ms\"\n";
    let (cores, _) = scripted(vec![("Write", vec![turn()])]);
    let daemon = start(with_files(&state, file), cores).await.unwrap();
    run_task(
        &daemon.handle,
        "writer",
        "fs.write, sys_request_human",
        "Write notes",
    )
    .await;
    wait_for(&daemon.handle, "waiting").await;
    crash(daemon).await;
    cut_after_tool_run(&state);
    let (cores, _) = scripted(vec![("Write", vec![exit()])]);
    let daemon = start(with_files(&state, file), cores).await.unwrap();
    wait_for(&daemon.handle, "suspended").await;
    daemon
        .handle
        .call(Call::Reply {
            job: JobId(1),
            text: "yes".to_owned(),
            question: None,
            pid: None,
            public: false,
        })
        .await
        .unwrap();
    wait_for(&daemon.handle, "approval").await;
    support::decide(&daemon.handle, JobId(1), false).await;
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_replays(&state);
}

#[tokio::test]
async fn the_blocks_of_a_failed_job_survive_a_restart() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let file = format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path().display().to_string()
    );
    let source = "Program pair\nCan fs.write in out/\n\nIn parallel:\n  Write a, into a\n  Write b\nReturn a\n";
    let failed = |step| support::call(step, "sys_exit", json!({ "outcome": "failed" }));
    let (cores, _) = scripted(vec![
        (
            "Program pair, line 5",
            vec![
                support::call(0, "fs.write", json!({ "path": "a.txt", "content": "x" })),
                failed(1),
            ],
        ),
        ("Program pair, line 6", Vec::new()),
    ]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    support::install_program(&daemon.handle, source).await;
    let operator = Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    };
    let run = Call::RunProgram {
        name: "pair".to_owned(),
        digest: None,
        arguments: Default::default(),
        confidential: Vec::new(),
        request_id: None,
    };
    daemon.handle.registry(operator, run).await.unwrap();
    for _ in 0..500 {
        let over = wal(&state).iter().any(|line| {
            matches!(
                line,
                LogLine::Trace {
                    event: grusmi_abi::TraceEvent::StateChanged {
                        to: grusmi_abi::ProcessState::Done,
                        ..
                    },
                    ..
                }
            )
        });
        if over {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    crash(daemon).await;

    let (cores, _) = scripted(vec![("Program pair, line 6", vec![failed(0)])]);
    let daemon = start(support::with_file(&state, &file), cores)
        .await
        .unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Failed);
    let blocks: Vec<String> = summary
        .blocked
        .iter()
        .map(|blocked| blocked.block.describe())
        .collect();
    assert_eq!(blocks, ["fs.write a.txt (out of scope)"]);
    assert_replays(&state);
}

const HELLO: &str =
    "Program hello\nInput who: a person\n\nGreet {who} warmly, into greeting\nReturn greeting\n";

fn client(uid: u32) -> Client {
    Client {
        uid,
        exe: Some("/usr/bin/caller".to_owned()),
    }
}

async fn allow_hello(handle: &Handle) {
    support::install_program(handle, HELLO).await;
    let Client { uid, exe } = client(1000);
    let allow = Call::Allow {
        program: "hello".to_owned(),
        uid,
        exe,
        access: Access::Launch,
    };
    handle.call(allow).await.unwrap();
}

fn hello() -> Launch {
    Launch {
        program: "hello".to_owned(),
        digest: support::compile(HELLO).unwrap().digest(),
        arguments: Arguments::Text([("who".to_owned(), "Ana".to_owned())].into()),
        request_id: "once".to_owned(),
        public: Vec::new(),
        confidential: Vec::new(),
    }
}

fn break_the_log(state: &TempDir) {
    let mut lines = wal(state);
    let Some(LogLine::Header { workload, .. }) = lines.first_mut() else {
        panic!("no header");
    };
    *workload = workload.replace(
        &format!("semantics = {KERNEL_SEMANTICS}\n"),
        "semantics = 99\n",
    );
    std::fs::write(state.path().join("wal.jsonl"), to_jsonl(&lines)).unwrap();
}

#[tokio::test]
async fn a_lost_job_keeps_its_owner_and_request_id() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("Program hello", Vec::new())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    allow_hello(&daemon.handle).await;
    let job = daemon.handle.launch(client(1000), hello()).await.unwrap();
    wait_for(&daemon.handle, "calling").await;
    crash(daemon).await;
    break_the_log(&state);

    for _ in 0..2 {
        let (cores, after) = scripted(vec![("Program hello", vec![exit()])]);
        let daemon = start(with_files(&state, ""), cores).await.unwrap();
        let handle = &daemon.handle;

        let row = wait_for(handle, "lost").await;
        assert_eq!((row.job, row.title.as_str()), (job, "hello"));
        let summary = finished(handle.wait(client(1000), job).await.unwrap()).await;
        assert_eq!(summary.status, JobStatus::Lost);
        assert!(matches!(
            handle.wait(client(1001), job).await,
            Err(ApiError::NotFound(_))
        ));
        assert_eq!(handle.launch(client(1000), hello()).await.unwrap(), job);
        assert_eq!(after.calls(), 0);
        crash(daemon).await;
    }
}

#[tokio::test]
async fn a_finished_job_survives_a_rotated_log() {
    let state = TempDir::new().unwrap();
    let greeting = support::exit(0, "hi Ana");
    let (cores, _) = scripted(vec![("Program hello", vec![greeting])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    allow_hello(&daemon.handle).await;
    let job = daemon.handle.launch(client(1000), hello()).await.unwrap();
    let before = finished(daemon.handle.wait(client(1000), job).await.unwrap()).await;
    crash(daemon).await;

    let mut small = with_files(&state, "");
    small.rotate_at = 64;
    let (cores, after) = scripted(vec![("Program hello", vec![exit()])]);
    let daemon = start(small, cores).await.unwrap();
    let handle = &daemon.handle;

    assert_eq!(wal(&state).len(), 1);
    let summary = finished(handle.wait(client(1000), job).await.unwrap()).await;
    assert_eq!(summary, before);
    assert_eq!(summary.output.as_deref(), Some("hi Ana"));
    let standing = handle.status(client(1000), job).await.unwrap();
    assert_eq!(
        (standing.status, standing.program.as_str()),
        (Some(JobStatus::Done), "hello")
    );
    let observed = finished(handle.observe(client(1000), job).await.unwrap()).await;
    assert_eq!(observed, before);
    handle.cancel(client(1000), job).await.unwrap();
    assert!(matches!(
        handle.observe(client(1001), job).await,
        Err(ApiError::NotFound(_))
    ));
    assert_eq!(handle.launch(client(1000), hello()).await.unwrap(), job);
    assert_eq!(after.calls(), 0);
    let rows: PsResult = serde_json::from_value(handle.call(Call::Ps).await.unwrap()).unwrap();
    assert!(rows.jobs.is_empty(), "{:?}", rows.jobs);
}

#[tokio::test]
async fn a_finished_job_with_a_cut_summary_is_lost_and_never_runs_again() {
    let state = TempDir::new().unwrap();
    let greeting = support::exit(0, "hi Ana");
    let (cores, _) = scripted(vec![("Program hello", vec![greeting])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    allow_hello(&daemon.handle).await;
    let job = daemon.handle.launch(client(1000), hello()).await.unwrap();
    finished(daemon.handle.wait(client(1000), job).await.unwrap()).await;
    crash(daemon).await;
    std::fs::write(state.path().join("jobs/1/summary.json"), "{\"job\":1,").unwrap();

    let mut small = with_files(&state, "");
    small.rotate_at = 64;
    let (cores, after) = scripted(vec![("Program hello", vec![exit()])]);
    let daemon = start(small, cores).await.unwrap();
    let handle = &daemon.handle;

    assert_eq!(wal(&state).len(), 1);
    let summary = finished(handle.wait(client(1000), job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Lost);
    assert_eq!(handle.launch(client(1000), hello()).await.unwrap(), job);
    assert_eq!(after.calls(), 0);
}

#[tokio::test]
async fn a_cancelled_job_whose_summary_was_not_written_stays_killed() {
    for broken in [false, true] {
        let state = TempDir::new().unwrap();
        let (cores, _) = scripted(vec![("Program hello", Vec::new())]);
        let daemon = start(with_files(&state, ""), cores).await.unwrap();
        allow_hello(&daemon.handle).await;
        let job = daemon.handle.launch(client(1000), hello()).await.unwrap();
        wait_for(&daemon.handle, "calling").await;
        daemon.handle.cancel(client(1000), job).await.unwrap();
        crash(daemon).await;
        std::fs::remove_file(state.path().join("jobs/1/summary.json")).unwrap();
        if broken {
            break_the_log(&state);
        }

        for _ in 0..2 {
            let mut small = with_files(&state, "");
            small.rotate_at = 64;
            let (cores, after) = scripted(vec![("Program hello", vec![exit()])]);
            let daemon = start(small, cores).await.unwrap();
            let handle = &daemon.handle;
            let summary = finished(handle.wait(client(1000), job).await.unwrap()).await;
            assert_eq!(summary.status, JobStatus::Killed, "{summary:?}");
            assert_eq!(handle.launch(client(1000), hello()).await.unwrap(), job);
            assert_eq!(after.calls(), 0);
            crash(daemon).await;
        }
        assert_eq!(wal(&state).len(), 1);
    }
}

#[tokio::test]
async fn a_launch_that_could_not_be_prepared_does_not_take_its_request_id() {
    let state = TempDir::new().unwrap();
    let mut broken = with_files(&state, "");
    let cli = UserFile {
        capabilities: Vec::new(),
        profile: Some("missing".to_owned()),
    };
    broken.file.users.insert("cli".to_owned(), cli);
    let (cores, _) = scripted(Vec::new());
    let daemon = start(broken, cores).await.unwrap();
    allow_hello(&daemon.handle).await;
    let refused = daemon.handle.launch(client(1000), hello()).await;
    assert!(matches!(refused, Err(ApiError::Internal(_))), "{refused:?}");
    crash(daemon).await;

    let greeting = support::exit(0, "hi Ana");
    let (cores, _) = scripted(vec![("Program hello", vec![greeting])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let job = daemon.handle.launch(client(1000), hello()).await.unwrap();
    let summary = finished(daemon.handle.wait(client(1000), job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    crash(daemon).await;

    let mut small = with_files(&state, "");
    small.rotate_at = 64;
    let (cores, _) = scripted(Vec::new());
    let daemon = start(small, cores).await.unwrap();
    assert_eq!(
        daemon.handle.launch(client(1000), hello()).await.unwrap(),
        job
    );
}

#[tokio::test]
async fn a_state_with_old_job_folders_starts() {
    let state = TempDir::new().unwrap();
    let old = state.path().join("jobs/7");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("record.toml"), "repo = \"/r\"\n").unwrap();
    std::fs::create_dir_all(state.path().join("worktrees/7")).unwrap();
    let (cores, _) = scripted(vec![("Quick", vec![exit()])]);
    let daemon = start(options(state.path()), cores).await.unwrap();
    let expected = "1 job folders come from a version that ran jobs in TOML and are ignored";
    assert!(
        daemon.warnings.iter().any(|warning| warning == expected),
        "{:?}",
        daemon.warnings
    );
    assert!(support::ps(&daemon.handle).await.jobs.is_empty());
    let job = run_task(&daemon.handle, "quick", "", "Quick fix").await;
    assert_eq!(job, JobId(8));
    let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
}
