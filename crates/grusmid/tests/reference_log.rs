mod support;

use std::fs;
use std::path::Path;

use grusmi_abi::control::{Call, Client, JobStatus, Launched};
use grusmid::start;
use serde_json::json;
use support::{CORE, Reply, call, crash, exit, finished, fork, install_program, titled, with_file};
use tempfile::TempDir;

const REFERENCE: &str = "Program reference
Can fs.read, fs.write in out/, sys_clone, sys_mem_read, sys_mem_write
Input topic: a topic

Decide which tone {topic} needs: calm or urgent, into tone
If tone is urgent:
  Write an alert about {topic}, into early
  Return early
Otherwise:
  Describe the tone of {topic}
In parallel:
  Open the first source of {topic}, into first
  Open the second source of {topic}, into second
Review {first} and {second} in two halves, into review
Return review
";
const ROOT: &str = "/reference";

fn review(depth: usize, step: usize) -> Reply {
    match (depth, step) {
        (0, 0) => call(
            step,
            "fs.write",
            json!({ "path": "note.txt", "content": "x" }),
        ),
        (0, 1) => fork(step, json!({})),
        (0, 2) => call(step, "sys_wait", json!({})),
        (1, 2) => call(
            step,
            "fs.write",
            json!({ "path": "out/half.txt", "content": "half" }),
        ),
        (1, _) => exit(step, "the first half is fine"),
        _ => call(
            step,
            "sys_exit",
            json!({ "outcome": "done", "result": "reviewed", "despite": ["fs.write note.txt"] }),
        ),
    }
}

fn answer(prompt: &str, depth: usize, step: usize, _: &[String]) -> Reply {
    if prompt.contains("in two halves") {
        return review(depth, step);
    }
    if prompt.contains("source of (variable topic)") && step == 0 {
        return call(step, "fs.read", json!({ "path": "source.txt" }));
    }
    if prompt.contains("Describe the tone") && step == 0 {
        return call(step, "sys_mem_write", json!({ "text": "locks are calm" }));
    }
    exit(step, "calm")
}

#[tokio::test]
#[ignore = "rewrites fixtures/wal/daemon-program.jsonl"]
async fn write_the_reference_log() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    fs::write(root.path().join("source.txt"), "a source").unwrap();
    let file = format!(
        "{CORE}[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path()
    );
    let (cores, _, _) = titled(answer);
    let daemon = start(with_file(&state, &file), cores).await.unwrap();
    install_program(&daemon.handle, REFERENCE).await;
    let operator = Client {
        uid: 1000,
        exe: None,
    };
    let run = Call::RunProgram {
        name: "reference".to_owned(),
        digest: None,
        arguments: [("topic".to_owned(), "locks".to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = daemon.handle.registry(operator, run).await.unwrap();
    let job = serde_json::from_value::<Launched>(launched).unwrap().job;
    let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(summary.output.as_deref(), Some("reviewed"));
    assert!(root.path().join("out/half.txt").exists());
    crash(daemon).await;

    let log = fs::read_to_string(state.path().join("wal.jsonl")).unwrap();
    assert!(log.contains("\"reaped\""), "the parent never waited");
    let log = log.replace(root.path().to_str().unwrap(), ROOT);
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/wal")
        .join("daemon-program.jsonl");
    fs::write(target, log).unwrap();
}
