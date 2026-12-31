mod support;

use grusmi_abi::control::{Call, JobStatus, JobSummary, ProcessRow};
use grusmi_abi::{Block, BlockCause, JobId, Pid};
use grusmi_core::data_frame;
use grusmid::{DaemonOptions, Handle, start};
use serde_json::json;
use support::{
    Reply, actor, assert_replays, call, configured, crash, exit, files_node, finished, fork,
    process_is, ps, run_task, wait_until, write,
};
use tempfile::TempDir;

fn fork_and_wait(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => fork(step, json!({})),
        (0, 1) => write(step, "parent.txt", "parent"),
        (0, 2) => call(step, "sys_wait", json!({})),
        (0, _) => exit(step, "parent done"),
        (_, 1) => write(step, "child.txt", "child"),
        _ => exit(step, "child done"),
    }
}

fn leave_the_child(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => fork(step, json!({})),
        (0, _) => exit(step, "left the child behind"),
        (_, 1) => write(step, "child.txt", "child"),
        _ => exit(step, "child done"),
    }
}

fn leave_a_blocked_child(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => fork(step, json!({})),
        (0, _) => exit(step, "all good"),
        (_, 1) => call(step, "fs.read", json!({ "path": "note.txt" })),
        _ => call(
            step,
            "sys_exit",
            json!({ "outcome": "failed", "reason": "I cannot read" }),
        ),
    }
}

fn overspend(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => fork(step, json!({ "max_tokens": 100 })),
        (0, 1) => call(step, "sys_wait", json!({})),
        (0, _) => exit(step, "parent done"),
        _ => write(step, "child.txt", "child"),
    }
}

fn hear_the_thread(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => call(step, "sys_pipe", json!({})),
        (0, 1) => call(step, "sys_clone", json!({ "mode": "thread" })),
        (0, 2) => call(step, "sys_recv", json!({ "fd": 3 })),
        (0, _) => exit(step, "parent done"),
        (_, 2) => call(step, "sys_send", json!({ "fd": 4, "message": "hello" })),
        _ => exit(step, "thread done"),
    }
}

fn hold_and_wait(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => call(step, "sys_acquire", json!({ "name": "a" })),
        (0, 1) => fork(step, json!({})),
        (0, 2) => call(step, "sys_wait", json!({ "pid": 1 })),
        (0, 3) => call(step, "sys_release", json!({ "name": "a" })),
        (0, 4) => call(step, "sys_wait", json!({})),
        (0, _) => exit(step, "parent done"),
        (_, 2) => call(step, "sys_acquire", json!({ "name": "a" })),
        _ => exit(step, "child done"),
    }
}

fn nest(depth: usize, step: usize, _: &[String]) -> Reply {
    match (depth, step) {
        (0, 0) => fork(step, json!({})),
        (0, 1) => call(step, "sys_wait", json!({})),
        (0, _) => exit(step, "parent done"),
        (1, 1) => fork(step, json!({})),
        (1, 2) => write(step, "child.txt", "child"),
        (1, 3) => call(step, "sys_wait", json!({})),
        (1, _) => exit(step, "child done"),
        (_, 2) => write(step, "grandchild.txt", "grandchild"),
        _ => exit(step, "grandchild done"),
    }
}

struct Desk {
    state: TempDir,
    root: TempDir,
}

impl Desk {
    fn new() -> Desk {
        Desk {
            state: TempDir::new().unwrap(),
            root: TempDir::new().unwrap(),
        }
    }

    fn options(&self, file: &str) -> DaemonOptions {
        configured(
            &self.state,
            &format!("{file}\n{}", files_node(self.root.path())),
        )
    }

    fn holds(&self, files: &[&str]) -> bool {
        files
            .iter()
            .all(|file| self.root.path().join(file).exists())
    }
}

async fn submit(handle: &Handle) {
    submit_with(handle, "").await;
}

async fn submit_with(handle: &Handle, extra: &str) {
    let can = format!("fs.write, sys_clone{extra}");
    run_task(handle, "split", &can, "Split the work").await;
}

async fn outcome(handle: &Handle) -> JobSummary {
    finished(handle.attach(JobId(1)).await.unwrap()).await
}

