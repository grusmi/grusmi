mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use grusmi_abi::control::{Call, JobStatus, PsResult};
use grusmi_abi::{Input, JobId, LogLine, Output, TraceEvent, to_jsonl};
use grusmi_runtime::Cores;
use grusmid::{DriverPool, Drivers, Link, LinkRequest, Started, start};
use serde_json::json;
use support::{
    Actor, CORE, Reply, assert_replays, call, calls, crash, driver_pool, exit, files_root,
    finished, install_driver, install_program, operator, packaged, run, run_installed, scripted,
    titled, wait_until, wal, with_file, with_files,
};
use tempfile::TempDir;

const GAME: &str = "example.tictactoe";

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/tictactoe")
}

struct WithGame(Cores, DriverPool);

impl Drivers for WithGame {
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String> {
        if request.node.driver == GAME {
            self.1.link(request)
        } else {
            self.0.link(request)
        }
    }
}

fn place(step: usize, cell: &str) -> Reply {
    call(step, "game.place", json!({ "cell": cell }))
}

fn winning(_: &str, _: usize, step: usize, answers: &[String]) -> Reply {
    match step {
        0 => call(step, "game.look", json!({})),
        1 => place(step, "1"),
        2 => place(step, "5"),
        3 => place(step, "9"),
        4 => place(step, "7"),
        5 => place(step, "8"),
        _ => {
            let won = answers[5].contains("The game is over: you won.");
            exit(step, if won { "won" } else { "lost" })
        }
    }
}

async fn played(state: &TempDir) -> (Started, Arc<Actor>) {
    let node = fs::read_to_string(example().join("game.toml")).unwrap();
    let (cores, actor, _) = titled(winning);
    let options = with_file(state, &format!("{CORE}[[nodes]]\n{node}"));
    let daemon = start(options, WithGame(cores, driver_pool(state)))
        .await
        .unwrap();
    install_driver(&daemon.handle, packaged("tictactoe", "tictactoe")).await;
    let source = fs::read_to_string(example().join("tictactoe.grus")).unwrap();
    install_program(&daemon.handle, &source).await;
    let job = run_installed(&daemon.handle, "tictactoe").await;
    let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(summary.output.as_deref(), Some("won"));
    (daemon, actor)
}

