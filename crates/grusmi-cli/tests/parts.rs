use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Parser;
use grusmi_abi::control::{
    Call, Installed, JobEvent, PlacedEvent, ProgramState, Request, Response, ServerLine,
};
use grusmi_abi::review::{Review, review};
use grusmi_abi::{Executable, JobId, JobSpec, LineTable, LogLine, Pid, TraceEvent, Ts};
use grusmi_cli::{
    Cli, Context, Display, Environment, JobView, execute, program_approval_view, rich_lines, story,
    story_lines,
};
use grusmi_devices::prefixed_files_manifest;
use grusmi_lang::{Phrases, compile};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

const CUSTOMERS: &str = "Program customers\nInput file: a file name\nAllow ana/polite-reply to sys_tell\n\nRead inbox/{file}, into message\nClassify {message}, using ./classify, into kind\nWrite a polite reply to {message}, using ana/polite-reply, into answer\nSave {answer} to replies/{file}\nReturn kind\n";
const CLASSIFY: &str = "To classify {message}\nInput message: a message from a customer\n\nDecide what {message} is: order, question or complaint, into kind\nReturn kind\n";
const POLITE: &str = "To write a polite reply to {message}\nInput message: a message from a customer\n\nWrite a short and polite reply to {message}, into draft\nIf draft is empty:\n  Tell the operator \"nothing\"\nRewrite {draft} without promises of dates, prices or refunds, into answer\nReturn answer\n";

fn parts(polite: &str) -> BTreeMap<String, String> {
    [("classify", CLASSIFY), ("ana/polite-reply", polite)]
        .map(|(name, text)| (name.to_owned(), text.to_owned()))
        .into()
}

fn compiled(polite: &str) -> Executable {
    let ops = prefixed_files_manifest("fs", true).ops;
    let phrases = Phrases::new(&ops).unwrap().with_parts(parts(polite));
    compile(CUSTOMERS, &phrases).unwrap()
}

fn reviewed(polite: &str) -> Review {
    let ops = prefixed_files_manifest("fs", true).ops;
    review(&compiled(polite), &|name| {
        ops.iter().find(|op| op.name == name)
    })
}

fn asked(polite: &str, before: Option<&str>) -> Installed {
    let executable = compiled(polite);
    Installed {
        name: "customers".to_owned(),
        digest: "d".repeat(64),
        can: executable.can_text(),
        permissions: executable.permissions(),
        state: ProgramState::Pending,
        request: None,
        previous_can: before.map(|_| Vec::new()),
        pending_digest: None,
        unoffered: Vec::new(),
        review: Some(reviewed(polite)),
        previous_review: before.map(reviewed),
        pauses: Vec::new(),
    }
}

#[test]
fn an_approval_names_the_file_of_every_line_and_shows_what_others_wrote() {
    let view = program_approval_view(&asked(POLITE, None), None);
    assert_eq!(
        view.lines().collect::<Vec<_>>(),
        [
            "instructions:",
            "|                     Input file: a file name, as a file name",
            "| customers:5         Read inbox/{file}, into message",
            "| classify:4          Decide what {message} is: order, question or complaint, into kind",
            "| ana/polite-reply:4  Write a short and polite reply to {message}, into draft",
            "| ana/polite-reply:5  If draft is empty:",
            "| ana/polite-reply:6    Tell the operator \"nothing\"",
            "| ana/polite-reply:7  Rewrite {draft} without promises of dates, prices or refunds, into answer",
            "| customers:8         Save {answer} to replies/{file}",
            "| customers:9         Return kind",
            "written by others:",
            "  by ana/polite-reply: gets {message}, gives {answer}",
            "| ana/polite-reply:4  Write a short and polite reply to {message}, into draft",
            "| ana/polite-reply:5  If draft is empty:",
            "| ana/polite-reply:6    Tell the operator \"nothing\"",
            "| ana/polite-reply:7  Rewrite {draft} without promises of dates, prices or refunds, into answer",
            "",
            "program customers (pending approval)",
            "  digest: dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
            "  does:",
            "    observe  fs.read in inbox/     customers:5",
            "    change   fs.write in replies/  customers:8",
            "    kernel   sys_tell              ana/polite-reply:6",
            "  data that leaves: none",
            "  models:",
            "    at classify:4          only thinks",
            "    at ana/polite-reply:4  only thinks",
            "    at ana/polite-reply:7  only thinks",
            "  allowed to parts by others:",
            "    Allow ana/polite-reply to sys_tell",
        ]
    );
}

