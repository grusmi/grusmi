mod support;

use std::time::Duration;

use grusmi_abi::control::{Call, JobStatus, JobSummary};
use grusmi_abi::{CpuError, JobId};
use grusmid::{Handle, start};
use support::{
    Reply, assert_replays, exit, finished, install_program, operator, pool, ps, run_task,
    wait_until, with_files, write,
};
use tempfile::TempDir;

const BRIEF: &str =
    "Program brief\nInput report (public): x\n\nSum up {report}, into summary\nReturn summary\n";
const ONE_TURN_QUANTUM: &str = "[kernel]\nquantum_turns = 1\n";

fn big(window: u64, extra: &str) -> String {
    format!(
        "[[nodes]]\nname = \"big\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"big\"\n[nodes.core]\nsize = \"large\"\nconcurrency = 1\ncontext_window = {window}\ncost = {{ input = 3.0, output = 6.0, cached_input = 0.3 }}\n{extra}\n"
    )
}

fn small(concurrency: u32, window: u64) -> String {
    format!(
        "[[nodes]]\nname = \"small\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"small\"\n[nodes.core]\nconcurrency = {concurrency}\ncontext_window = {window}\n\n"
    )
}

async fn until(done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the cores never served the expected turns");
}

async fn outcome(handle: &Handle, job: u64) -> JobSummary {
    finished(handle.attach(JobId(job)).await.unwrap()).await
}

fn warm(prompt: &str, _: usize, step: usize, _: &[String]) -> Reply {
    if !prompt.contains("Warm") {
        return exit(step, "released");
    }
    match step {
        0 => write(step, "a.txt", "a"),
        1 => write(step, "b.txt", "b"),
        2 => write(step, "c.txt", "c"),
        _ => exit(step, "done"),
    }
}

async fn warm_turns(cache: &str) -> Vec<String> {
    let state = TempDir::new().unwrap();
    let file = big(200_000, cache) + &small(1, 32_768) + ONE_TURN_QUANTUM;
    let (cores, pool) = pool(&file, warm);
    pool.hold("Hold");
    pool.hold("Warm");
    let daemon = start(with_files(&state, &file), cores).await.unwrap();
    run_task(&daemon.handle, "hold", "", "Hold").await;
    until(|| pool.served("Hold") == [("small".to_owned(), 0)]).await;
    run_task(&daemon.handle, "warm", "fs.write", "Warm").await;
    until(|| pool.served("Warm") == [("big".to_owned(), 0)]).await;
    pool.release("Hold");
    assert_eq!(outcome(&daemon.handle, 1).await.status, JobStatus::Done);
    pool.release("Warm");
    assert_eq!(outcome(&daemon.handle, 2).await.status, JobStatus::Done);
    assert_replays(&state);
    pool.served("Warm")
        .into_iter()
        .map(|(core, _)| core)
        .collect()
}

#[tokio::test]
async fn a_warm_prompt_cache_keeps_the_process_on_its_core() {
    assert_eq!(
        warm_turns("cache = { kind = \"implicit\", ttl = \"5m\" }\n").await,
        ["big", "big", "big", "big"]
    );
}

#[tokio::test]
async fn without_a_cache_the_process_moves_to_the_cheaper_core() {
    assert_eq!(warm_turns("").await, ["big", "small", "small", "small"]);
}