#[tokio::test]
async fn a_job_that_clones_lists_its_processes() {
    let desk = Desk::new();
    let (cores, actor, open) = actor(fork_and_wait, Some((1, 1)));
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit(&daemon.handle).await;
    let result = wait_until(&daemon.handle, process_is(1, "calling")).await;
    let row = |pid: u64, ppid: Option<u64>, state: &str, tokens: u64| ProcessRow {
        pid: Pid(pid),
        ppid: ppid.map(Pid),
        job: JobId(1),
        kind: "process".to_owned(),
        state: state.to_owned(),
        tokens,
        program: Some("split".to_owned()),
    };
    let parent = &result.processes[0];
    assert_eq!(
        result.processes,
        vec![
            row(0, None, &parent.state, parent.tokens),
            row(1, Some(0), "calling", 0),
        ]
    );
    assert_eq!(result.jobs[0].tokens, result.processes[0].tokens);
    open.notify_one();
    let summary = outcome(&daemon.handle).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(desk.holds(&["child.txt", "parent.txt"]));
    assert!(actor.last(0)[2].starts_with("agent 1 exited\n[data from agent 1 "));
    assert!(ps(&daemon.handle).await.processes.is_empty());
}

#[tokio::test]
async fn a_thread_is_listed_as_a_thread() {
    let desk = Desk::new();
    let (cores, actor, open) = actor(hear_the_thread, Some((1, 2)));
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit_with(&daemon.handle, ", sys_pipe, sys_send, sys_recv").await;
    let result = wait_until(&daemon.handle, process_is(1, "calling")).await;
    assert_eq!(result.processes[1].kind, "thread");
    open.notify_one();
    assert_eq!(outcome(&daemon.handle).await.status, JobStatus::Done);
    assert!(
        actor.last(0)[2].ends_with(&data_frame("agent 1", "hello")),
        "{:?}",
        actor.last(0)
    );
}

#[tokio::test]
async fn a_child_over_its_cap_fails_alone() {
    let desk = Desk::new();
    let (cores, actor, _) = actor(overspend, None);
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit(&daemon.handle).await;
    let summary = outcome(&daemon.handle).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(
        actor.last(0)[1].ends_with(&data_frame("agent 1", "the token budget was exceeded")),
        "{:?}",
        actor.last(0)
    );
}

#[tokio::test]
async fn a_tree_over_the_hard_budget_takes_the_whole_job_down() {
    let desk = Desk::new();
    let (cores, _, _) = actor(fork_and_wait, None);
    let file = "[kernel.budget]\nsoft_tokens = 200\nhard_tokens = 300\n";
    let daemon = start(desk.options(file), cores).await.unwrap();
    submit(&daemon.handle).await;
    let summary = outcome(&daemon.handle).await;
    assert_eq!(summary.status, JobStatus::Failed, "{summary:?}");
    assert!(
        summary
            .failure
            .as_deref()
            .is_some_and(|failure| failure.contains("budget")),
        "{summary:?}"
    );
}

#[tokio::test]
async fn waiting_on_a_child_that_needs_the_parents_lock_answers_edeadlk() {
    let desk = Desk::new();
    let (cores, actor, open) = actor(hold_and_wait, Some((0, 2)));
    let file = "[resources.a]\nkind = \"lock\"\n";
    let daemon = start(desk.options(file), cores).await.unwrap();
    submit_with(&daemon.handle, ", sys_acquire on a").await;
    wait_until(&daemon.handle, process_is(1, "blocked")).await;
    open.notify_one();
    let summary = outcome(&daemon.handle).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    let parent = actor.last(0);
    assert!(
        parent[2].starts_with(
            "error: EDEADLK: waiting would deadlock: agent 1 waits for `a` (held by agent 0)"
        ),
        "{parent:?}"
    );
    assert!(
        parent[4].starts_with("agent 1 exited\n")
            && parent[4].ends_with(&data_frame("agent 1", "child done")),
        "{parent:?}"
    );
}

#[tokio::test]
async fn a_child_left_behind_keeps_the_job_open() {
    let desk = Desk::new();
    let (cores, _, open) = actor(leave_the_child, Some((1, 1)));
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit(&daemon.handle).await;
    let result = wait_until(&daemon.handle, |result| {
        result
            .jobs
            .first()
            .is_some_and(|row| row.state == "children")
    })
    .await;
    assert!(process_is(1, "calling")(&result), "{result:?}");
    open.notify_one();
    assert_eq!(outcome(&daemon.handle).await.status, JobStatus::Done);
    assert!(desk.holds(&["child.txt"]));
}

