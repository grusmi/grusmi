use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use clap::Parser;
use grusmi_abi::control::{
    Call, CoreRow, JobEvent, JobRow, JobStatus, JobSummary, NO_SUCH_JOB, ProcessRow, PsResult,
    Request, ResourceRow, Response, RpcError, WatchEvent,
};
use grusmi_abi::inbox::{approval_id, question_id};
use grusmi_abi::{
    Block, BlockCause, Budget, CoreId, CoreSize, JobBlock, JobId, LOG_VERSION, LogKind, LogLine,
    Pid, from_jsonl,
};
use grusmi_cli::{Cli, Command, Context, ErrorCode, Failure, execute};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

fn fake(
    socket: &Path,
    answer: impl Fn(&Request) -> Vec<String> + Send + 'static,
) -> JoinHandle<Vec<Request>> {
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let request = Request::parse(&line).unwrap();
            for reply in answer(&request) {
                writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
            seen.push(request);
        }
        seen
    })
}

fn parse(args: &[&str]) -> Command {
    Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied()))
        .unwrap()
        .command
}

async fn run_with(
    args: &[&str],
    socket: &Path,
    json: bool,
) -> (Result<u8, Failure>, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut input = io::empty();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.to_path_buf(),
        json,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut input,
    };
    let result = execute(parse(args), context, &mut out, &mut err).await;
    (
        result,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

async fn run(args: &[&str], socket: &Path) -> (Result<u8, Failure>, String) {
    let (result, out, _) = run_with(args, socket, false).await;
    (result, out)
}

fn summary() -> JobSummary {
    JobSummary {
        job: JobId(2),
        status: JobStatus::Done,
        failure: None,
        dir: "/state/jobs/2".to_owned(),
        value: None,
        output: None,
        denied: Vec::new(),
        blocked: Vec::new(),
        confidential_failure: false,
    }
}

#[tokio::test]
async fn job_list_prints_one_row_per_job_and_their_questions() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let rows = vec![JobRow {
        job: JobId(3),
        title: "Fix the calculator".to_owned(),
        state: "waiting".to_owned(),
        core: Some(CoreId::new("ollama-small")),
        tokens: 1_200,
        age_ms: 125_000,
        question: Some("Which file?".to_owned()),
        budget: None,
        warned: false,
        calls: 0,
        cost_micros: 0,
        stalled: false,
        faults: 0,
        turns: 0,
    }];
    let result = PsResult {
        processes: Vec::new(),
        jobs: rows,
        resources: vec![
            ResourceRow {
                class: "seats".to_owned(),
                holders: vec![JobId(3), JobId(5)],
                waiters: Vec::new(),
            },
            ResourceRow {
                class: "migrations".to_owned(),
                holders: vec![JobId(3)],
                waiters: vec![JobId(5)],
            },
        ],
        cores: Vec::new(),
        taint: Vec::new(),
        ..PsResult::default()
    };
    let server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(result)).to_line()]
    });
    let (result, out) = run(&["ps"], &socket).await;
    assert_eq!(result, Ok(0));
    assert!(out.contains("waiting"), "{out}");
    assert!(
        out.contains("2m") && out.contains("1200") && out.contains("ollama-small"),
        "{out}"
    );
    assert!(out.contains("asks: Which file?"), "{out}");
    let line = |prefix: &str| {
        out.lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("no `{prefix}` line in {out}"))
            .split_whitespace()
            .collect::<Vec<_>>()
    };
    assert_eq!(line("LOCK"), ["LOCK", "HOLDERS", "WAITERS"]);
    assert_eq!(line("seats"), ["seats", "3,5", "-"]);
    assert_eq!(line("migrations"), ["migrations", "3", "5"]);
    assert_eq!(server.await.unwrap()[0].call, Call::Ps);
}

