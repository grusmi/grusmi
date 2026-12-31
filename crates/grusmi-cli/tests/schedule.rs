use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use clap::Parser;
use grusmi_abi::JobId;
use grusmi_abi::control::{Call, INVALID_INPUT, NOT_FOUND, Request, Response, RpcError};
use grusmi_abi::schedule::{RunState, ScheduleAdded, ScheduleRow, ScheduleRun};
use grusmi_cli::doctor::{Health, schedules};
use grusmi_cli::{Cli, Context, ErrorCode, Failure, check_local, execute};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

fn run(day: u32, state: RunState, job: Option<u64>, reason: Option<&str>) -> ScheduleRun {
    ScheduleRun {
        due_ms: 0,
        due: format!("2026-12-{day}T06:00:00-05:00"),
        state,
        job: job.map(JobId),
        reason: reason.map(str::to_owned),
    }
}

fn rain() -> ScheduleRow {
    ScheduleRow {
        name: "rain".to_owned(),
        program: "rain-alert".to_owned(),
        every: "day 06:00".to_owned(),
        zone: "America/Lima".to_owned(),
        inputs: vec!["city".to_owned(), "unit".to_owned()],
        paused: None,
        next_ms: Some(0),
        next: Some("2026-12-30T06:00:00-05:00".to_owned()),
        runs: vec![
            run(27, RunState::Done, Some(3), None),
            run(28, RunState::Failed, Some(4), None),
            run(29, RunState::Skipped, None, Some("job 4 had not ended")),
        ],
    }
}

fn paused() -> ScheduleRow {
    ScheduleRow {
        name: "sums".to_owned(),
        program: "sums".to_owned(),
        every: "15 minutes".to_owned(),
        zone: "UTC".to_owned(),
        paused: Some("program `sums` is not installed".to_owned()),
        ..ScheduleRow::default()
    }
}

fn answer(request: &Request) -> Response {
    let known = |name: &String, value: Value| {
        if name == "rain" {
            return Response::result(request.id, value);
        }
        let error = RpcError::new(NOT_FOUND, format!("there is no schedule `{name}`"));
        Response::error(json!(request.id), error)
    };
    match &request.call {
        Call::ScheduleAdd { every, .. } if every == "never" => Response::error(
            json!(request.id),
            RpcError::new(INVALID_INPUT, "`never` does not say when to run"),
        ),
        Call::ScheduleAdd { .. } => {
            let added = ScheduleAdded {
                schedule: ScheduleRow {
                    runs: Vec::new(),
                    ..rain()
                },
                notes: vec!["it does not run in February".to_owned()],
            };
            Response::result(request.id, json!(added))
        }
        Call::Schedules => Response::result(request.id, json!([rain(), paused()])),
        Call::SchedulePause { name } => {
            let stopped = ScheduleRow {
                paused: Some("an operator paused it".to_owned()),
                next_ms: None,
                next: None,
                ..rain()
            };
            known(name, json!(stopped))
        }
        Call::ScheduleResume { name } => known(name, json!(rain())),
        Call::ScheduleRemove { name } => known(name, json!({})),
        other => panic!("unexpected call {other:?}"),
    }
}

fn serve(socket: &Path) -> JoinHandle<Vec<Call>> {
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let request = Request::parse(&line).unwrap();
            let reply = format!("{}\n", answer(&request).to_line());
            writer.write_all(reply.as_bytes()).await.unwrap();
            seen.push(request.call);
        }
        seen
    })
}

async fn grusmi(args: &[&str]) -> (Result<u8, Failure>, String, Vec<Call>) {
    grusmi_reading(args, "").await
}

async fn grusmi_reading(args: &[&str], input: &str) -> (Result<u8, Failure>, String, Vec<Call>) {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let server = serve(&socket);
    let cli = Cli::try_parse_from(["grusmi"].iter().chain(args)).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: socket.clone(),
        json: cli.json,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut io::Cursor::new(input.to_owned()),
    };
    let result = execute(cli.command, context, &mut out, &mut io::sink()).await;
    let calls = server.await.unwrap();
    (result, String::from_utf8(out).unwrap(), calls)
}

async fn text(args: &[&str]) -> String {
    let (result, out, _) = grusmi(args).await;
    assert_eq!(result, Ok(0), "{args:?}");
    out
}

async fn value(args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.push("--json");
    let value: Value = serde_json::from_str(&text(&args).await).unwrap();
    assert_eq!(value["schema"], json!(1));
    value
}

