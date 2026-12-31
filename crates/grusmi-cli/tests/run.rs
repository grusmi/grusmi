use std::collections::BTreeMap;
use std::io::{self, BufRead, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use grusmi_abi::control::{
    Call, DIGEST_MISMATCH, Installed, JobEvent, JobStatus, JobSummary, Launched, NOT_FOUND,
    ProgramState, Request, Response, RpcError,
};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::schedule::Pausing;
use grusmi_abi::{Block, BlockCause, CoreId, JobBlock, JobId, Pid};
use grusmi_cli::{Answers, Cli, Context, Display, ErrorCode, Failure, Size, Typed, execute};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

const DIGEST: &str = "abcdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890";

struct Untouchable;

impl Read for Untouchable {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("grusmi run read the standard input without a terminal");
    }
}

impl BufRead for Untouchable {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        panic!("grusmi run read the standard input without a terminal");
    }

    fn consume(&mut self, _: usize) {}
}

fn fake(
    socket: &Path,
    answer: impl Fn(&Request) -> Vec<String> + Send + 'static,
) -> JoinHandle<Vec<Request>> {
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return Vec::new();
        };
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

async fn grusmi(args: &[&str], socket: &Path, json: bool) -> (Result<u8, Failure>, String, String) {
    on_screen(args, socket, json, grusmi_cli::Display::default()).await
}

async fn on_screen(
    args: &[&str],
    socket: &Path,
    json: bool,
    display: grusmi_cli::Display,
) -> (Result<u8, Failure>, String, String) {
    let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut input = Untouchable;
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.to_path_buf(),
        json: json || cli.json,
        terminal: false,
        display,
        input: &mut input,
    };
    let result = execute(cli.command, context, &mut out, &mut err).await;
    (
        result,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn block(cause: BlockCause) -> JobBlock {
    JobBlock {
        block: Block {
            op: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            cause,
        },
        confidentiality: grusmi_abi::Confidentiality::Confidential,
    }
}

fn summary(status: JobStatus, blocked: &[BlockCause]) -> JobSummary {
    JobSummary {
        job: JobId(1),
        status,
        failure: (status != JobStatus::Done).then(|| "the instruction failed".to_owned()),
        dir: "/state/jobs/1".to_owned(),
        value: None,
        output: (status == JobStatus::Done).then(|| "Hello, Ana".to_owned()),
        denied: Vec::new(),
        blocked: blocked.iter().copied().map(block).collect(),
        confidential_failure: false,
    }
}

fn installed(state: ProgramState) -> Installed {
    Installed {
        name: "notes".to_owned(),
        digest: DIGEST.to_owned(),
        can: vec!["fs.write in notes/".to_owned()],
        permissions: vec![grusmi_abi::Permission {
            can: "fs.write in notes/".to_owned(),
            lines: vec![4],
            repeats: Vec::new(),
        }],
        state,
        request: (state == ProgramState::Pending).then(|| "program-notes-abcdef123456".to_owned()),
        previous_can: None,
        pending_digest: None,
        unoffered: Vec::new(),
        review: None,
        previous_review: None,
        pauses: Vec::new(),
    }
}

fn daemon(
    state: ProgramState,
    end: JobSummary,
) -> impl Fn(&Request) -> Vec<String> + Send + 'static {
    move |request| {
        let result = |value: Value| vec![Response::result(request.id, value).to_line()];
        match &request.call {
            Call::ProgramInstall { .. } => result(json!(installed(state))),
            Call::RunProgram { name, .. } => result(json!(Launched {
                job: JobId(1),
                program: name.clone(),
                digest: DIGEST.to_owned(),
            })),
            Call::Attach { job } => vec![
                JobEvent::InstructionStarted {
                    job: *job,
                    line: 3,
                    pid: Pid(0),
                    text: "Say hello".to_owned(),
                    item: None,
                }
                .to_line(),
                JobEvent::InstructionEnded {
                    job: *job,
                    line: 3,
                    pid: Pid(0),
                    ok: true,
                    core: Some(CoreId::new("cloud")),
                    elapsed_ms: 1_200,
                    cost_micros: 100,
                    excerpt: "Hello, Ana".to_owned(),
                    confidential: true,
                    item: None,
                }
                .to_line(),
                Response::result(request.id, json!(end)).to_line(),
            ],
            _ => vec![
                Response::error(json!(request.id), RpcError::new(-32_601, "unexpected call"))
                    .to_line(),
            ],
        }
    }
}

