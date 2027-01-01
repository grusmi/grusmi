use std::io;
use std::path::Path;

use clap::Parser;
use grusmi_abi::control::{
    Client, Installed, JobRow, JobStatus, JobSummary, NoteRow, ProcessRow, ProgramRow,
    ProgramState, PsResult, Request, Response,
};
use grusmi_abi::device::OpClass;
use grusmi_abi::review::{
    Action, AgentTerms, CommandTerms, CopyTerms, DataFlow, ModelStep, Repeated, Resource, Review,
    Sending, Through, Total,
};
use grusmi_abi::unvisited::{Unvisited, Way};
use grusmi_abi::wording::{Foreign, Written};
use grusmi_abi::{Block, BlockCause, JobBlock, JobId, NodeIdentity, Pid, misleads_a_terminal};
use grusmi_cli::{Cli, Context, Display, ErrorCode, Failure, execute, print_json};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

const HOSTILE: &str =
    "a\x1b]52;c;cHduZWQ=\x07\u{9b}2J\r\tb\nc\x7f\u{202e}d\u{200b}\u{2028}e\u{e0041}";
const ON_SCREEN: &str = "a ]52;c;cHduZWQ=  2J \tb\nc  d  e ";

fn clean(text: &str) -> bool {
    !text
        .chars()
        .any(|c| misleads_a_terminal(c) && c != '\n' && c != '\t')
}

fn summary(status: JobStatus) -> JobSummary {
    JobSummary {
        job: JobId(1),
        status,
        failure: Some(HOSTILE.to_owned()),
        dir: "/state/jobs/1".to_owned(),
        value: None,
        output: Some(HOSTILE.to_owned()),
        denied: vec![format!("fs.write {HOSTILE}")],
        blocked: vec![JobBlock {
            block: Block {
                op: "fs.write".to_owned(),
                target: HOSTILE.to_owned(),
                cause: BlockCause::Scope,
            },
            confidentiality: grusmi_abi::Confidentiality::Confidential,
        }],
        confidential_failure: false,
    }
}

fn row() -> JobRow {
    JobRow {
        job: JobId(1),
        title: HOSTILE.to_owned(),
        state: "waiting".to_owned(),
        core: None,
        tokens: 0,
        age_ms: 0,
        question: Some(HOSTILE.to_owned()),
        budget: None,
        warned: false,
        calls: 0,
        cost_micros: 0,
        stalled: false,
        faults: 0,
        turns: 0,
    }
}

fn ps() -> PsResult {
    PsResult {
        jobs: vec![row()],
        processes: vec![ProcessRow {
            pid: Pid(1),
            ppid: None,
            job: JobId(1),
            kind: "process".to_owned(),
            state: "ready".to_owned(),
            tokens: 0,
            program: Some(HOSTILE.to_owned()),
        }],
        ..PsResult::default()
    }
}

fn note() -> NoteRow {
    NoteRow {
        id: "0-0".to_owned(),
        job: JobId(1),
        pid: Pid(1),
        text: HOSTILE.to_owned(),
        program: "keeper".to_owned(),
        owner: Some(1000),
        replaces: None,
    }
}

async fn grusmi(args: &[&str], answer: Value, terminal: bool) -> (String, String) {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let request = Request::parse(&line).unwrap();
            let reply = Response::result(request.id, answer.clone()).to_line();
            writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let printed = printed(args, &socket, terminal).await;
    server.abort();
    printed
}

async fn printed(args: &[&str], socket: &Path, terminal: bool) -> (String, String) {
    let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.to_path_buf(),
        json: cli.json,
        terminal: false,
        display: Display {
            terminal,
            ..Display::default()
        },
        input: &mut io::empty(),
    };
    execute(cli.command, context, &mut out, &mut err)
        .await
        .unwrap();
    (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[tokio::test]
async fn the_output_of_a_job_is_clean_on_a_terminal_and_exact_when_redirected() {
    let args = ["job", "output", "0"];
    let (out, _) = grusmi(&args, json!(summary(JobStatus::Done)), true).await;
    assert_eq!(out, format!("{ON_SCREEN}\n"));
    let (out, _) = grusmi(&args, json!(summary(JobStatus::Done)), false).await;
    assert_eq!(out, format!("{HOSTILE}\n"));
}

#[tokio::test]
async fn a_note_is_clean_on_a_terminal_and_exact_when_redirected() {
    let args = ["memory", "show", "0-0"];
    let (out, _) = grusmi(&args, json!(note()), true).await;
    assert!(out.ends_with(&format!("\n{ON_SCREEN}\n")), "{out:?}");
    let (out, _) = grusmi(&args, json!(note()), false).await;
    assert!(out.ends_with(&format!("\n{HOSTILE}\n")), "{out:?}");
}

#[tokio::test]
async fn what_a_model_wrote_never_adds_controls_or_lines_to_a_report() {
    let failed = json!(summary(JobStatus::Failed));
    let (_, err) = grusmi(&["job", "output", "0"], failed, false).await;
    assert!(clean(&err), "{err:?}");
    assert_eq!(err.lines().count(), 4, "{err}");
    let (out, _) = grusmi(&["ps"], json!(ps()), false).await;
    assert!(clean(&out), "{out:?}");
    assert_eq!(out.lines().count(), 6, "{out}");
    let (out, _) = grusmi(&["memory", "list"], json!([note()]), false).await;
    assert!(clean(&out), "{out:?}");
}

fn hostile_permission() -> grusmi_abi::Permission {
    grusmi_abi::Permission {
        can: HOSTILE.to_owned(),
        lines: vec![4],
        repeats: Vec::new(),
    }
}

#[tokio::test]
async fn what_an_installer_wrote_never_adds_controls_or_lines_to_an_approval() {
    let row = ProgramRow {
        name: "notes".to_owned(),
        goal: None,
        inputs: Vec::new(),
        digest: "d".repeat(64),
        can: vec![HOSTILE.to_owned()],
        permissions: vec![hostile_permission()],
        allowed: vec![Client {
            uid: 1,
            exe: Some(HOSTILE.to_owned()),
        }],
        readers: Vec::new(),
        state: ProgramState::Approved,
        problem: None,
        review: None,
        pauses: Vec::new(),
    };
    let (out, _) = grusmi(&["program", "list"], json!([row]), false).await;
    assert!(clean(&out), "{out:?}");
    assert_eq!(out.lines().count(), 2, "{out}");
    let (out, _) = grusmi(&["program", "show", "notes"], json!([row]), false).await;
    assert!(clean(&out), "{out:?}");
    assert_eq!(out.lines().count(), 5, "{out}");
    let view = grusmi_cli::program_approval_view(
        &Installed {
            name: "notes".to_owned(),
            digest: "d".repeat(64),
            can: vec![HOSTILE.to_owned()],
            permissions: vec![hostile_permission()],
            state: ProgramState::Pending,
            request: None,
            previous_can: None,
            pending_digest: None,
            unoffered: Vec::new(),
            review: None,
            previous_review: None,
            pauses: Vec::new(),
        },
        None,
    );
    assert!(clean(&view), "{view:?}");
    assert_eq!(view.lines().count(), 4, "{view}");
}

#[test]
fn a_failure_never_prints_control_characters() {
    let text = Failure::new(ErrorCode::Daemon, HOSTILE)
        .with_hint(HOSTILE)
        .to_text();
    assert!(clean(&text), "{text:?}");
}

#[test]
fn json_escapes_every_control_character_and_keeps_the_value() {
    let mut out = Vec::new();
    let value = json!({ "text": HOSTILE });
    print_json(&mut out, value.as_object().unwrap().clone()).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(clean(&text), "{text:?}");
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["text"], json!(HOSTILE));
}