#[tokio::test]
async fn a_schedule_is_created_with_its_inputs_name_and_zone() {
    let (result, out, calls) = grusmi(&[
        "program",
        "schedule",
        "rain-alert",
        "--every",
        "day 06:00",
        "--name",
        "rain",
        "--zone",
        "America/Lima",
        "--input",
        "city=lima",
        "--input",
        "unit=mm",
    ])
    .await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        calls,
        [Call::ScheduleAdd {
            program: "rain-alert".to_owned(),
            every: "day 06:00".to_owned(),
            name: Some("rain".to_owned()),
            zone: Some("America/Lima".to_owned()),
            arguments: BTreeMap::from([
                ("city".to_owned(), "lima".to_owned()),
                ("unit".to_owned(), "mm".to_owned()),
            ]),
        }]
    );
    assert_eq!(
        out,
        "schedule rain created: rain-alert, every day 06:00 (America/Lima)\n\
         next run 2026-12-30 06:00\n\
         note: it does not run in February\n\
         next: grusmi schedule show rain\n"
    );
}

#[tokio::test]
async fn only_the_program_and_when_are_needed() {
    let args = ["program", "schedule", "rain-alert", "--every", "1 hour"];
    let (result, _, calls) = grusmi(&args).await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        calls,
        [Call::ScheduleAdd {
            program: "rain-alert".to_owned(),
            every: "1 hour".to_owned(),
            name: None,
            zone: None,
            arguments: BTreeMap::new(),
        }]
    );
    assert!(Cli::try_parse_from(["grusmi", "program", "schedule", "rain-alert"]).is_err());
    let args = ["program", "schedule", "rain-alert", "--every", "never"];
    let failure = grusmi(&args).await.0.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
}

#[tokio::test]
async fn an_input_is_read_from_a_file_or_from_the_standard_input() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("city.txt");
    fs::write(&file, "la paz\r\n").unwrap();
    let from_file = format!("city={}", file.display());
    let args = [
        "program",
        "schedule",
        "rain-alert",
        "--every",
        "1 hour",
        "--input",
        "unit=mm",
        "--input-file",
        &from_file,
        "--input-file",
        "key=-",
    ];
    let (result, out, calls) = grusmi_reading(&args, "two\nlines\n\n").await;
    assert_eq!(result, Ok(0));
    let [Call::ScheduleAdd { arguments, .. }] = &calls[..] else {
        panic!("{calls:?}")
    };
    let given: Vec<(&str, &str)> = arguments
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        given,
        [("city", "la paz"), ("key", "two\nlines\n"), ("unit", "mm")]
    );
    assert!(!out.contains("la paz"), "{out}");
}

#[test]
fn an_input_file_is_checked_before_looking_for_the_daemon() {
    for (args, says) in [
        (&["--input-file", "city"][..], "--input-file"),
        (
            &["--input", "a=1", "--input-file", "a=-"],
            "`a` is given twice",
        ),
        (
            &["--input-file", "a=-", "--input-file", "b=-"],
            "only one input",
        ),
    ] {
        let first = ["grusmi", "program", "schedule", "p", "--every", "1 hour"];
        let cli = Cli::try_parse_from(first.iter().chain(args)).unwrap();
        let failure = check_local(&cli.command, false, false).unwrap_err();
        assert_eq!(failure.code, ErrorCode::Usage);
        assert!(failure.message.contains(says), "{}", failure.message);
    }
}

#[test]
fn an_input_without_a_value_is_refused_before_looking_for_the_daemon() {
    let cli = Cli::try_parse_from([
        "grusmi", "program", "schedule", "p", "--every", "1 hour", "--input", "city",
    ])
    .unwrap();
    let failure = check_local(&cli.command, false, false).unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
}

#[tokio::test]
async fn the_list_shows_what_comes_next_and_how_the_last_run_ended() {
    assert_eq!(
        text(&["schedule", "list"]).await,
        "NAME  PROGRAM     EVERY       ZONE          NEXT              LAST\n\
         rain  rain-alert  day 06:00   America/Lima  2026-12-30 06:00  2026-12-29 06:00 skipped\n\
         sums  sums        15 minutes  UTC           paused            -\n\
         sums: program `sums` is not installed\n"
    );
}