fn failing(code: i64) -> impl Fn(&Request) -> Vec<String> + Send + 'static {
    move |request| {
        vec![Response::error(json!(request.id), RpcError::new(code, "refused")).to_line()]
    }
}

fn calls(requests: &[Request]) -> Vec<&Call> {
    requests.iter().map(|request| &request.call).collect()
}

#[tokio::test]
async fn run_by_name_sends_run_program_and_prints_only_the_output() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(
        &socket,
        daemon(ProgramState::Approved, summary(JobStatus::Done, &[])),
    );
    let (result, out, err) = grusmi(&["run", "notes"], &socket, false).await;
    assert_eq!(result, Ok(0));
    assert_eq!(out, "Hello, Ana\n");
    assert!(err.contains("L3 started  Say hello"), "{err}");
    assert!(err.contains("L3 done     → \"Hello, Ana\""), "{err}");
    assert!(err.contains("job 1: done"), "{err}");
    assert!(!err.contains('\x1b'), "{err:?}");
    let requests = server.await.unwrap();
    assert_eq!(
        calls(&requests)[0],
        &Call::RunProgram {
            name: "notes".to_owned(),
            digest: None,
            arguments: Default::default(),
            confidential: Vec::new(),
            request_id: None,
        }
    );
    assert_eq!(calls(&requests)[1], &Call::Attach { job: JobId(1) });
}

#[tokio::test]
async fn run_from_a_file_installs_and_pins_the_digest() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = dir.path().join("notes.grus");
    std::fs::write(&file, "Program notes\n").unwrap();
    let server = fake(
        &socket,
        daemon(ProgramState::Approved, summary(JobStatus::Done, &[])),
    );
    let (result, out, _) = grusmi(&["run", file.to_str().unwrap()], &socket, false).await;
    assert_eq!(result, Ok(0));
    assert_eq!(out, "Hello, Ana\n");
    let requests = server.await.unwrap();
    let calls = calls(&requests);
    assert_eq!(
        calls[0],
        &Call::ProgramInstall {
            source: "Program notes\n".to_owned(),
            approve: None,
            parts: BTreeMap::new(),
        }
    );
    assert!(
        matches!(calls[1], Call::RunProgram { name, digest: Some(digest), .. } if name == "notes" && digest == DIGEST),
        "{:?}",
        calls[1]
    );
}

#[tokio::test]
async fn run_from_a_file_without_a_terminal_is_pending_and_exits_with_three() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = dir.path().join("notes.grus");
    std::fs::write(&file, "Program notes\n").unwrap();
    let server = fake(
        &socket,
        daemon(ProgramState::Pending, summary(JobStatus::Done, &[])),
    );
    let (result, out, _) = grusmi(&["run", file.to_str().unwrap()], &socket, false).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::PendingApproval);
    assert_eq!(failure.code.exit(), 3);
    assert_eq!(
        failure.hint.as_deref(),
        Some(
            format!(
                "approve with: grusmi run {} --digest {DIGEST}",
                file.display()
            )
            .as_str()
        )
    );
    assert!(out.is_empty(), "{out}");
    let requests = server.await.unwrap();
    assert!(
        calls(&requests)
            .iter()
            .all(|call| !matches!(call, Call::RunProgram { .. }))
    );
}

