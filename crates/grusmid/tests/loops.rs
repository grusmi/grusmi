mod support;

use grusmi_abi::control::JobStatus;
use grusmi_abi::{Input, JobId, LogLine, Output, TraceEvent};
use grusmid::start;
use serde_json::json;
use support::{
    Reply, assert_replays, calls, crash, files_root, finished, run, scripted, wait_until, wal,
    with_files,
};
use tempfile::TempDir;

const TITLES: &str = "Program titles

List the files in inbox/, as a list of file names, into files
For each file in {files}, up to 2 at once, collecting title into titles:
  Read inbox/{file}, into text
  Name {text}, into title
Save {titles} to out/titles.txt
Return titles
";

fn named(title: &str) -> Vec<Reply> {
    vec![calls(0, vec![("sys_exit", json!({ "result": title }))])]
}

fn inbox(state: &TempDir) {
    let inbox = files_root(state).join("inbox");
    std::fs::create_dir_all(inbox.join("old")).unwrap();
    for name in ["a", "b", "c", "d"] {
        std::fs::write(inbox.join(format!("{name}.txt")), format!("Text of {name}")).unwrap();
    }
}

fn count(state: &TempDir, wanted: impl Fn(&LogLine) -> bool) -> usize {
    wal(state).iter().filter(|line| wanted(line)).count()
}

fn is_a_read(line: &LogLine) -> bool {
    matches!(line, LogLine::Output { output: Output::RunTool { tool, .. }, .. } if tool == "fs.read")
}

fn is_an_answer(line: &LogLine) -> bool {
    matches!(
        line,
        LogLine::Input {
            input: Input::ToolCompleted { .. },
            ..
        }
    )
}

fn starts_a_turn(line: &LogLine) -> bool {
    matches!(
        line,
        LogLine::Trace {
            event: TraceEvent::TurnStarted { .. },
            ..
        }
    )
}

#[tokio::test]
async fn a_restart_repeats_no_finished_item_and_goes_on_with_the_rest() {
    let state = TempDir::new().unwrap();
    inbox(&state);
    let (cores, before) = scripted(vec![("Text of a", named("A")), ("Text of b", Vec::new())]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    run(&daemon.handle, "titles", TITLES).await;
    wait_until(&daemon.handle, |_| {
        count(&state, is_an_answer) == 4 && count(&state, starts_a_turn) == 2
    })
    .await;
    crash(daemon).await;
    assert_eq!(before.calls(), 2);
    assert_eq!(count(&state, is_a_read), 3);

    let (cores, after) = scripted(vec![
        ("Text of a", named("never asked again")),
        ("Text of b", named("B")),
        ("Text of c", named("C")),
        ("Text of d", named("D")),
    ]);
    let daemon = start(with_files(&state, ""), cores).await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    let titles = r#"["A","B","C","D"]"#;
    assert_eq!(summary.output.as_deref(), Some(titles));
    let saved = files_root(&state).join("out/titles.txt");
    assert_eq!(std::fs::read_to_string(saved).unwrap(), titles);
    assert_eq!(after.calls(), 3);
    assert_eq!(count(&state, is_a_read), 4);
    assert_replays(&state);
}