#[tokio::test]
async fn daemon_errors_become_readable_failures() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(&socket, |request| {
        let error = RpcError::new(NO_SUCH_JOB, "no job 9");
        vec![Response::error(json!(request.id), error).to_line()]
    });
    let (result, _) = run(&["job", "kill", "9"], &socket).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::NotFound);
    assert_eq!(failure.code.exit(), 1);
    assert_eq!(failure.message, "no job 9");
}

#[tokio::test]
async fn an_unreachable_daemon_is_reported() {
    let dir = TempDir::new().unwrap();
    let (result, _) = run(&["ps"], &dir.path().join("missing.sock")).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::NoDaemon);
    assert!(failure.message.contains("cannot reach grusmid"));
}

#[tokio::test]
async fn a_socket_the_user_cannot_reach_is_not_a_missing_daemon() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o000)).unwrap();

    let (result, _) = run(&["ps"], &socket).await;

    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::SocketDenied);
    assert_eq!(failure.code.exit(), 3);
    assert!(
        failure
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("ask an operator")),
        "{failure:?}"
    );
}

#[tokio::test]
async fn job_watch_prints_events_and_exits_with_the_summary_code() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let failed = JobSummary {
        status: JobStatus::Failed,
        failure: Some("line 4: it broke".to_owned()),
        ..summary()
    };
    let _server = fake(&socket, move |request| {
        let job = JobId(2);
        vec![
            JobEvent::ToolStarted {
                job,
                tool: "fs.read".to_owned(),
            }
            .to_line(),
            JobEvent::Question {
                job,
                pid: Pid(2),
                item: None,
                question: "Why?".to_owned(),
                public_only: false,
            }
            .to_line(),
            Response::result(request.id, json!(failed)).to_line(),
        ]
    });
    let (result, out) = run(&["job", "watch", "2"], &socket).await;
    assert_eq!(result, Ok(1));
    assert!(out.contains("tool fs.read started"), "{out}");
    assert!(out.contains("grusmi inbox answer question-2-"), "{out}");
    assert!(out.contains("reason: line 4: it broke"), "{out}");
}

#[tokio::test]
async fn job_trace_raw_prints_the_wal_lines() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let log = vec![LogLine::Header {
        version: LOG_VERSION,
        run: String::new(),
        kind: LogKind::Daemon,
        seed: 0,
        workload: String::new(),
    }];
    let expected = log.clone();
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(log)).to_line()]
    });
    let (result, out) = run(&["job", "trace", "1", "--raw"], &socket).await;
    assert_eq!(result, Ok(0));
    assert_eq!(from_jsonl(&out).unwrap(), expected);
}

#[test]
fn only_a_done_job_exits_with_zero() {
    for (status, code) in [
        (JobStatus::Done, 0),
        (JobStatus::Failed, 1),
        (JobStatus::Killed, 1),
        (JobStatus::Lost, 1),
    ] {
        let ended = JobSummary {
            status,
            ..summary()
        };
        assert_eq!(grusmi_cli::exit_code(&ended), code, "{status:?}");
    }
}

fn blocked(cause: BlockCause) -> Vec<JobBlock> {
    vec![JobBlock {
        block: Block {
            op: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            cause,
        },
        confidentiality: grusmi_abi::Confidentiality::Confidential,
    }]
}

#[test]
fn a_failed_job_exits_with_three_only_when_a_block_made_it_fail() {
    let stopped = JobSummary {
        status: JobStatus::Failed,
        failure: Some("line 4: blocked".to_owned()),
        blocked: blocked(BlockCause::Policy),
        ..summary()
    };
    assert_eq!(grusmi_cli::exit_code(&stopped), 3);
    let recovered = JobSummary {
        denied: vec!["fs.write note.txt".to_owned()],
        blocked: Vec::new(),
        ..stopped
    };
    assert_eq!(grusmi_cli::exit_code(&recovered), 1);
    let killed = JobSummary {
        status: JobStatus::Killed,
        ..summary()
    };
    assert_eq!(grusmi_cli::exit_code(&killed), 1);
}

struct ClosedPipe;