#[tokio::test]
async fn running_a_file_by_its_digest_names_the_schedules_it_pauses() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = dir.path().join("notes.grus");
    std::fs::write(&file, "Program notes\n").unwrap();
    let others = daemon(ProgramState::Approved, summary(JobStatus::Done, &[]));
    let _server = fake(&socket, move |request| match &request.call {
        Call::ProgramInstall { .. } => {
            let pauses = vec![Pausing {
                schedule: "rain".to_owned(),
                reason: "`notes` now asks for input `day`".to_owned(),
            }];
            let answer = Installed {
                pauses,
                ..installed(ProgramState::Approved)
            };
            vec![Response::result(request.id, json!(answer)).to_line()]
        }
        _ => others(request),
    });
    let args = ["run", file.to_str().unwrap(), "--digest", DIGEST];
    let (result, _, err) = grusmi(&args, &socket, false).await;
    assert_eq!(result, Ok(0));
    let warning = "warning: this version pauses schedule `rain`: `notes` now asks for input `day`";
    assert!(err.contains(warning), "{err}");
}

#[tokio::test]
async fn run_with_detach_prints_the_job_and_exits() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(
        &socket,
        daemon(ProgramState::Approved, summary(JobStatus::Done, &[])),
    );
    let (result, out, _) = grusmi(&["run", "notes", "--detach"], &socket, false).await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        out,
        "job 1 started (notes at abcdef123456)\nnext: grusmi watch 1\n"
    );
    let requests = server.await.unwrap();
    assert!(
        calls(&requests)
            .iter()
            .all(|call| !matches!(call, Call::Attach { .. }))
    );
}

#[tokio::test]
async fn run_with_detach_and_json_prints_one_launched_line() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(
        &socket,
        daemon(ProgramState::Approved, summary(JobStatus::Done, &[])),
    );
    let (result, out, _) = grusmi(&["run", "notes", "--detach", "--json"], &socket, false).await;
    assert_eq!(result, Ok(0));
    let lines: Vec<Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines,
        [json!({
            "schema": 1,
            "event": "launched",
            "job": 1,
            "program": "notes",
            "digest": DIGEST,
        })]
    );
}

#[tokio::test]
async fn a_blocked_run_exits_with_three() {
    for (causes, code, text) in [
        (vec![BlockCause::Scope], "E_SCOPE", "(out of scope)"),
        (vec![BlockCause::Leak], "E_BLOCKED", "(confidential data)"),
        (vec![BlockCause::Policy], "E_BLOCKED", "(denied by policy)"),
        (
            vec![BlockCause::Policy, BlockCause::Scope],
            "E_SCOPE",
            "(out of scope)",
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("grusmi.sock");
        let end = summary(JobStatus::Failed, &causes);
        let _server = fake(&socket, daemon(ProgramState::Approved, end.clone()));
        let (result, out, err) = grusmi(&["run", "notes"], &socket, false).await;
        assert_eq!(result, Ok(3));
        assert!(out.is_empty(), "{out}");
        assert!(
            err.contains(&format!("blocked: fs.write note.txt {text}")),
            "{err}"
        );

        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("grusmi.sock");
        let _server = fake(&socket, daemon(ProgramState::Approved, end));
        let (result, out, _) = grusmi(&["run", "notes", "--json"], &socket, true).await;
        assert_eq!(result, Ok(3));
        let last: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        assert_eq!(last["code"], json!(code));
    }
}

#[tokio::test]
async fn a_recovered_run_exits_with_zero() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let end = JobSummary {
        denied: vec!["fs.write note.txt".to_owned()],
        ..summary(JobStatus::Done, &[])
    };
    let _server = fake(&socket, daemon(ProgramState::Approved, end));
    let (result, out, err) = grusmi(&["run", "notes"], &socket, false).await;
    assert_eq!(result, Ok(0));
    assert_eq!(out, "Hello, Ana\n");
    assert!(!err.contains("blocked"), "{err}");
}

#[tokio::test]
async fn a_declared_failure_without_blocks_exits_with_one() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let end = JobSummary {
        denied: vec!["fs.write note.txt".to_owned()],
        ..summary(JobStatus::Failed, &[])
    };
    let _server = fake(&socket, daemon(ProgramState::Approved, end));
    let (result, _, _) = grusmi(&["run", "notes"], &socket, false).await;
    assert_eq!(result, Ok(1));
}

