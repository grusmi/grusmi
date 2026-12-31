mod support;

use grusmi_abi::control::JobStatus;
use grusmi_abi::{JobId, LogLine, from_jsonl};
use grusmid::start;
use serde_json::json;
use support::{calls, files_root, finished, run_task, scripted, with_files};
use tempfile::TempDir;

const TURNS: usize = 40;

const WIDE_CORE: &str = "[kernel]\nstall_after = \"never\"\n\n[[nodes]]\nname = \"ollama-small\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"m\"\n[nodes.core]\ncontext_window = 131072\n";

#[tokio::test]
async fn the_log_of_a_long_job_grows_linearly_with_its_conversation() {
    let state = TempDir::new().unwrap();
    let mut replies: Vec<support::Reply> = (0..TURNS - 1)
        .map(|step| calls(step, vec![("fs.read", json!({ "path": "big.txt" }))]))
        .collect();
    replies.push(calls(
        TURNS - 1,
        vec![("sys_exit", json!({ "result": "read" }))],
    ));
    let (cores, script) = scripted(vec![("Open", replies)]);
    let daemon = start(with_files(&state, WIDE_CORE), cores).await.unwrap();
    std::fs::write(files_root(&state).join("big.txt"), "x".repeat(4_096)).unwrap();
    run_task(&daemon.handle, "reader", "fs.read", "Open the big file").await;
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{:?}", summary.failure);
    assert_eq!(script.calls(), TURNS);
    daemon.handle.stop();
    let _ = daemon.task.await;
    let text = std::fs::read_to_string(state.path().join("wal.jsonl")).unwrap();
    let inputs: usize = text
        .lines()
        .filter(|line| matches!(from_jsonl(line).unwrap()[..], [LogLine::Input { .. }]))
        .map(str::len)
        .sum();
    assert!(
        inputs > (TURNS - 1) * 4_096,
        "the tool outputs are missing: {inputs}"
    );
    assert!(
        text.len() < 2 * inputs,
        "the log has {} bytes for {inputs} bytes of inputs",
        text.len()
    );
}