impl Write for ClosedPipe {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_closed_output_pipe_ends_quietly() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let log = vec![
        LogLine::Header {
            version: LOG_VERSION,
            run: String::new(),
            kind: LogKind::Daemon,
            seed: 0,
            workload: String::new(),
        };
        3
    ];
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(log)).to_line()]
    });
    let mut input = io::empty();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.clone(),
        json: false,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut input,
    };
    let result = execute(
        parse(&["job", "trace", "1"]),
        context,
        &mut ClosedPipe,
        &mut io::sink(),
    )
    .await;
    assert_eq!(result, Ok(0));
}

#[test]
fn a_local_usage_error_exits_with_two_even_without_a_daemon() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing");
    let missing = missing.to_str().unwrap();
    let cases: [&[&str]; 6] = [
        &["program", "install", missing],
        &["program", "allow", "notes", "--exe", missing],
        &["driver", "install", missing],
        &["node", "add", missing],
        &["node", "approve", "cloud"],
        &["driver", "approve", "acme.thing"],
    ];
    for args in cases {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_grusmi"))
            .args(args)
            .env_remove("GRUSMI_SOCKET")
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("XDG_DATA_HOME", dir.path())
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .output()
            .unwrap();
        let printed = [output.stdout, output.stderr].concat();
        let printed = String::from_utf8_lossy(&printed);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {printed}");
        assert!(printed.contains("E_USAGE"), "{args:?}: {printed}");
    }
}

#[test]
fn the_binary_reports_an_unreachable_daemon_with_exit_code_4() {
    let dir = TempDir::new().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_grusmi"))
        .arg("--socket")
        .arg(dir.path().join("missing.sock"))
        .arg("ps")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("error[E_NO_DAEMON]: cannot reach grusmid"),
        "{stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_binary_finds_the_daemon_through_grusmi_socket() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("found.sock");
    let _server = fake(&socket, |request| {
        vec![Response::result(request.id, json!(PsResult::default())).to_line()]
    });
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_grusmi"))
        .args(["ps", "--json"])
        .env("GRUSMI_SOCKET", &socket)
        .env_remove("XDG_RUNTIME_DIR")
        .output()
        .await
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed["schema"], json!(1));
}

#[tokio::test]
async fn ps_lists_the_processes_of_jobs_that_cloned() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let result = PsResult {
        processes: vec![
            ProcessRow {
                pid: Pid(0),
                ppid: None,
                job: JobId(2),
                kind: "process".to_owned(),
                state: "blocked".to_owned(),
                tokens: 900,
                program: None,
            },
            ProcessRow {
                pid: Pid(3),
                ppid: Some(Pid(0)),
                job: JobId(2),
                kind: "process".to_owned(),
                state: "zombie".to_owned(),
                tokens: 300,
                program: Some("reviewer".to_owned()),
            },
        ],
        ..PsResult::default()
    };
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(result)).to_line()]
    });
    let (result, out) = run(&["ps"], &socket).await;
    assert_eq!(result, Ok(0));
    let line = |prefix: &str| {
        out.lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("no `{prefix}` line in {out}"))
            .split_whitespace()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        line("PID"),
        ["PID", "PPID", "JOB", "KIND", "STATE", "PROGRAM", "TOKENS"]
    );
    assert_eq!(
        line("0 "),
        ["0", "-", "2", "process", "blocked", "-", "900"]
    );
    assert_eq!(
        line("3 "),
        ["3", "0", "2", "process", "zombie", "reviewer", "300"]
    );
}