#[test]
fn a_new_version_says_the_file_of_each_instruction_that_changed() {
    let warmer = POLITE.replace(
        "without promises of dates, prices or refunds",
        "in a warmer tone",
    );
    let view = program_approval_view(&asked(&warmer, Some(POLITE)), None);
    let changes: Vec<&str> = view
        .lines()
        .skip_while(|line| *line != "instructions that changed:")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .collect();
    assert_eq!(
        changes,
        [
            "| - ana/polite-reply:7  Rewrite {draft} without promises of dates, prices or refunds, into answer",
            "| + ana/polite-reply:7  Rewrite {draft} in a warmer tone, into answer",
        ]
    );
}

#[test]
fn the_same_text_written_by_someone_else_is_a_change() {
    let ops = prefixed_files_manifest("fs", true).ops;
    let of = |path: &str| {
        let name = path.trim_start_matches("./");
        let source = format!("Program p\n\nThink hard, using {path}, into it\nReturn it\n");
        let part = "To think hard\n\nWrite a poem, into poem\nReturn poem\n";
        let parts = [(name.to_owned(), part.to_owned())].into();
        let phrases = Phrases::new(&ops).unwrap().with_parts(parts);
        review(&compile(&source, &phrases).unwrap(), &|_| None)
    };
    assert_eq!(
        of("ana/think").reworded_since(&of("./think")),
        [
            "- think:3: Write a poem, into it",
            "+ ana/think:3: Write a poem, into it",
        ]
    );
    assert!(of("./think").reworded_since(&of("./other")).is_empty());
}

#[test]
fn json_has_the_place_of_every_line() {
    let review = json!(reviewed(POLITE));
    assert_eq!(review["places"]["13"], json!("classify:4"));
    assert_eq!(review["places"]["5"], json!("customers:5"));
    assert_eq!(review["by_others"][0]["file"], json!("ana/polite-reply"));
    assert_eq!(
        review["by_others"][0]["lines"][0]["place"],
        json!("ana/polite-reply:4")
    );
}

fn started(line: u32) -> JobEvent {
    JobEvent::InstructionStarted {
        job: JobId(1),
        line,
        pid: Pid(u64::from(line)),
        text: "work".to_owned(),
        item: None,
    }
}

fn placed(line: u32) -> PlacedEvent {
    PlacedEvent::new(started(line), &compiled(POLITE).line_table)
}

#[test]
fn an_event_travels_with_its_place() {
    let event = placed(13);
    assert_eq!(event.place.as_deref(), Some("classify:4"));
    let line = event.to_line();
    assert!(line.contains("\"place\":\"classify:4\""), "{line}");
    assert_eq!(ServerLine::parse(&line), Ok(ServerLine::Event(event)));
    let alone = PlacedEvent::new(started(13), &LineTable::default());
    assert!(!alone.to_line().contains("place"));
}

#[test]
fn the_live_view_says_the_file_of_each_step() {
    let mut view = JobView::new(JobId(1), "customers");
    for event in [placed(5), placed(13)] {
        view.locate(&event);
        view.apply(&event.event);
    }
    let lines = rich_lines(&view, 0, Duration::ZERO, false, 80);
    assert_eq!(lines[1..], ["  ⠋ customers:5 work", "  ⠋ classify:4  work"]);
    assert_eq!(
        view.plain(&started(13)).as_deref(),
        Some("classify:4 started  work")
    );
}

#[test]
fn the_trace_says_the_file_of_each_step() {
    let log = [
        LogLine::Input {
            ts: Ts(0),
            input: grusmi_abi::Input::JobSubmitted {
                job: JobId(1),
                job_spec: Box::new(JobSpec::new(compiled(POLITE))),
            },
        },
        LogLine::Trace {
            ts: Ts(1),
            event: TraceEvent::InstructionStarted {
                job: JobId(1),
                line: 13,
                pid: Pid(2),
                text: "Decide what it is".to_owned(),
                item: None,
            },
        },
    ];
    let table = LineTable::of_job(&log, JobId(1));
    assert_eq!(
        story_lines(&story(&log, JobId(1)), &table),
        ["classify:4 … Decide what it is (did not finish)"]
    );
    assert!(LineTable::of_job(&log, JobId(2)).is_empty());
}

