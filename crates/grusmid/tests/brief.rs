mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use grusmi_abi::control::{Call, JobStatus, Launched};
use grusmi_runtime::DaemonFile;
use grusmid::start;
use support::{
    CORE, Reply, Titled, assert_replays, exit, files_node, finished, install_program, operator,
    options, titled,
};
use tempfile::TempDir;

const REPORT: &str = "files/reports/minutes.txt";
const DECISIONS: [&str; 6] = [
    "DEC-A17", "DEC-B29", "DEC-C41", "DEC-D53", "DEC-E68", "DEC-F72",
];
const WHOLE: &str = "Program whole
Input file: name of the report to brief, as a file name

Read reports/{file}, into report
Summarize {report} in ten lines, into summary
Save {summary} to briefs/{file}
Return summary
";
const CUT_OF_A_TOOL_RESULT: usize = 64 * 1024;

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/brief")
}

fn report() -> String {
    fs::read_to_string(example().join(REPORT)).unwrap()
}

fn summarize(_: &str, _: usize, step: usize, _: &[String]) -> Reply {
    exit(step, "six decisions")
}

#[test]
fn the_script_writes_the_report_of_the_example() {
    let folder = TempDir::new().unwrap();
    let target = folder.path().join("new/minutes.txt");
    let output = Command::new("python3")
        .arg("-B")
        .arg(example().join("make_report.py"))
        .arg(&target)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read_to_string(target).unwrap(), report());
}

#[test]
fn the_report_is_long_and_has_decisions_from_start_to_end() {
    let report = report();
    let length = report.chars().count();
    assert!((78_000..=84_000).contains(&length), "{length}");
    for code in DECISIONS {
        assert_eq!(report.matches(code).count(), 1, "{code}");
    }
    assert!(report.find(DECISIONS[5]).unwrap() > CUT_OF_A_TOOL_RESULT);
}

fn find_decisions(prompt: &str, _: usize, step: usize, _: &[String]) -> Reply {
    let found: Vec<&str> = DECISIONS
        .into_iter()
        .filter(|code| prompt.contains(code))
        .collect();
    exit(step, &serde_json::to_string(&found).unwrap())
}

async fn briefed(name: &str, source: &str, decide: Titled) -> (Vec<String>, String) {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    fs::create_dir(root.path().join("reports")).unwrap();
    fs::copy(
        example().join(REPORT),
        root.path().join("reports/minutes.txt"),
    )
    .unwrap();
    let mut options = options(state.path());
    options.file = DaemonFile::parse(&format!("{CORE}{}", files_node(root.path()))).unwrap();
    let (cores, model, _) = titled(decide);
    let daemon = start(options, cores).await.unwrap();
    install_program(&daemon.handle, source).await;
    let call = Call::RunProgram {
        name: name.to_owned(),
        digest: None,
        arguments: [("file".to_owned(), "minutes.txt".to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = daemon.handle.registry(operator(), call).await.unwrap();
    let job = serde_json::from_value::<Launched>(launched).unwrap().job;
    let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_replays(&state);
    let saved = fs::read_to_string(root.path().join("briefs/minutes.txt")).unwrap();
    (model.prompts(), saved)
}

#[tokio::test]
async fn the_whole_report_reaches_the_model_in_one_call() {
    let (prompts, saved) = briefed("whole", WHOLE, summarize).await;
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains(&format!("Variable report: {}\n", report())));
    assert_eq!(saved, "six decisions");
}

#[tokio::test]
async fn the_example_reads_the_report_by_parts_and_keeps_every_decision_in_order() {
    let source = fs::read_to_string(example().join("brief.grus")).unwrap();
    let (prompts, saved) = briefed("brief", &source, find_decisions).await;
    let report = report();
    let parts = grusmi_core::parts(&report);
    assert_eq!(parts.len(), 4);
    assert_eq!(prompts.len(), parts.len());
    for part in parts {
        let whole = format!("Variable part: {part}\n[end of data");
        assert!(prompts.iter().any(|prompt| prompt.contains(&whole)));
    }
    assert_eq!(saved, serde_json::to_string(&DECISIONS).unwrap());
}