#[tokio::test]
async fn ps_lists_the_core_pool_and_jobs_without_a_core() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let result = PsResult {
        jobs: vec![JobRow {
            job: JobId(2),
            title: "Plan it".to_owned(),
            state: "no core".to_owned(),
            core: None,
            tokens: 0,
            age_ms: 1_000,
            question: None,
            budget: None,
            warned: false,
            calls: 0,
            cost_micros: 0,
            stalled: false,
            faults: 0,
            turns: 0,
        }],
        cores: vec![
            CoreRow {
                id: CoreId::new("big"),
                size: CoreSize::Large,
                online: false,
                in_flight: 0,
                concurrency: 1,
                context_window: 131_072,
                input_cost: 0.5,
            },
            CoreRow {
                id: CoreId::new("small"),
                size: CoreSize::Small,
                online: true,
                in_flight: 1,
                concurrency: 2,
                context_window: 32_768,
                input_cost: 0.0,
            },
        ],
        ..PsResult::default()
    };
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(result)).to_line()]
    });
    let (result, out) = run(&["ps"], &socket).await;
    assert_eq!(result, Ok(0));
    let line = |prefix: &str| {
        out.lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("no `{prefix}` line in {out}"))
            .to_owned()
    };
    assert!(line("2 ").contains("no core"), "{out}");
    assert_eq!(
        line("CORE ").split_whitespace().collect::<Vec<_>>(),
        ["CORE", "SIZE", "STATE", "LOAD", "CONTEXT", "INPUT"]
    );
    assert_eq!(
        line("big ").split_whitespace().collect::<Vec<_>>(),
        ["big", "large", "offline", "0/1", "131072", "0.5"]
    );
    assert_eq!(
        line("small ").split_whitespace().collect::<Vec<_>>(),
        ["small", "small", "online", "1/2", "32768", "0"]
    );
}

#[test]
fn a_lost_job_exits_with_one() {
    let lost = JobSummary {
        status: JobStatus::Lost,
        failure: Some("the daemon could not replay its log: line 9: replay diverged".to_owned()),
        ..summary()
    };
    let text = grusmi_cli::summary_text(&lost);
    assert!(
        text.starts_with("job 2: lost\nreason: the daemon could not replay its log"),
        "{text}"
    );
    assert_eq!(grusmi_cli::exit_code(&lost), 1);
}

#[tokio::test]
async fn ps_shows_the_tokens_against_the_hard_budget_and_marks_a_warned_job() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let row = |job, tokens, warned| JobRow {
        job: JobId(job),
        title: format!("Job {job}"),
        state: "calling".to_owned(),
        core: None,
        tokens,
        age_ms: 1_000,
        question: None,
        budget: Some(Budget {
            soft_tokens: 100_000,
            hard_tokens: 150_000,
        }),
        warned,
        calls: 0,
        cost_micros: 0,
        stalled: false,
        faults: 0,
        turns: 0,
    };
    let result = PsResult {
        jobs: vec![row(1, 12_400, false), row(2, 120_000, true)],
        ..PsResult::default()
    };
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(result)).to_line()]
    });
    let (result, out) = run(&["ps"], &socket).await;
    assert_eq!(result, Ok(0));
    let tokens = |title: &str| {
        out.lines()
            .find(|line| line.ends_with(title))
            .unwrap_or_else(|| panic!("no `{title}` line in {out}"))
            .split_whitespace()
            .nth(3)
            .unwrap()
            .to_owned()
    };
    assert_eq!(tokens("Job 1"), "12k/150k");
    assert_eq!(tokens("Job 2"), "120k/150k!");
}

#[tokio::test]
async fn ps_shows_the_calls_and_the_cost_of_each_job() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let row = |job, calls, cost_micros, state: &str| JobRow {
        job: JobId(job),
        title: format!("Job {job}"),
        state: state.to_owned(),
        core: None,
        tokens: 100,
        age_ms: 1_000,
        question: None,
        budget: None,
        warned: false,
        calls,
        cost_micros,
        stalled: state == "stalled",
        faults: 0,
        turns: 0,
    };
    let result = PsResult {
        jobs: vec![row(1, 37, 12_345, "stalled"), row(2, 0, 0, "calling")],
        ..PsResult::default()
    };
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(result)).to_line()]
    });
    let (result, out) = run(&["ps"], &socket).await;
    assert_eq!(result, Ok(0));
    let columns = |prefix: &str| {
        out.lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("no `{prefix}` line in {out}"))
            .split_whitespace()
            .take(6)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        columns("JOB"),
        ["JOB", "STATE", "AGE", "TOKENS", "CALLS", "COST"]
    );
    assert_eq!(columns("1 "), ["1", "stalled", "1s", "100", "37", "0.012"]);
    assert_eq!(columns("2 "), ["2", "calling", "1s", "100", "0", "-"]);
}