#[test]
fn what_a_program_would_send_never_adds_controls_or_lines_to_an_approval() {
    let hostile = || vec![HOSTILE.to_owned()];
    let review = Review {
        text: vec![Written::new(
            5,
            HOSTILE.to_owned(),
            Some(HOSTILE.to_owned()),
        )],
        by_others: vec![Foreign {
            file: HOSTILE.to_owned(),
            after: 0,
            gets: hostile(),
            gives: Some(HOSTILE.to_owned()),
            lines: vec![Written::new(
                4,
                HOSTILE.to_owned(),
                Some(HOSTILE.to_owned()),
            )],
            allows: hostile(),
        }],
        places: [(4, HOSTILE.to_owned())].into(),
        unvisited: vec![Unvisited {
            line: 4,
            place: HOSTILE.to_owned(),
            by_an_agent: false,
            ways: vec![Way {
                node: HOSTILE.to_owned(),
                write: HOSTILE.to_owned(),
            }],
        }],
        public_inputs: hostile(),
        actions: vec![Action {
            class: Some(OpClass::Emit),
            can: HOSTILE.to_owned(),
            destinations: hostile(),
            lines: vec![4],
        }],
        flows: vec![DataFlow {
            source: HOSTILE.to_owned(),
            destination: HOSTILE.to_owned(),
            confidential: true,
            untrusted: true,
            shares: hostile(),
            lines: vec![4],
        }],
        unused_shares: hostile(),
        models: vec![ModelStep {
            line: 5,
            tools: hostile(),
            can_send: true,
            agent: Some(AgentTerms {
                resources: vec![Resource {
                    place: HOSTILE.to_owned(),
                    modes: hostile(),
                    destinations: hostile(),
                }],
                limits: grusmi_abi::exe::Limits {
                    messages: std::num::NonZeroU32::new(1),
                    ..Default::default()
                },
                sends_to: hostile(),
            }),
        }],
        nodes: vec![Through {
            node: HOSTILE.to_owned(),
            identity: NodeIdentity {
                driver: HOSTILE.to_owned(),
                settings: [(HOSTILE.to_owned(), HOSTILE.to_owned())].into(),
                secrets: [HOSTILE.to_owned()].into(),
                server_box: None,
                signed_in: None,
                ops: [].into(),
            },
            sends: true,
        }],
        copies: vec![CopyTerms {
            name: HOSTILE.to_owned(),
            folder: HOSTILE.to_owned(),
            node: HOSTILE.to_owned(),
            lines: vec![4],
        }],
        commands: vec![CommandTerms {
            op: HOSTILE.to_owned(),
            terms: HOSTILE.to_owned(),
            free: true,
        }],
        sending: vec![Sending {
            line: 5,
            to: hostile(),
            most: std::num::NonZeroU32::MIN,
        }],
        totals: vec![Total {
            to: HOSTILE.to_owned(),
            most: std::num::NonZeroU64::MIN,
        }],
        repeats: vec![Repeated {
            line: 4,
            what: HOSTILE.to_owned(),
        }],
    };
    let view = grusmi_cli::program_approval_view(
        &Installed {
            name: "notes".to_owned(),
            digest: "d".repeat(64),
            can: hostile(),
            permissions: vec![hostile_permission()],
            state: ProgramState::Pending,
            request: None,
            previous_can: Some(Vec::new()),
            pending_digest: None,
            unoffered: Vec::new(),
            review: Some(review),
            previous_review: Some(Review::default()),
            pauses: Vec::new(),
        },
        None,
    );
    assert!(clean(&view), "{view:?}");
    assert_eq!(view.lines().count(), 45, "{view}");
}