fn long(prompt: &str, _: usize, step: usize, _: &[String]) -> Reply {
    let size = prompt
        .split("size ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|number| number.parse().ok())
        .unwrap_or(0);
    match step {
        0 => write(step, "long.txt", &"z".repeat(size)),
        _ => exit(step, "done"),
    }
}

#[tokio::test]
async fn a_conversation_that_outgrows_the_small_core_moves_to_the_big_one() {
    let state = TempDir::new().unwrap();
    let file = big(200_000, "") + &small(2, 16_000);
    let (cores, pool) = pool(&file, long);
    let daemon = start(with_files(&state, &file), cores).await.unwrap();
    run_task(&daemon.handle, "long", "fs.write", "Long size 80000").await;
    assert_eq!(outcome(&daemon.handle, 1).await.status, JobStatus::Done);
    assert_eq!(
        pool.served("Long"),
        [("small".to_owned(), 0), ("big".to_owned(), 1)]
    );
    assert_replays(&state);
}

#[tokio::test]
async fn a_conversation_that_fits_no_core_fails_the_job_and_says_why() {
    let state = TempDir::new().unwrap();
    let file = big(18_000, "") + &small(2, 16_000);
    let (cores, _) = pool(&file, long);
    let daemon = start(with_files(&state, &file), cores).await.unwrap();
    run_task(&daemon.handle, "long", "fs.write", "Long size 100000").await;
    let summary = outcome(&daemon.handle, 1).await;
    assert_eq!(summary.status, JobStatus::Failed);
    let failure = summary.failure.unwrap_or_default();
    assert!(
        failure.starts_with("line 4: the conversation (~")
            && failure.ends_with("tokens) does not fit the context window of any capable core"),
        "{failure}"
    );
    assert_replays(&state);
}

fn plan(_: &str, _: usize, step: usize, _: &[String]) -> Reply {
    exit(step, "planned")
}

#[tokio::test]
async fn a_core_down_at_startup_is_offline_before_the_first_turn() {
    let state = TempDir::new().unwrap();
    let file = big(200_000, "") + &small(2, 32_768);
    let (cores, pool) = pool(&file, plan);
    pool.set_online("small", false);
    let daemon = start(with_files(&state, &file), cores).await.unwrap();
    let pool_rows = ps(&daemon.handle).await.cores;
    let online: Vec<(String, bool)> = pool_rows
        .iter()
        .map(|row| (row.id.0.clone(), row.online))
        .collect();
    assert_eq!(
        online,
        [("big".to_owned(), true), ("small".to_owned(), false)]
    );
    run_task(&daemon.handle, "plan", "", "Plan").await;
    assert_eq!(outcome(&daemon.handle, 1).await.status, JobStatus::Done);
    assert_eq!(pool.served("Plan"), [("big".to_owned(), 0)]);
    assert_replays(&state);
}

#[tokio::test]
async fn a_job_with_no_core_waits_until_one_comes_back() {
    let state = TempDir::new().unwrap();
    let file = big(200_000, "") + &small(2, 32_768);
    let (cores, pool) = pool(&file, plan);
    pool.set_online("big", false);
    pool.set_online("small", false);
    let daemon = start(with_files(&state, &file), cores).await.unwrap();
    run_task(&daemon.handle, "plan", "", "Plan").await;
    wait_until(&daemon.handle, |result| {
        result
            .jobs
            .first()
            .is_some_and(|row| row.state == "no core")
    })
    .await;
    assert!(pool.served("Plan").is_empty());
    pool.set_online("small", true);
    assert_eq!(outcome(&daemon.handle, 1).await.status, JobStatus::Done);
    assert_eq!(pool.served("Plan"), [("small".to_owned(), 0)]);
    assert_replays(&state);
}

async fn brief(handle: &Handle, job: u64, length: usize) -> JobSummary {
    let launched = handle
        .registry(
            operator(),
            Call::RunProgram {
                name: "brief".to_owned(),
                digest: None,
                arguments: [("report".to_owned(), "x".repeat(length))].into(),
                confidential: Vec::new(),
                request_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(launched["job"], job);
    outcome(handle, job).await
}

fn counted(prompt: &str, _: usize, step: usize, _: &[String]) -> Reply {
    let mut response = exit(step, "a summary")?;
    response.usage.input = if prompt.len() > 80_000 { 30_000 } else { 900 };
    Ok(response)
}

#[tokio::test]
async fn a_discarded_turn_comes_back_from_the_log() {
    let state = TempDir::new().unwrap();
    let file = small(1, 32_768) + &big(200_000, "");
    let (cores, pool) = pool(&file, counted);
    let daemon = start(with_files(&state, &file), cores).await.unwrap();
    install_program(&daemon.handle, BRIEF).await;
    for (job, length) in [(1, 500), (2, 81_190)] {
        let summary = brief(&daemon.handle, job, length).await;
        assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    }
    assert_eq!(pool.cores_serving(|_| true), ["small", "small", "big"]);
    assert_replays(&state);
}

fn too_long(_: &str, _: usize, _: usize, _: &[String]) -> Reply {
    Err(CpuError::PromptTooLong {
        reason: "http 400: exceeds the available context size".to_owned(),
    })
}

#[tokio::test]
async fn a_prompt_refused_by_its_size_is_sent_once_and_comes_back_from_the_log() {
    let state = TempDir::new().unwrap();
    let file = small(1, 32_768);
    let (cores, pool) = pool(&file, too_long);
    let daemon = start(with_files(&state, &file), cores).await.unwrap();
    install_program(&daemon.handle, BRIEF).await;
    let summary = brief(&daemon.handle, 1, 50_000).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        summary.failure.as_deref(),
        Some(
            "line 4: {report} needs more than 32768 tokens and the largest core allowed here takes 29491"
        )
    );
    assert_eq!(pool.cores_serving(|_| true), ["small"]);
    assert_replays(&state);
}