fn closing(socket: &Path, events: Vec<WatchEvent>) -> JoinHandle<Request> {
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let request = Request::parse(&lines.next_line().await.unwrap().unwrap()).unwrap();
        for event in events {
            writer
                .write_all(format!("{}\n", event.to_line()).as_bytes())
                .await
                .unwrap();
        }
        request
    })
}

fn watched() -> Vec<WatchEvent> {
    vec![
        WatchEvent::Admitted {
            job: JobId(3),
            title: "Fix the calculator".to_owned(),
        },
        WatchEvent::Question {
            job: JobId(3),
            pid: Pid(2),
            item: None,
            question: "Which file?".to_owned(),
            public_only: false,
        },
        WatchEvent::Suspended {
            job: JobId(3),
            pid: Pid(7),
        },
        WatchEvent::Resumed {
            job: JobId(3),
            pid: Pid(7),
        },
        WatchEvent::BudgetWarned { job: JobId(3) },
        WatchEvent::Stalled {
            job: JobId(3),
            pid: Pid(7),
        },
        WatchEvent::Finished {
            job: JobId(3),
            ok: true,
            tokens: 41_200,
            calls: 37,
            cost_micros: 12_000,
        },
        WatchEvent::Finished {
            job: JobId(4),
            ok: false,
            tokens: 300,
            calls: 2,
            cost_micros: 0,
        },
    ]
}

#[tokio::test]
async fn watch_prints_one_line_per_event_until_the_daemon_closes() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = closing(&socket, watched());
    let (result, out) = run(&["watch"], &socket).await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            "job 3 admitted: Fix the calculator",
            &format!(
                "job 3 asks: Which file? (answer with: grusmi inbox answer {} <text>)",
                question_id(JobId(3), Pid(2), "Which file?")
            ),
            "job 3 suspended (process 7)",
            "job 3 resumed (process 7)",
            "job 3 crossed its soft token budget",
            "job 3 stalled (process 7)",
            "job 3 finished ok, 41k tokens, 37 calls, 0.012",
            "job 4 finished failed, 300 tokens, 2 calls",
        ]
    );
    assert_eq!(server.await.unwrap().call, Call::Watch);
}

#[tokio::test]
async fn watch_prints_a_leak_line() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = closing(
        &socket,
        vec![WatchEvent::Leak {
            job: JobId(3),
            tool: "http.get".to_owned(),
        }],
    );
    let (result, out) = run(&["watch"], &socket).await;
    assert_eq!(result, Ok(0));
    assert_eq!(out.trim(), "job 3 blocked a leak through http.get");
}

#[tokio::test]
async fn watch_json_prints_each_event_as_json() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = closing(&socket, watched());
    let (result, out, _) = run_with(&["job", "watch"], &socket, true).await;
    assert_eq!(result, Ok(0));
    let parsed: Vec<WatchEvent> = out
        .lines()
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(value["schema"], json!(1), "{line}");
            value.as_object_mut().unwrap().remove("schema");
            serde_json::from_value(value).unwrap()
        })
        .collect();
    assert_eq!(parsed, watched());
}