#[tokio::test]
async fn only_a_job_that_ended_done_writes_to_stdout() {
    for status in [JobStatus::Failed, JobStatus::Killed, JobStatus::Lost] {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("grusmi.sock");
        let end = JobSummary {
            output: Some("line 4: `bogus` is not one of yes, no".to_owned()),
            ..summary(status, &[])
        };
        let _server = fake(&socket, daemon(ProgramState::Approved, end.clone()));
        let (result, out, err) = grusmi(&["run", "notes"], &socket, false).await;
        assert_eq!(result, Ok(1));
        assert_eq!(out, "", "{status:?}");
        assert!(err.contains("reason: the instruction failed"), "{err}");

        let socket = dir.path().join("output.sock");
        let _server = fake(&socket, daemon(ProgramState::Approved, end));
        let (result, out, _) = grusmi(&["job", "output", "0"], &socket, false).await;
        assert_eq!(result, Ok(1));
        assert_eq!(out, "", "{status:?}");
    }
}

#[tokio::test]
async fn a_failed_run_exits_with_one() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(
        &socket,
        daemon(ProgramState::Approved, summary(JobStatus::Failed, &[])),
    );
    let (result, _, _) = grusmi(&["run", "notes"], &socket, false).await;
    assert_eq!(result, Ok(1));
}

#[tokio::test]
async fn run_inputs_and_public_names_reach_the_daemon() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = fake(
        &socket,
        daemon(ProgramState::Approved, summary(JobStatus::Done, &[])),
    );
    let (result, _, _) = grusmi(
        &[
            "run",
            "notes",
            "--input",
            "name=Ana",
            "--input",
            "topic=a=b",
            "--confidential",
            "name",
            "--digest",
            DIGEST,
            "--request-id",
            "once",
        ],
        &socket,
        false,
    )
    .await;
    assert_eq!(result, Ok(0));
    let requests = server.await.unwrap();
    assert_eq!(
        calls(&requests)[0],
        &Call::RunProgram {
            name: "notes".to_owned(),
            digest: Some(DIGEST.to_owned()),
            arguments: [
                ("name".to_owned(), "Ana".to_owned()),
                ("topic".to_owned(), "a=b".to_owned()),
            ]
            .into(),
            confidential: vec!["name".to_owned()],
            request_id: Some("once".to_owned()),
        }
    );
}

#[tokio::test]
async fn an_input_without_equals_is_a_usage_error() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("missing.sock");
    for inputs in [
        vec!["--input", "name"],
        vec!["--input", "a=1", "--input", "a=2"],
    ] {
        let mut args = vec!["run", "notes"];
        args.extend(inputs);
        let (result, _, _) = grusmi(&args, &socket, false).await;
        assert_eq!(result.unwrap_err().code, ErrorCode::Usage, "{args:?}");
        let cli =
            Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
        assert_eq!(
            grusmi_cli::check_local(&cli.command, false, false)
                .unwrap_err()
                .code,
            ErrorCode::Usage
        );
    }
}

#[tokio::test]
async fn an_unknown_program_is_not_found() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(&socket, failing(NOT_FOUND));
    let (result, _, _) = grusmi(&["run", "nope"], &socket, false).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::NotFound);
    assert_eq!(failure.code.exit(), 1);
}

#[tokio::test]
async fn a_digest_mismatch_on_run_is_a_usage_error() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(&socket, failing(DIGEST_MISMATCH));
    let (result, _, _) = grusmi(&["run", "notes", "--digest", "0000"], &socket, false).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(failure.code.exit(), 2);
}

