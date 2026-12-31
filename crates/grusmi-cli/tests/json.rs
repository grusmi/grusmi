use std::io;
use std::path::Path;

use clap::Parser;
use grusmi_abi::JobId;
use grusmi_abi::control::{
    Call, JobEvent, JobStatus, JobSummary, Launched, NoteRow, PsResult, Request, Response,
};
use grusmi_abi::registry::RegistryView;
use grusmi_cli::{Cli, Context, execute};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

fn summary() -> JobSummary {
    JobSummary {
        job: JobId(2),
        status: JobStatus::Done,
        failure: None,
        dir: "/state/jobs/2".to_owned(),
        value: None,
        output: Some("done".to_owned()),
        denied: Vec::new(),
        blocked: Vec::new(),
        confidential_failure: false,
    }
}

fn note() -> NoteRow {
    NoteRow {
        id: "4-0".to_owned(),
        job: JobId(4),
        pid: grusmi_abi::Pid(0),
        text: "advice".to_owned(),
        program: "keeper".to_owned(),
        owner: Some(1000),
        replaces: None,
    }
}

fn answer(request: &Request) -> Vec<String> {
    let result = |value: Value| vec![Response::result(request.id, value).to_line()];
    match &request.call {
        Call::Ps => result(json!(PsResult::default())),
        Call::Trace { job } => result(json!([
            grusmi_abi::LogLine::Trace {
                ts: grusmi_abi::Ts(1),
                event: grusmi_abi::TraceEvent::InstructionStarted {
                    job: *job,
                    line: 4,
                    pid: grusmi_abi::Pid(0),
                    text: "Read".to_owned(),
                    item: None,
                },
            },
            grusmi_abi::LogLine::Trace {
                ts: grusmi_abi::Ts(1),
                event: grusmi_abi::TraceEvent::ScopeDenied {
                    pid: grusmi_abi::Pid(0),
                    op: "fs.write".to_owned(),
                    target: "note.txt".to_owned(),
                    confidentiality: grusmi_abi::Confidentiality::Public,
                },
            },
        ])),
        Call::Attach { job } => vec![
            JobEvent::ToolStarted {
                job: *job,
                tool: "fs.read".to_owned(),
            }
            .to_line(),
            Response::result(request.id, json!(summary())).to_line(),
        ],
        Call::Inbox | Call::Schedules => result(json!([])),
        Call::Notes => result(json!([note()])),
        Call::Note { .. } => result(json!(note())),
        Call::Registry => result(json!(RegistryView::default())),
        Call::RunProgram { name, .. } => result(json!(Launched {
            job: JobId(2),
            program: name.clone(),
            digest: "abc".to_owned(),
        })),
        _ => result(json!({})),
    }
}

async fn json_lines(args: &[&str]) -> Vec<Value> {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let request = Request::parse(&line).unwrap();
            for reply in answer(&request) {
                writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
        }
    });
    let out = run(args, &socket).await;
    server.abort();
    out.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

async fn run(args: &[&str], socket: &Path) -> String {
    let cli =
        Cli::try_parse_from(["grusmi", "--json"].into_iter().chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    let mut input = io::empty();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.to_path_buf(),
        json: cli.json,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut input,
    };
    let result = execute(cli.command, context, &mut out, &mut io::sink()).await;
    assert!(result.is_ok(), "{args:?}: {result:?}");
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn every_json_output_carries_schema_one() {
    let cases: Vec<Vec<&str>> = vec![
        vec!["job", "list"],
        vec!["job", "trace", "2"],
        vec!["job", "output", "2"],
        vec!["job", "kill", "2"],
        vec!["job", "watch", "2"],
        vec!["run", "notes"],
        vec!["run", "notes", "--detach"],
        vec!["memory", "list"],
        vec!["memory", "show", "4-0"],
        vec!["inbox"],
        vec!["node", "list"],
        vec!["driver", "list"],
        vec!["schedule", "list"],
    ];
    for args in cases {
        let lines = json_lines(&args).await;
        assert!(!lines.is_empty(), "{args:?}");
        for line in &lines {
            assert!(line.is_object(), "{args:?}: {line}");
            assert_eq!(line["schema"], json!(1), "{args:?}: {line}");
        }
    }
}

#[tokio::test]
async fn job_watch_json_ends_with_the_summary_and_its_code() {
    let lines = json_lines(&["job", "watch", "2"]).await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["event"], json!("tool_started"));
    assert_eq!(lines[1]["summary"]["job"], json!(2));
    assert_eq!(lines[1]["code"], Value::Null);
}

#[tokio::test]
async fn run_json_is_one_object_per_line_ending_with_the_summary() {
    let lines = json_lines(&["run", "notes"]).await;
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0]["event"], json!("launched"));
    assert_eq!(lines[0]["job"], json!(2));
    assert_eq!(lines[0]["program"], json!("notes"));
    assert_eq!(lines[1]["event"], json!("tool_started"));
    assert_eq!(lines[2]["summary"]["output"], json!("done"));
    assert_eq!(lines[2]["code"], Value::Null);
    assert!(lines.iter().all(|line| line["schema"] == json!(1)));
}

#[tokio::test]
async fn job_trace_json_prints_one_entry_per_line_with_schema_one() {
    let lines = json_lines(&["job", "trace", "2"]).await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["entry"], json!("instruction"));
    assert_eq!(lines[0]["line"], json!(4));
    assert_eq!(lines[1]["entry"], json!("denied"));
    assert_eq!(lines[1]["line"], json!(4));
    for line in &lines {
        assert_eq!(line["schema"], json!(1));
        assert_eq!(line["job"], json!(2));
    }
}