#[test]
fn approvals_have_their_own_lines() {
    assert_eq!(
        grusmi_cli::event_line(&JobEvent::Approval {
            job: JobId(3),
            pid: Pid(1),
            item: None,
            request: "fs_write migrations/1.sql (rule migrations)".to_owned(),
            call: "call_0_0".to_owned(),
            operation: "fs.write".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        }),
        format!(
            "approval needed: fs_write migrations/1.sql (rule migrations) (answer with: grusmi inbox answer {} --approve|--deny)",
            approval_id(
                JobId(3),
                Pid(1),
                "fs_write migrations/1.sql (rule migrations)",
                "call_0_0"
            )
        )
    );
    assert_eq!(
        grusmi_cli::watch_line(&WatchEvent::Approval {
            job: JobId(3),
            pid: Pid(1),
            item: None,
            request: "fs_write migrations/1.sql (rule migrations)".to_owned(),
            call: "call_0_0".to_owned(),
        }),
        format!(
            "job 3 needs approval: fs_write migrations/1.sql (rule migrations) (answer with: grusmi inbox answer {} --approve|--deny)",
            approval_id(
                JobId(3),
                Pid(1),
                "fs_write migrations/1.sql (rule migrations)",
                "call_0_0"
            )
        )
    );
}

#[tokio::test]
async fn ps_shows_the_page_faults_per_turn_of_each_job() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let row = |job, faults, turns| JobRow {
        job: JobId(job),
        title: format!("Job {job}"),
        state: "calling".to_owned(),
        core: None,
        tokens: 100,
        age_ms: 1_000,
        question: None,
        budget: None,
        warned: false,
        calls: 3,
        cost_micros: 0,
        stalled: false,
        faults,
        turns,
    };
    let result = PsResult {
        jobs: vec![row(1, 2, 14), row(2, 0, 5)],
        ..PsResult::default()
    };
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(result)).to_line()]
    });
    let (result, out) = run(&["ps"], &socket).await;
    assert_eq!(result, Ok(0));
    let column = |prefix: &str| {
        out.lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("no `{prefix}` line in {out}"))
            .split_whitespace()
            .nth(6)
            .map(str::to_owned)
    };
    assert_eq!(column("JOB").as_deref(), Some("FAULTS"));
    assert_eq!(column("1 ").as_deref(), Some("2/14"));
    assert_eq!(column("2 ").as_deref(), Some("-"));
}

fn note_row(id: &str, text: &str) -> grusmi_abi::control::NoteRow {
    grusmi_abi::control::NoteRow {
        id: id.to_owned(),
        job: JobId(4),
        pid: Pid(9),
        program: "keeper".to_owned(),
        owner: Some(1000),
        text: text.to_owned(),
        replaces: None,
    }
}

#[tokio::test]
async fn memory_list_shows_each_note_with_its_owner_and_its_program() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let rows = vec![
        note_row("4-0", "add lives in calc.py\nsecond line"),
        grusmi_abi::control::NoteRow {
            owner: None,
            ..note_row("4-1", "run the tests with -q")
        },
    ];
    let server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(rows)).to_line()]
    });
    let (result, out) = run(&["memory", "list"], &socket).await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        out,
        "NOTE   JOB  OWNER    PROGRAM TEXT\n4-0    4    uid 1000 keeper  add lives in calc.py\n4-1    4    unknown  keeper  run the tests with -q\n"
    );
    assert_eq!(server.await.unwrap()[0].call, Call::Notes);
}

#[tokio::test]
async fn memory_list_can_show_one_program() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let mut other = note_row("5-0", "not mine");
    other.program = "other".to_owned();
    let rows = vec![note_row("4-0", "mine"), other];
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(rows)).to_line()]
    });
    let (result, out) = run(&["memory", "list", "--program", "keeper"], &socket).await;
    assert_eq!(result, Ok(0));
    assert!(out.contains("4-0") && !out.contains("5-0"), "{out}");
}

#[tokio::test]
async fn memory_show_prints_the_whole_note() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let row = note_row("4-1", "run the tests\nwith -q");
    let _server = fake(&socket, move |request| {
        vec![Response::result(request.id, json!(row)).to_line()]
    });
    let (result, out) = run(&["memory", "show", "note:4-1"], &socket).await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        out,
        "note:4-1 of uid 1000 in program keeper, from job 4, process 9\nrun the tests\nwith -q\n"
    );
}