#[tokio::test]
async fn run_on_a_terminal_redraws_the_view_on_stderr() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let _server = fake(
        &socket,
        daemon(ProgramState::Approved, summary(JobStatus::Done, &[])),
    );
    let display = grusmi_cli::Display {
        terminal: false,
        stdout: false,
        stderr: true,
        color: false,
        size: Size {
            width: 80,
            height: 24,
        },
    };
    let (result, out, err) = on_screen(&["run", "notes"], &socket, false, display).await;
    assert_eq!(result, Ok(0));
    assert_eq!(out, "Hello, Ana\n");
    assert!(err.contains("\x1b[2F\x1b[J"), "{err:?}");
    assert!(err.contains("notes  ·  job 1  ·  done"), "{err:?}");
    assert!(err.contains("  ✓ L3"), "{err:?}");
    assert!(err.contains("job 1: done"), "{err:?}");
}

#[tokio::test]
async fn the_pending_hint_repeats_the_inputs() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let file = dir.path().join("notes.grus");
    std::fs::write(&file, "Program notes\n").unwrap();
    let _server = fake(
        &socket,
        daemon(ProgramState::Pending, summary(JobStatus::Done, &[])),
    );
    let args = [
        "run",
        file.to_str().unwrap(),
        "--input",
        "name=Ana",
        "--input",
        "note=it's here",
        "--confidential",
        "name",
        "--request-id",
        "once",
        "--detach",
    ];
    let failure = grusmi(&args, &socket, false).await.0.unwrap_err();
    assert_eq!(
        failure.hint,
        Some(format!(
            "approve with: grusmi run {} --input name=Ana --input 'note=it'\\''s here' --confidential name --request-id once --detach --digest {DIGEST}",
            file.display()
        ))
    );
}

enum Key {
    Type(&'static str),
    Close,
}

struct Keyboard {
    typed_before: Vec<&'static str>,
    keys: std::vec::IntoIter<Key>,
}

impl Answers for Keyboard {
    fn discard(&mut self) {
        self.typed_before.clear();
    }

    fn poll(&mut self) -> io::Result<Typed> {
        if let Some(line) = self.typed_before.pop() {
            return Ok(Typed::Line(line.to_owned()));
        }
        Ok(match self.keys.next() {
            Some(Key::Type(line)) => Typed::Line(line.to_owned()),
            Some(Key::Close) => Typed::Closed,
            None => Typed::Nothing,
        })
    }
}

fn question() -> JobEvent {
    JobEvent::Question {
        job: JobId(1),
        pid: Pid(2),
        item: None,
        question: "Which file?".to_owned(),
        public_only: false,
    }
}

fn approval() -> JobEvent {
    JobEvent::Approval {
        job: JobId(1),
        pid: Pid(3),
        item: None,
        request: "fs.write a.txt (rule ask-writes)".to_owned(),
        call: "call_1".to_owned(),
        operation: "fs.write".to_owned(),
        confidentiality: grusmi_abi::Confidentiality::Public,
    }
}

async fn asking(
    listener: UnixListener,
    event: JobEvent,
    decided: mpsc::UnboundedSender<Call>,
    waiting: bool,
    end_after: Option<Duration>,
) {
    let answered = Arc::new(Notify::new());
    while let Ok((stream, _)) = listener.accept().await {
        let (event, decided, answered) = (event.clone(), decided.clone(), Arc::clone(&answered));
        tokio::spawn(async move {
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request = Request::parse(&line).unwrap();
                let reply = match &request.call {
                    Call::RunProgram { name, .. } => json!(Launched {
                        job: JobId(1),
                        program: name.clone(),
                        digest: DIGEST.to_owned(),
                    }),
                    Call::Attach { .. } => {
                        let line = format!("{}\n", event.to_line());
                        writer.write_all(line.as_bytes()).await.unwrap();
                        match end_after {
                            Some(delay) => tokio::time::sleep(delay).await,
                            None => answered.notified().await,
                        }
                        json!(summary(JobStatus::Done, &[]))
                    }
                    Call::Inbox if waiting => {
                        json!([InboxItem::of_event(&event, "notes").unwrap()])
                    }
                    Call::Inbox => json!([]),
                    call => {
                        decided.send(call.clone()).unwrap();
                        answered.notify_one();
                        json!({})
                    }
                };
                let line = format!("{}\n", Response::result(request.id, reply).to_line());
                let _ = writer.write_all(line.as_bytes()).await;
            }
        });
    }
}