#[tokio::test]
async fn show_tells_every_run_from_the_newest_and_never_a_value() {
    assert_eq!(
        text(&["schedule", "show", "rain"]).await,
        "schedule rain: rain-alert, every day 06:00 (America/Lima)\n\
         next run 2026-12-30 06:00\n\
         saved inputs, not shown: city, unit\n\
         DUE               STATE    JOB  REASON\n\
         2026-12-29 06:00  skipped  -    job 4 had not ended\n\
         2026-12-28 06:00  failed   4    -\n\
         2026-12-27 06:00  done     3    -\n\
         next: grusmi job trace 4\n"
    );
    assert_eq!(
        text(&["schedule", "show", "sums"]).await,
        "schedule sums: sums, every 15 minutes (UTC)\n\
         paused: program `sums` is not installed\n\
         no runs yet\n\
         next: grusmi schedule resume sums\n"
    );
    let failure = grusmi(&["schedule", "show", "gone"]).await.0.unwrap_err();
    assert_eq!(failure.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn pause_resume_and_remove_name_the_schedule() {
    let named = || "rain".to_owned();
    for (command, call, says) in [
        (
            "pause",
            Call::SchedulePause { name: named() },
            "schedule rain paused\nnext: grusmi schedule resume rain\n",
        ),
        (
            "resume",
            Call::ScheduleResume { name: named() },
            "schedule rain resumed\nnext run 2026-12-30 06:00\n",
        ),
        (
            "remove",
            Call::ScheduleRemove { name: named() },
            "schedule rain removed\n",
        ),
    ] {
        let (result, out, calls) = grusmi(&["schedule", command, "rain"]).await;
        assert_eq!(result, Ok(0));
        assert_eq!(calls, [call]);
        assert_eq!(out, says);
        let failure = grusmi(&["schedule", command, "gone"]).await.0.unwrap_err();
        assert_eq!(failure.code, ErrorCode::NotFound);
    }
}

#[tokio::test]
async fn every_command_has_a_stable_json() {
    let added = value(&["program", "schedule", "rain-alert", "--every", "day 06:00"]).await;
    assert_eq!(added["schedule"]["name"], json!("rain"));
    assert_eq!(added["notes"], json!(["it does not run in February"]));
    let list = value(&["schedule", "list"]).await;
    assert_eq!(list["schedules"], json!([rain(), paused()]));
    for command in ["show", "resume"] {
        let shown = value(&["schedule", command, "rain"]).await;
        assert_eq!(shown["schedule"], json!(rain()), "{command}");
    }
    let stopped = value(&["schedule", "pause", "rain"]).await;
    assert_eq!(
        stopped["schedule"]["paused"],
        json!("an operator paused it")
    );
    let removed = value(&["schedule", "remove", "rain"]).await;
    assert_eq!(
        removed["removed"],
        json!({ "kind": "schedule", "name": "rain" })
    );
}

#[test]
fn doctor_warns_about_a_paused_schedule_and_a_failed_last_run() {
    let unreadable = ScheduleRow {
        name: "torn".to_owned(),
        paused: Some("`torn.json` is not a schedule".to_owned()),
        ..ScheduleRow::default()
    };
    let unsaved = ScheduleRow {
        name: "full".to_owned(),
        runs: vec![run(29, RunState::Failed, None, Some("cannot write"))],
        ..rain()
    };
    let checks = schedules(&[rain(), paused(), unreadable, unsaved]);
    let seen: Vec<(&str, &str, &str)> = checks
        .iter()
        .map(|check| {
            assert_eq!(check.status, Health::Warn);
            let fix = check.fix.as_deref().unwrap_or_default();
            (check.name.as_str(), check.detail.as_str(), fix)
        })
        .collect();
    assert_eq!(
        seen,
        [
            (
                "schedule rain",
                "its run of 2026-12-28 06:00 failed",
                "grusmi job trace 4"
            ),
            (
                "schedule sums",
                "paused: program `sums` is not installed",
                "correct the cause, then grusmi schedule resume sums"
            ),
            (
                "schedule torn",
                "paused: `torn.json` is not a schedule",
                "grusmi schedule remove torn, then create it again"
            ),
            (
                "schedule full",
                "its run of 2026-12-29 06:00 failed: cannot write",
                "grusmi schedule show full"
            ),
        ]
    );
}

#[test]
fn doctor_says_little_when_the_schedules_are_in_order() {
    assert!(schedules(&[]).is_empty());
    let healthy = ScheduleRow {
        runs: vec![run(29, RunState::Done, Some(5), None)],
        ..rain()
    };
    let checks = schedules(&[healthy]);
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].status, Health::Ok);
    assert_eq!(checks[0].name, "schedules");
}