#[tokio::test]
async fn job_output_prints_only_the_output_on_stdout() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(&socket, |request| {
        let done = JobSummary {
            output: Some("Hello, Ana".to_owned()),
            ..summary()
        };
        vec![
            JobEvent::ToolStarted {
                job: JobId(2),
                tool: "fs.read".to_owned(),
            }
            .to_line(),
            Response::result(request.id, json!(done)).to_line(),
        ]
    });
    let (result, out, err) = run_with(&["job", "output", "2"], &socket, false).await;
    assert_eq!(result, Ok(0));
    assert_eq!(out, "Hello, Ana\n");
    assert!(err.contains("job 2: done"), "{err}");
    assert_eq!(
        server.await.unwrap()[0].call,
        Call::Attach { job: JobId(2) }
    );
}

#[tokio::test]
async fn a_failed_job_with_scope_denials_is_e_scope_in_json() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(&socket, |request| {
        let denied = JobSummary {
            status: JobStatus::Failed,
            denied: vec!["fs.write note.txt".to_owned()],
            blocked: blocked(BlockCause::Scope),
            ..summary()
        };
        vec![Response::result(request.id, json!(denied)).to_line()]
    });
    let (result, out, _) = run_with(&["job", "output", "2"], &socket, true).await;
    assert_eq!(result, Ok(3));
    let printed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(printed["code"], json!("E_SCOPE"));
    assert_eq!(printed["summary"]["denied"], json!(["fs.write note.txt"]));
    assert_eq!(
        printed["summary"]["blocked"],
        json!([{ "op": "fs.write", "target": "note.txt", "cause": "scope", "confidentiality": "confidential" }])
    );
}

#[tokio::test]
async fn the_aliases_dispatch_to_the_job_commands() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(&socket, |request| {
        vec![Response::result(request.id, json!(PsResult::default())).to_line()]
    });
    assert_eq!(run(&["ps"], &socket).await.0, Ok(0));
    assert_eq!(server.await.unwrap()[0].call, Call::Ps);

    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(&socket, |request| {
        vec![Response::result(request.id, json!(summary())).to_line()]
    });
    assert_eq!(run(&["watch", "3"], &socket).await.0, Ok(0));
    assert_eq!(
        server.await.unwrap()[0].call,
        Call::Attach { job: JobId(3) }
    );

    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = closing(&socket, Vec::new());
    assert_eq!(run(&["watch"], &socket).await.0, Ok(0));
    assert_eq!(server.await.unwrap().call, Call::Watch);
}

#[test]
fn job_submit_is_an_unknown_command() {
    for gone in [
        ["grusmi", "job", "submit", "job.toml"],
        ["grusmi", "memory", "sign", "1-0"],
    ] {
        let error = Cli::try_parse_from(gone).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
        assert_eq!(error.exit_code(), 2);
    }
}

#[test]
fn the_old_flat_commands_are_gone() {
    let old_run = Cli::try_parse_from(["grusmi", "run", "--repo", ".", "--job", "x"]).unwrap_err();
    assert_eq!(old_run.kind(), clap::error::ErrorKind::UnknownArgument);
    let gone: [&[&str]; 12] = [
        &["check", "x"],
        &["notes"],
        &["install", "x.grus"],
        &["allow", "p", "--exe", "x"],
        &["programs"],
        &["policy", "suggest", "1"],
        &["attach", "1"],
        &["trace", "1"],
        &["kill", "1"],
        &["operator"],
        &["reply", "1", "yes"],
        &["approve", "1"],
    ];
    for args in gone {
        let error =
            Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::InvalidSubcommand,
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn job_watch_draws_instruction_rows() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(&socket, |request| {
        let job = JobId(2);
        vec![
            JobEvent::InstructionStarted {
                job,
                line: 3,
                pid: Pid(4),
                text: "Say hello".to_owned(),
                item: None,
            }
            .to_line(),
            JobEvent::ScopeDenied {
                job,
                pid: Pid(4),
                line: Some(3),
                op: "fs.write".to_owned(),
                target: "note.txt".to_owned(),
                confidentiality: grusmi_abi::Confidentiality::Public,
                item: None,
            }
            .to_line(),
            JobEvent::InstructionEnded {
                job,
                line: 3,
                pid: Pid(4),
                ok: true,
                core: Some(CoreId::new("cloud")),
                elapsed_ms: 2_400,
                cost_micros: 100,
                excerpt: "hi".to_owned(),
                confidential: true,
                item: None,
            }
            .to_line(),
            Response::result(request.id, json!(summary())).to_line(),
        ]
    });
    let (result, out) = run(&["job", "watch", "2"], &socket).await;
    assert_eq!(result, Ok(0));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "L3 started  Say hello");
    assert_eq!(lines[1], "L3 blocked  fs.write note.txt (out of scope)");
    assert_eq!(lines[2], "L3 done     → \"hi\" · cloud · 2.4 s · $0.0001");
    assert!(lines[3].starts_with("job 2: done"), "{out}");
}