struct Dialogue {
    result: Result<u8, Failure>,
    out: String,
    err: String,
    decided: Vec<Call>,
}

struct Scene {
    event: JobEvent,
    waiting: bool,
    end_after: Option<Duration>,
    typed_before: Vec<&'static str>,
    keys: Vec<Key>,
    rich: bool,
}

impl Scene {
    fn new(event: JobEvent, keys: Vec<Key>) -> Scene {
        Scene {
            event,
            waiting: true,
            end_after: None,
            typed_before: Vec::new(),
            keys,
            rich: true,
        }
    }

    async fn play(self) -> Dialogue {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("grusmi.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let (sender, mut decided) = mpsc::unbounded_channel();
        let server = tokio::spawn(asking(
            listener,
            self.event,
            sender,
            self.waiting,
            self.end_after,
        ));
        let cli = Cli::try_parse_from(["grusmi", "run", "notes"]).unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut keyboard = Keyboard {
            typed_before: self.typed_before,
            keys: self.keys.into_iter(),
        };
        let context = Context {
            environment: grusmi_cli::Environment::default(),
            answers: Some(&mut keyboard),
            socket: socket.clone(),
            json: false,
            terminal: false,
            display: Display {
                stderr: self.rich,
                ..Display::default()
            },
            input: &mut Untouchable,
        };
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            execute(cli.command, context, &mut out, &mut err),
        )
        .await
        .expect("grusmi run never ended");
        server.abort();
        let mut calls = Vec::new();
        while let Ok(call) = decided.try_recv() {
            calls.push(call);
        }
        Dialogue {
            result,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            decided: calls,
        }
    }
}

fn notes_reply() -> Call {
    Call::Reply {
        job: JobId(1),
        text: "notes.txt".to_owned(),
        question: Some("Which file?".to_owned()),
        pid: Some(Pid(2)),
        public: false,
    }
}

#[tokio::test]
async fn a_question_is_answered_from_the_terminal() {
    for rich in [true, false] {
        let scene = Scene {
            rich,
            ..Scene::new(question(), vec![Key::Type("notes.txt"), Key::Type("")])
        };
        let ran = scene.play().await;
        assert_eq!(ran.result, Ok(0));
        assert_eq!(ran.decided, [notes_reply()]);
        assert_eq!(ran.out, "Hello, Ana\n");
        assert!(
            ran.err.contains("job 1 (notes) asks: Which file?"),
            "{:?}",
            ran.err
        );
    }
}

#[tokio::test]
async fn an_approval_is_answered_from_the_terminal() {
    for (keys, deny) in [
        (vec![Key::Type("y")], false),
        (vec![Key::Type("n")], true),
        (vec![Key::Type("maybe"), Key::Type("yes")], false),
    ] {
        let ran = Scene::new(approval(), keys).play().await;
        assert_eq!(ran.result, Ok(0));
        assert_eq!(
            ran.decided,
            [Call::Approve {
                job: JobId(1),
                pid: Pid(3),
                request: "fs.write a.txt (rule ask-writes)".to_owned(),
                call: "call_1".to_owned(),
                deny,
            }]
        );
    }
}

#[tokio::test]
async fn lines_typed_before_the_question_are_discarded() {
    let scene = Scene {
        typed_before: vec!["y"],
        ..Scene::new(approval(), vec![Key::Type("n")])
    };
    let ran = scene.play().await;
    assert!(
        matches!(ran.decided[..], [Call::Approve { deny: true, .. }]),
        "{:?}",
        ran.decided
    );
}

#[tokio::test]
async fn a_question_answered_elsewhere_releases_the_view() {
    let scene = Scene {
        waiting: false,
        end_after: Some(Duration::from_millis(1_800)),
        ..Scene::new(question(), Vec::new())
    };
    let ran = scene.play().await;
    assert_eq!(ran.result, Ok(0));
    assert!(ran.decided.is_empty(), "{:?}", ran.decided);
    let released = ran.err.find("no longer waits").expect("never released");
    assert!(ran.err[released..].contains("running"), "{:?}", ran.err);
}