#[tokio::test]
async fn an_agent_plays_a_whole_game_with_a_driver_of_its_own() {
    let state = TempDir::new().unwrap();
    let (daemon, actor) = played(&state).await;
    crash(daemon).await;
    let answers = actor.last(0);
    assert_eq!(answers.len(), 6);
    assert!(answers[0].contains("Free cells: 1, 2, 3, 4, 5, 6, 7, 8, 9."));
    assert_eq!(
        answers[2],
        "error: cell 5 is taken; the free cells are 2, 3, 4, 6, 7, 8, 9"
    );
    let log = wal(&state);
    let ran: Vec<&str> = log
        .iter()
        .filter_map(|line| match line {
            LogLine::Output {
                output: Output::RunTool { tool, .. },
                ..
            } => Some(tool.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        ran,
        [
            "game.start",
            "game.look",
            "game.place",
            "game.place",
            "game.place",
            "game.place",
            "game.place",
            "game.look",
        ]
    );
    assert!(log.iter().any(|line| matches!(
        line,
        LogLine::Trace { event: TraceEvent::OperatorTold { text, .. }, .. }
            if text.ends_with("The game is over: you won.")
    )));
}

fn agent(name: &str, limits: &str) -> String {
    format!(
        "Program {name}\n\nAgent using inbox/, up to {limits}, into it:\n  Look around.\nReturn it\n"
    )
}

fn is_calling(result: &PsResult) -> bool {
    result.jobs.iter().any(|row| row.state == "calling")
}

fn read(step: usize) -> Reply {
    let path = format!("inbox/{step}.txt");
    calls(step, vec![("fs.read", json!({ "path": path }))])
}

fn completed(state: &TempDir) -> usize {
    wal(state)
        .iter()
        .filter(|line| {
            matches!(
                line,
                LogLine::Input {
                    input: Input::ToolCompleted { .. },
                    ..
                }
            )
        })
        .count()
}

#[tokio::test]
async fn a_restart_gives_no_actions_back() {
    let state = TempDir::new().unwrap();
    let inbox = files_root(&state).join("inbox");
    fs::create_dir_all(&inbox).unwrap();
    for file in 0..4 {
        fs::write(inbox.join(format!("{file}.txt")), "x").unwrap();
    }
    let (cores, _) = scripted(vec![("looker", vec![read(0), read(1)])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run(&daemon.handle, "looker", &agent("looker", "3 actions")).await;
    wait_until(&daemon.handle, |_| completed(&state) == 2).await;
    wait_until(&daemon.handle, is_calling).await;
    crash(daemon).await;
    let (cores, after) = scripted(vec![("looker", vec![read(2), read(3)])]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        summary.failure.as_deref(),
        Some("line 3: the agent used its 3 actions")
    );
    assert_eq!(after.calls(), 2);
    assert_eq!(completed(&state), 3);
    assert_replays(&state);
}

fn turn_the_clock(state: &TempDir, minutes: u64) {
    let mut lines = wal(state);
    let Some(LogLine::Header { workload, .. }) = lines.first_mut() else {
        panic!("no header");
    };
    let written = workload.lines().next().unwrap().to_owned();
    let epoch: u64 = written
        .strip_prefix("epoch_ms = ")
        .unwrap()
        .parse()
        .unwrap();
    let earlier = format!("epoch_ms = {}", epoch - minutes * 60_000);
    *workload = workload.replacen(&written, &earlier, 1);
    fs::write(state.path().join("wal.jsonl"), to_jsonl(&lines)).unwrap();
}

#[tokio::test]
async fn the_time_of_an_agent_runs_while_the_daemon_is_off() {
    let state = TempDir::new().unwrap();
    let (cores, _) = scripted(vec![("looker", Vec::new())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run(&daemon.handle, "looker", &agent("looker", "10 minutes")).await;
    wait_until(&daemon.handle, is_calling).await;
    crash(daemon).await;

    turn_the_clock(&state, 5);
    let (cores, _) = scripted(vec![("looker", Vec::new())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    wait_until(&daemon.handle, is_calling).await;
    crash(daemon).await;

    turn_the_clock(&state, 6);
    let (cores, _) = scripted(vec![("looker", Vec::new())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        summary.failure.as_deref(),
        Some("line 3: the agent used its 10 minutes")
    );
    assert_replays(&state);
}

const LOOPED: &str = "Program looper\nInput notes (public): a list of text\n\nFor each note in {notes}, collecting found into all:\n  Agent using inbox/, up to 2 actions, into found:\n    Look for {note}.\nReturn all\n";

#[tokio::test]
async fn a_restart_goes_on_with_the_agent_of_the_item_it_was_in() {
    let state = TempDir::new().unwrap();
    let inbox = files_root(&state).join("inbox");
    fs::create_dir_all(&inbox).unwrap();
    for file in 0..4 {
        fs::write(inbox.join(format!("{file}.txt")), "x").unwrap();
    }
    let (cores, before) = scripted(vec![
        (
            "Variable note: one",
            vec![read(0), read(1), exit(2, "first")],
        ),
        ("Variable note: two", vec![read(2)]),
    ]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    install_program(&daemon.handle, LOOPED).await;
    let call = Call::RunProgram {
        name: "looper".to_owned(),
        digest: None,
        arguments: [("notes".to_owned(), r#"["one","two"]"#.to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    daemon.handle.registry(operator(), call).await.unwrap();
    wait_until(&daemon.handle, |_| completed(&state) == 3).await;
    wait_until(&daemon.handle, is_calling).await;
    crash(daemon).await;
    assert_eq!(before.calls(), 5);

    let (cores, after) = scripted(vec![
        ("Variable note: one", vec![exit(0, "never asked again")]),
        ("Variable note: two", vec![read(3), exit(4, "second")]),
    ]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(summary.output.as_deref(), Some(r#"["first","second"]"#));
    assert_eq!(after.calls(), 2);
    assert_eq!(completed(&state), 4);
    assert_replays(&state);
}
