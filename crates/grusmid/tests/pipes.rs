mod support;

use grusmi_abi::JobId;
use grusmi_abi::control::{JobStatus, JobSummary};
use grusmi_core::data_frame;
use grusmid::{Handle, start};
use serde_json::json;
use support::{
    Reply, actor, assert_replays, call, configured, crash, exit, finished, fork, process_is,
    run_task, wait_until,
};
use tempfile::TempDir;

const RESULTS: [&str; 3] = ["tests written", "docs written", "all done"];

fn relay(capacity: u64, depth: usize, step: usize) -> Reply {
    match (depth, step) {
        (0, 0) => call(step, "sys_pipe", json!({ "capacity": capacity })),
        (0, 1) => fork(step, json!({})),
        (0, 2) => call(step, "sys_close", json!({ "fd": 4 })),
        (0, 3..=6) => call(step, "sys_recv", json!({ "fd": 3 })),
        (0, 7) => call(step, "sys_wait", json!({})),
        (0, _) => exit(step, "collected"),
        (_, 2) => call(step, "sys_close", json!({ "fd": 3 })),
        (_, 3..=5) => call(
            step,
            "sys_send",
            json!({ "fd": 4, "message": RESULTS[step - 3] }),
        ),
        _ => exit(step, "child done"),
    }
}

fn narrow(depth: usize, step: usize, _: &[String]) -> Reply {
    relay(1, depth, step)
}

fn roomy(depth: usize, step: usize, _: &[String]) -> Reply {
    relay(16, depth, step)
}

fn unread(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => call(step, "sys_pipe", json!({})),
        (0, 1) => call(step, "sys_close", json!({ "fd": 3 })),
        (0, 2) => fork(step, json!({})),
        (0, 3) => call(step, "sys_wait", json!({})),
        (0, _) => exit(step, "collected"),
        (_, 3) => call(step, "sys_send", json!({ "fd": 4, "message": "anyone?" })),
        _ => exit(step, "nobody reads"),
    }
}

fn self_wait(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => call(step, "sys_pipe", json!({})),
        (0, 1) => fork(step, json!({})),
        (0, 2) => call(step, "sys_recv", json!({ "fd": 3 })),
        (0, 3) => call(step, "sys_close", json!({ "fd": 4 })),
        (0, 4) => call(step, "sys_wait", json!({})),
        (0, _) => exit(step, "done"),
        (_, 2) => call(step, "sys_close", json!({ "fd": 3 })),
        _ => exit(step, "child done"),
    }
}

async fn run(handle: &Handle, instruction: &str) -> JobSummary {
    let job = submit(handle, instruction).await;
    finished(handle.attach(job).await.unwrap()).await
}

async fn submit(handle: &Handle, instruction: &str) -> JobId {
    run_task(
        handle,
        "relay",
        "sys_clone, sys_pipe, sys_send, sys_recv, sys_close",
        instruction,
    )
    .await
}

fn delivered(answers: &[String]) -> Vec<String> {
    answers[3..7].to_vec()
}

fn message(job: u64, text: &str) -> String {
    format!(
        "message from agent 1 (job {job})\n{}",
        data_frame("agent 1", text)
    )
}

fn expected() -> Vec<String> {
    let mut expected: Vec<String> = RESULTS.iter().map(|result| message(1, result)).collect();
    expected.push("end of pipe".to_owned());
    expected
}

#[tokio::test]
async fn a_child_streams_its_results_through_a_narrow_pipe_and_the_parent_sees_the_end() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = actor(narrow, None);
    let daemon = start(configured(&state, ""), cores).await.unwrap();
    let summary = run(&daemon.handle, "Relay").await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(delivered(&actor.last(0)), expected());
}

#[tokio::test]
async fn a_child_writing_to_a_pipe_nobody_reads_gets_epipe() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = actor(unread, None);
    let daemon = start(configured(&state, ""), cores).await.unwrap();
    let summary = run(&daemon.handle, "Unread").await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(
        actor.last(1)[3],
        "error: EPIPE: no reader is left on this pipe"
    );
}

#[tokio::test]
async fn a_reader_that_is_its_own_last_writer_gets_edeadlk() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = actor(self_wait, None);
    let daemon = start(configured(&state, ""), cores).await.unwrap();
    let summary = run(&daemon.handle, "Self wait").await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(
        actor.last(0)[2].starts_with(
            "error: EDEADLK: waiting would deadlock: agent 0 waits to receive from pipe 0 (writers: agent 0)"
        ),
        "{:?}",
        actor.last(0)
    );
}

#[tokio::test]
async fn buffered_messages_survive_a_daemon_crash_and_arrive_once() {
    let state = TempDir::new().unwrap();
    let (cores, _, _) = actor(roomy, Some((0, 3)));
    let daemon = start(configured(&state, ""), cores).await.unwrap();
    submit(&daemon.handle, "Relay").await;
    wait_until(&daemon.handle, process_is(1, "zombie")).await;
    crash(daemon).await;
    let (cores, actor, _) = actor(roomy, None);
    let daemon = start(configured(&state, ""), cores).await.unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(delivered(&actor.last(0)), expected());
    assert_replays(&state);
}