fn customers() -> (TempDir, PathBuf) {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("customers");
    fs::create_dir_all(folder.join("ana")).unwrap();
    for (name, text) in [
        ("customers.grus", CUSTOMERS),
        ("classify.grus", CLASSIFY),
        ("ana/polite-reply.grus", POLITE),
        ("notes.grus", "Program notes\n\nThink\n"),
        (
            "classify.test.toml",
            "[[case]]\nname = \"wet flour\"\ninputs = { message = \"It is wet\" }\n[[case.reply]]\nstep = \"Decide\"\nresult = \"complaint\"\n[case.expect]\noutput = \"complaint\"\n",
        ),
    ] {
        fs::write(folder.join(name), text).unwrap();
    }
    (root, folder)
}

async fn grusmi(args: &[&str], socket: &Path) -> (Result<u8, String>, String) {
    let mut out = Vec::new();
    let mut input = io::empty();
    let context = Context {
        environment: Environment::default(),
        answers: None,
        socket: socket.to_owned(),
        json: args.contains(&"--json"),
        terminal: false,
        display: Display::default(),
        input: &mut input,
    };
    let command = Cli::try_parse_from([&["grusmi"], args].concat())
        .unwrap()
        .command;
    let result = execute(command, context, &mut out, &mut io::sink()).await;
    (
        result.map_err(|failure| failure.message),
        String::from_utf8(out).unwrap(),
    )
}

#[tokio::test]
async fn a_folder_is_tested_with_its_parts() {
    let (_root, folder) = customers();
    let path = folder.to_str().unwrap();
    let (result, told) = grusmi(&["test", path], Path::new("")).await;
    assert_eq!(result, Ok(0), "{told}");
    assert_eq!(
        told,
        format!(
            "- {path}/ana/polite-reply.grus: it compiles and has no cases\n✓ {path}/classify.grus: wet flour\n- {path}/customers.grus: it compiles and has no cases\n- {path}/notes.grus: it compiles and has no cases\n1 passed, 0 failed, 3 files without cases\n"
        )
    );
}

#[tokio::test]
async fn a_problem_of_a_part_says_its_file_in_text_and_in_json() {
    let (_root, folder) = customers();
    fs::write(
        folder.join("classify.grus"),
        CLASSIFY.replace("Return kind", "Return kinds"),
    )
    .unwrap();
    let main = folder.join("customers.grus");
    let main = main.to_str().unwrap();
    let (result, told) = grusmi(&["test", main], Path::new("")).await;
    assert_eq!(result, Ok(1));
    assert!(
        told.starts_with(&format!(
            "✗ {main}: classify:5: Return uses \"kinds\", which is not defined here\n"
        )),
        "{told}"
    );
    let (_, told) = grusmi(&["--json", "test", main], Path::new("")).await;
    let first: Value = serde_json::from_str(told.lines().next().unwrap()).unwrap();
    assert_eq!(first["problems"][0]["file"], json!("classify"));
    assert_eq!(first["problems"][0]["line"], json!(5));
}

#[tokio::test]
async fn an_install_sends_only_the_parts_that_the_program_names() {
    let (root, folder) = customers();
    for (round, target) in [folder.clone(), folder.join("customers.grus")]
        .iter()
        .enumerate()
    {
        let socket = root.path().join(format!("{round}.sock"));
        let listener = UnixListener::bind(&socket).unwrap();
        let daemon = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let line = BufReader::new(reader).lines().next_line().await;
            let request = Request::parse(&line.unwrap().unwrap()).unwrap();
            let reply = Response::result(request.id, json!(asked(POLITE, None))).to_line();
            writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
            request.call
        });
        let target = target.to_str().unwrap();
        let (result, told) = grusmi(&["program", "install", target, "--dry-run"], &socket).await;
        assert_eq!(result, Ok(0), "{told}");
        assert!(told.contains(&format!("next: grusmi program install {target}")));
        assert_eq!(
            daemon.await.unwrap(),
            Call::ProgramCheck {
                source: CUSTOMERS.to_owned(),
                parts: parts(POLITE),
            }
        );
    }
}