#[tokio::test]
async fn a_fork_in_flight_survives_a_daemon_crash() {
    let desk = Desk::new();
    let (cores, _, _) = actor(fork_and_wait, Some((1, 1)));
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit(&daemon.handle).await;
    wait_until(&daemon.handle, process_is(1, "calling")).await;
    crash(daemon).await;
    let (cores, actor, _) = actor(fork_and_wait, None);
    let daemon = start(desk.options(""), cores).await.unwrap();
    let summary = outcome(&daemon.handle).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(desk.holds(&["child.txt", "parent.txt"]));
    assert!(
        actor.last(0)[2].ends_with(&data_frame("agent 1", "child done")),
        "{:?}",
        actor.last(0)
    );
    assert_replays(&desk.state);
}

#[tokio::test]
async fn a_grandchild_reports_to_its_parent_and_that_one_to_the_root() {
    let desk = Desk::new();
    let (cores, actor, _) = actor(nest, None);
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit(&daemon.handle).await;
    let summary = outcome(&daemon.handle).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(desk.holds(&["child.txt", "grandchild.txt"]));
    assert!(
        actor.last(1)[3].ends_with(&data_frame("agent 2", "grandchild done")),
        "{:?}",
        actor.last(1)
    );
    assert!(
        actor.last(0)[1].ends_with(&data_frame("agent 1", "child done")),
        "{:?}",
        actor.last(0)
    );
}

#[tokio::test]
async fn killing_a_job_ends_its_children() {
    let desk = Desk::new();
    let (cores, _, _) = actor(fork_and_wait, Some((1, 1)));
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit(&daemon.handle).await;
    wait_until(&daemon.handle, process_is(1, "calling")).await;
    let attached = daemon.handle.attach(JobId(1)).await.unwrap();
    daemon
        .handle
        .call(Call::Kill { job: JobId(1) })
        .await
        .unwrap();
    let summary = finished(attached).await;
    assert_eq!(summary.status, JobStatus::Killed, "{summary:?}");
    assert!(ps(&daemon.handle).await.processes.is_empty());
    assert!(!desk.holds(&["child.txt"]));
}

#[tokio::test]
async fn a_zombie_child_is_still_collected_after_a_daemon_crash() {
    let desk = Desk::new();
    let (cores, _, _) = actor(fork_and_wait, Some((0, 2)));
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit(&daemon.handle).await;
    wait_until(&daemon.handle, process_is(1, "zombie")).await;
    crash(daemon).await;
    let (cores, actor, _) = actor(fork_and_wait, None);
    let daemon = start(desk.options(""), cores).await.unwrap();
    let summary = outcome(&daemon.handle).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert!(
        actor.last(0)[2].ends_with(&data_frame("agent 1", "child done")),
        "{:?}",
        actor.last(0)
    );
    assert_replays(&desk.state);
}

#[tokio::test]
async fn killing_a_job_whose_root_is_suspended_ends_its_child() {
    let desk = Desk::new();
    let (cores, _, _open) = actor(fork_and_wait, Some((1, 1)));
    let file = "[kernel]\nsuspend_after = \"200ms\"\n";
    let daemon = start(desk.options(file), cores).await.unwrap();
    submit(&daemon.handle).await;
    wait_until(&daemon.handle, process_is(0, "suspended")).await;
    daemon
        .handle
        .call(Call::Kill { job: JobId(1) })
        .await
        .unwrap();
    assert_eq!(outcome(&daemon.handle).await.status, JobStatus::Killed);
    assert!(ps(&daemon.handle).await.processes.is_empty());
}

#[tokio::test]
async fn the_block_of_a_child_nobody_waited_for_is_in_the_result() {
    let desk = Desk::new();
    let (cores, _, _) = actor(leave_a_blocked_child, None);
    let daemon = start(desk.options(""), cores).await.unwrap();
    submit(&daemon.handle).await;
    let summary = outcome(&daemon.handle).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(summary.blocked.len(), 1);
    assert_eq!(
        summary.blocked[0].block,
        Block {
            op: "fs.read".to_owned(),
            target: "note.txt".to_owned(),
            cause: BlockCause::Grant,
        }
    );
    assert_replays(&desk.state);
}