#[test]
fn the_summary_has_one_line_per_block() {
    let stopped = JobSummary {
        status: JobStatus::Failed,
        denied: vec!["fs.write note.txt".to_owned(), "http.get x.com".to_owned()],
        blocked: [blocked(BlockCause::Scope), blocked(BlockCause::Leak)].concat(),
        ..summary()
    };
    let text = grusmi_cli::summary_text(&stopped);
    assert!(
        text.contains(
            "\nblocked: fs.write note.txt (out of scope)\nblocked: fs.write note.txt (confidential data)\n"
        ),
        "{text}"
    );
    assert!(!text.contains("x.com"), "{text}");
    let hostile = JobSummary {
        status: JobStatus::Failed,
        blocked: vec![JobBlock {
            block: Block {
                target: "a\x1b[2J".to_owned(),
                ..blocked(BlockCause::Scope).remove(0).block
            },
            confidentiality: grusmi_abi::Confidentiality::Public,
        }],
        ..summary()
    };
    assert!(!grusmi_cli::summary_text(&hostile).contains('\x1b'));
    assert!(!grusmi_cli::summary_text(&summary()).contains("blocked"));
}

#[test]
fn only_a_failed_job_lists_its_blocks() {
    for status in [JobStatus::Killed, JobStatus::Done, JobStatus::Lost] {
        let stopped = JobSummary {
            status,
            blocked: blocked(BlockCause::Scope),
            ..summary()
        };
        let text = grusmi_cli::summary_text(&stopped);
        assert!(!text.contains("blocked"), "{text}");
    }
}

#[test]
fn what_waits_inside_a_loop_says_its_item() {
    let item = Some(grusmi_abi::Item {
        number: 2,
        total: 3,
    });
    let approval = JobEvent::Approval {
        job: JobId(3),
        pid: Pid(1),
        item,
        request: "mail.send team@example.com, subject Rain".to_owned(),
        call: "call_0_0".to_owned(),
        operation: "mail.send".to_owned(),
        confidentiality: grusmi_abi::Confidentiality::Public,
    };
    let question = JobEvent::Question {
        job: JobId(3),
        pid: Pid(1),
        item,
        question: "Go on?".to_owned(),
        public_only: false,
    };
    let watched = WatchEvent::Approval {
        job: JobId(3),
        pid: Pid(1),
        item,
        request: "mail.send team@example.com, subject Rain".to_owned(),
        call: "call_0_0".to_owned(),
    };
    for (line, start) in [
        (
            grusmi_cli::event_line(&approval),
            "approval needed, item 2 of 3: mail.send team@example.com, subject Rain (",
        ),
        (
            grusmi_cli::event_line(&question),
            "question, item 2 of 3: Go on? (",
        ),
        (
            grusmi_cli::watch_line(&watched),
            "job 3, item 2 of 3, needs approval: mail.send team@example.com, subject Rain (",
        ),
    ] {
        assert!(line.starts_with(start), "{line}");
    }
}