#[tokio::test]
async fn an_empty_line_or_a_closed_input_leaves_the_question_in_the_inbox() {
    for key in [Key::Type(""), Key::Close] {
        let scene = Scene {
            end_after: Some(Duration::from_millis(600)),
            ..Scene::new(question(), vec![key, Key::Type("late")])
        };
        let ran = scene.play().await;
        assert_eq!(ran.result, Ok(0));
        assert!(ran.decided.is_empty(), "{:?}", ran.decided);
        assert!(ran.err.contains("it waits in the inbox"), "{:?}", ran.err);
    }
}

#[tokio::test]
async fn without_answers_the_question_only_shows_its_command() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (sender, mut decided) = mpsc::unbounded_channel();
    let end = Some(Duration::from_millis(300));
    let server = tokio::spawn(asking(listener, question(), sender, true, end));
    let (result, _, err) = grusmi(&["run", "notes"], &socket, false).await;
    server.abort();
    assert_eq!(result, Ok(0));
    assert!(err.contains("grusmi inbox answer question-1-"), "{err}");
    assert!(!err.contains("(notes) asks"), "{err}");
    assert!(decided.try_recv().is_err());
}

#[tokio::test]
async fn the_last_frame_is_whole() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let end = summary(JobStatus::Done, &[]);
    let _server = fake(&socket, move |request| match &request.call {
        Call::Attach { job } => (0..12)
            .map(|line| {
                JobEvent::InstructionStarted {
                    job: *job,
                    line,
                    pid: Pid(u64::from(line)),
                    text: format!("Step {line}"),
                    item: None,
                }
                .to_line()
            })
            .chain([Response::result(request.id, json!(end)).to_line()])
            .collect(),
        _ => daemon(ProgramState::Approved, summary(JobStatus::Done, &[]))(request),
    });
    let display = Display {
        stderr: true,
        size: Size {
            width: 80,
            height: 6,
        },
        ..Display::default()
    };
    let (result, _, err) = on_screen(&["run", "notes"], &socket, false, display).await;
    assert_eq!(result, Ok(0));
    let frames: Vec<&str> = err.split("\x1b[J").collect();
    let (last, live) = frames.split_last().unwrap();
    assert!(
        live.iter().all(|frame| frame.lines().count() <= 6),
        "{err:?}"
    );
    assert!(live.iter().any(|frame| frame.contains("more lines")));
    for line in 0..12 {
        assert!(last.contains(&format!("Step {line}")), "{last}");
    }
}

#[tokio::test]
async fn a_public_answer_is_marked_from_the_terminal() {
    for (mark, public) in [("y", true), ("n", false), ("", false)] {
        let keys = vec![Key::Type("notes.txt"), Key::Type(mark)];
        let ran = Scene::new(question(), keys).play().await;
        assert_eq!(ran.result, Ok(0));
        assert_eq!(
            ran.decided,
            [Call::Reply {
                job: JobId(1),
                text: "notes.txt".to_owned(),
                question: Some("Which file?".to_owned()),
                pid: Some(Pid(2)),
                public,
            }],
            "{mark:?}"
        );
        assert!(ran.err.contains("is it public? [y/N"), "{:?}", ran.err);
    }
}

#[tokio::test]
async fn an_answer_whose_level_never_came_stays_in_the_inbox() {
    let scene = Scene {
        end_after: Some(Duration::from_millis(600)),
        ..Scene::new(question(), vec![Key::Type("notes.txt"), Key::Close])
    };
    let ran = scene.play().await;
    assert_eq!(ran.result, Ok(0));
    assert!(ran.decided.is_empty(), "{:?}", ran.decided);
    assert!(ran.err.contains("it waits in the inbox"), "{:?}", ran.err);
}
