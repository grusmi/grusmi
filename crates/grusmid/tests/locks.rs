mod support;

use grusmi_abi::JobId;
use grusmi_abi::control::{Call, JobStatus, PsResult, ResourceRow};
use grusmid::{Handle, start};
use serde_json::json;
use support::{
    Reply, assert_replays, call, configured, crash, exit, finished, ps, run_task, titled,
    wait_until,
};
use tempfile::TempDir;

const LOCKS: &str = "[resources.a]\nkind = \"lock\"\n\n[resources.b]\nkind = \"lock\"\n";
const CAN: &str = "sys_acquire on a, sys_acquire on b, sys_request_human";

fn acquire(step: usize, name: &str) -> Reply {
    call(step, "sys_acquire", json!({ "name": name }))
}

fn ask(step: usize) -> Reply {
    call(step, "sys_request_human", json!({ "question": "Go on?" }))
}

fn one_lock(prompt: &str, _: usize, step: usize, _: &[String]) -> Reply {
    match (prompt.contains("Holder"), step) {
        (_, 0) => acquire(step, "a"),
        (true, 1) => ask(step),
        _ => exit(step, "done"),
    }
}

fn crossed(prompt: &str, _: usize, step: usize, _: &[String]) -> Reply {
    match (prompt.contains("Holder"), step) {
        (true, 0) => acquire(step, "a"),
        (true, 1) => ask(step),
        (true, 2) => acquire(step, "b"),
        (false, 0) => acquire(step, "b"),
        (false, 1) => acquire(step, "a"),
        _ => exit(step, "done"),
    }
}

fn job_is(job: u64, state: &'static str) -> impl Fn(&PsResult) -> bool {
    move |result| {
        result
            .jobs
            .iter()
            .any(|row| row.job == JobId(job) && row.state == state)
    }
}

fn lock<'a>(result: &'a PsResult, name: &str) -> &'a ResourceRow {
    result
        .resources
        .iter()
        .find(|row| row.class == name)
        .unwrap_or_else(|| panic!("no `{name}` in {result:?}"))
}

async fn holder_then_waiter(handle: &Handle) -> PsResult {
    run_task(handle, "holder", CAN, "Holder").await;
    wait_until(handle, job_is(1, "waiting")).await;
    run_task(handle, "waiter", CAN, "Waiter").await;
    wait_until(handle, job_is(2, "blocked")).await
}

async fn answer_the_holder(handle: &Handle) {
    handle
        .call(Call::Reply {
            job: JobId(1),
            text: "yes".to_owned(),
            question: None,
            pid: None,
            public: false,
        })
        .await
        .unwrap();
}

async fn both_end(handle: &Handle) {
    for job in [JobId(1), JobId(2)] {
        let summary = finished(handle.attach(job).await.unwrap()).await;
        assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    }
}

#[tokio::test]
async fn a_job_waits_for_a_lock_and_learns_that_its_holder_ended() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(one_lock);
    let daemon = start(configured(&state, LOCKS), cores).await.unwrap();
    let blocked = holder_then_waiter(&daemon.handle).await;
    assert_eq!(lock(&blocked, "a").holders, [JobId(1)]);
    assert_eq!(lock(&blocked, "a").waiters, [JobId(2)]);
    answer_the_holder(&daemon.handle).await;
    both_end(&daemon.handle).await;
    let answers = actor.last_of("Waiter");
    assert!(
        answers[0].starts_with("acquired (owner_died"),
        "{answers:?}"
    );
    assert!(lock(&ps(&daemon.handle).await, "a").holders.is_empty());
    crash(daemon).await;
    assert_replays(&state);
}

#[tokio::test]
async fn crossed_locks_between_jobs_answer_edeadlk() {
    let state = TempDir::new().unwrap();
    let (cores, actor, _) = titled(crossed);
    let daemon = start(configured(&state, LOCKS), cores).await.unwrap();
    holder_then_waiter(&daemon.handle).await;
    answer_the_holder(&daemon.handle).await;
    both_end(&daemon.handle).await;
    let answers = actor.last_of("Holder");
    assert!(answers[2].starts_with("error: EDEADLK"), "{answers:?}");
    assert_eq!(actor.last_of("Waiter")[0], "acquired");
}

#[tokio::test]
async fn locks_and_their_queue_survive_a_daemon_crash() {
    let state = TempDir::new().unwrap();
    let (cores, _, _) = titled(one_lock);
    let daemon = start(configured(&state, LOCKS), cores).await.unwrap();
    holder_then_waiter(&daemon.handle).await;
    crash(daemon).await;
    let (cores, actor, _) = titled(one_lock);
    let daemon = start(configured(&state, LOCKS), cores).await.unwrap();
    let restored = ps(&daemon.handle).await;
    assert_eq!(lock(&restored, "a").holders, [JobId(1)]);
    assert_eq!(lock(&restored, "a").waiters, [JobId(2)]);
    answer_the_holder(&daemon.handle).await;
    both_end(&daemon.handle).await;
    assert!(actor.last_of("Waiter")[0].starts_with("acquired"));
}
