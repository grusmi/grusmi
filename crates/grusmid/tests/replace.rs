#[path = "support/nodes.rs"]
mod nodes;
#[path = "support/provider.rs"]
mod provider;
mod support;

use std::time::Duration;

use grusmi_abi::control::{Call, JobStatus, JobSummary, PsResult};
use grusmi_abi::registry::DriverState;
use grusmi_abi::{Confidentiality, Dur, JobId, NodeManifest};
use grusmid::Handle;
use nodes::{
    add_node, alive, answers, ask, core, done, entry, freeze, launch, manifest, next_version,
    stopped, view, web,
};
use provider::{Provider, Turn};
use serde_json::json;
use support::{finished, install_driver, openai, packaged, ps, run_task, wait_until};
use tempfile::TempDir;
use tokio::time::sleep;

fn question() -> Turn {
    Turn::Call("sys_request_human", json!({ "question": "Go on?" }))
}

const FETCH: &str = "Program fetch\nCan sys_request_human, http.get on 127.0.0.1\nShare operator with 127.0.0.1\n\nConsult first, into result\nReturn result\n";

async fn asking(handle: &Handle, name: &str, can: &str) -> JobId {
    let can = format!("sys_request_human{can}");
    asking_with(handle, name, &support::task(name, &can, "Consult first")).await
}

async fn asking_with(handle: &Handle, name: &str, source: &str) -> JobId {
    let job = support::run(handle, name, source).await;
    wait_until(handle, |result| {
        result
            .jobs
            .iter()
            .any(|row| row.job == job && row.state == "waiting")
    })
    .await;
    job
}

async fn reply(handle: &Handle, job: JobId) {
    reply_as(handle, job, false).await;
}

async fn reply_as(handle: &Handle, job: JobId, public: bool) {
    let reply = Call::Reply {
        job,
        text: "yes".to_owned(),
        question: None,
        pid: None,
        public,
    };
    handle.call(reply).await.unwrap();
}

async fn linked(handle: &Handle, node: &str) {
    for _ in 0..500 {
        if entry(handle, node).await.process.is_some() {
            return;
        }
        sleep(Duration::from_millis(20)).await;
    }
    panic!("node `{node}` never came back");
}

fn patient(port: u16) -> NodeManifest {
    let mut node = manifest(&core("local", port));
    node.core.as_mut().unwrap().timeout = Dur::from_secs(300);
    node
}

fn dearer(port: u16) -> NodeManifest {
    let mut node = manifest(&core("local", port));
    node.core.as_mut().unwrap().cost.input = 7.0;
    node
}

#[tokio::test]
async fn a_node_that_comes_back_while_a_job_runs_serves_again() {
    let state = TempDir::new().unwrap();
    let holder = Provider::start([question(), Turn::Exit("held")]).await;
    let cloud = Provider::start([Turn::Exit("hello")]).await;
    let daemon = launch(&state, &core("holder", holder.port)).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let node = manifest(&core("local", cloud.port));
    add_node(handle, &node).await;
    let job = asking(handle, "one", "").await;

    let name = node.name.clone();
    ask(handle, Call::NodeRemove { name }).await;
    assert_eq!(ps(handle).await.cores.len(), 2);
    add_node(handle, &node).await;
    reply(handle, job).await;
    assert_eq!(done(handle, job).await, "held");

    linked(handle, "local").await;
    let digest = entry(handle, "holder").await.digest;
    ask(handle, Call::Revoke { digest }).await;
    assert_eq!(answers(handle, "two").await, "hello");
    stopped(daemon).await;
}

#[tokio::test]
async fn a_job_that_waits_for_a_person_goes_on_in_the_new_version_of_its_core() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([question(), Turn::Exit("ok")]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let job = asking(handle, "one", "").await;
    let old = view(handle, "local").await.pid.unwrap();

    add_node(handle, &patient(provider.port)).await;

    assert!(!alive(old));
    reply(handle, job).await;
    assert_eq!(done(handle, job).await, "ok");
    let new = view(handle, "local").await;
    assert_eq!((new.state, new.generation), (DriverState::Ready, 1));
    stopped(daemon).await;
}

#[tokio::test]
async fn an_interrupted_turn_is_retried_in_the_new_version_of_its_driver() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([Turn::Hang("half"), Turn::Exit("whole")]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    let package = openai();
    install_driver(handle, package.clone()).await;
    let job = run_task(handle, "one", "", "Say it").await;
    provider.hangs().await;
    let old = view(handle, "local").await.pid.unwrap();
    freeze(old);

    let approval = install_driver(handle, next_version(&package));
    let watching = async {
        while alive(old) {
            assert_eq!(view(handle, "local").await.pid, None);
            sleep(Duration::from_millis(50)).await;
        }
    };
    let (_, ()) = tokio::join!(approval, async {
        sleep(Duration::from_secs(1)).await;
        watching.await;
    });

    assert!(!alive(old));
    assert_eq!(done(handle, job).await, "whole");
    assert_eq!(provider.asked(), 2);
    stopped(daemon).await;
}

#[tokio::test]
async fn a_turn_without_any_core_left_fails_with_its_reason_and_the_new_version_loads() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([Turn::Hang("half"), Turn::Exit("hello")]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let job = run_task(handle, "one", "", "Say it").await;
    provider.hangs().await;
    let ending = handle.attach(job).await.unwrap();

    add_node(handle, &dearer(provider.port)).await;

    let summary = finished(ending).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        summary.failure.as_deref(),
        Some("no core can run the job: node `local` was withdrawn or changed while it ran")
    );
    assert!(!summary.confidential_failure);
    wait_until(handle, |result| {
        result.cores.iter().any(|row| row.input_cost == 7.0)
    })
    .await;
    assert_eq!(answers(handle, "two").await, "hello");
    stopped(daemon).await;
}

#[tokio::test]
async fn a_job_that_waits_for_a_person_fails_only_when_it_needs_the_core_that_left() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([question()]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let job = asking(handle, "one", "").await;
    let digest = entry(handle, "local").await.digest;
    ask(handle, Call::Revoke { digest }).await;
    let ending = handle.attach(job).await.unwrap();

    reply(handle, job).await;

    let summary = finished(ending).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert!(
        summary
            .failure
            .unwrap()
            .contains("node `local` was withdrawn")
    );
    wait_until(handle, |result| result.cores.is_empty()).await;
    stopped(daemon).await;
}

async fn asked_when_only_a_public_core_stays(is_public: bool) -> JobSummary {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([question(), Turn::Exit("ok")]).await;
    let public = core("open", provider.port).replace(
        "max_confidentiality = \"confidential\"",
        "max_confidentiality = \"public\"",
    );
    let daemon = launch(&state, &(core("local", provider.port) + &public)).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let job = asking(handle, "one", "").await;
    let shown = |result: &PsResult| result.jobs[0].question.clone().unwrap();
    assert_eq!(shown(&ps(handle).await), "Go on?");
    let digest = entry(handle, "local").await.digest;
    ask(handle, Call::Revoke { digest }).await;
    assert_eq!(
        shown(&ps(handle).await),
        grusmi_abi::inbox::question_text("Go on?", true)
    );
    let ending = handle.attach(job).await.unwrap();

    reply_as(handle, job, is_public).await;

    let summary = finished(ending).await;
    assert_eq!(provider.asked(), if is_public { 2 } else { 1 });
    stopped(daemon).await;
    summary
}

#[tokio::test]
async fn a_confidential_reply_never_goes_on_in_the_public_core_that_stays() {
    let summary = asked_when_only_a_public_core_stays(false).await;
    assert_eq!(summary.status, JobStatus::Failed);
    assert_eq!(
        summary.failure.as_deref(),
        Some("no core can run the job: node `local` was withdrawn or changed while it ran")
    );
    assert!(!summary.confidential_failure);
}

#[tokio::test]
async fn a_public_reply_goes_on_in_the_public_core_that_stays() {
    let summary = asked_when_only_a_public_core_stays(true).await;
    assert_eq!(summary.output.as_deref(), Some("ok"), "{summary:?}");
}

#[tokio::test]
async fn a_job_that_waits_for_a_person_survives_a_node_that_leaves_and_comes_back() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([question(), Turn::Exit("ok")]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let node = manifest(&core("cloud", provider.port));
    add_node(handle, &node).await;
    let local = entry(handle, "local").await.digest;
    ask(handle, Call::Revoke { digest: local }).await;
    let job = asking(handle, "one", "").await;

    let name = node.name.clone();
    ask(handle, Call::NodeRemove { name }).await;
    let mut newer = node.clone();
    newer.settings.insert("model".to_owned(), "m2".to_owned());
    add_node(handle, &newer).await;

    reply(handle, job).await;
    assert_eq!(done(handle, job).await, "ok");
    stopped(daemon).await;
}

async fn job_with_a_page(
    state: &TempDir,
    provider: &Provider,
) -> (grusmid::Started, JobId, NodeManifest) {
    let host = format!("127.0.0.1:{}", provider.port);
    let users = "[users.cli]\ncapabilities = [\"tool:*\"]\n";
    let device = web("web", &host);
    let file = core("local", provider.port) + &device + users;
    let daemon = launch(state, &file).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    install_driver(handle, packaged("grusmi-driver-http", "http")).await;
    let job = asking_with(handle, "fetch", FETCH).await;
    (daemon, job, manifest(&device))
}

fn page(provider: &Provider) -> Turn {
    let url = format!("http://127.0.0.1:{}/page", provider.port);
    Turn::Call("http.get", json!({ "url": url }))
}

fn asked_for_the_page(provider: &Provider) -> bool {
    provider
        .heads()
        .iter()
        .any(|head| head.starts_with("GET /page"))
}

#[tokio::test]
async fn a_running_job_uses_the_new_version_of_a_device() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([question()]).await;
    let (daemon, job, mut device) = job_with_a_page(&state, &provider).await;
    let handle = &daemon.handle;
    device
        .settings
        .insert("timeout_secs".to_owned(), "20".to_owned());

    add_node(handle, &device).await;

    provider.then(page(&provider));
    provider.then(Turn::Exit("fetched"));
    reply_as(handle, job, true).await;
    assert_eq!(done(handle, job).await, "fetched");
    assert!(asked_for_the_page(&provider), "{:?}", provider.heads());
    stopped(daemon).await;
}

#[tokio::test]
async fn a_device_that_changes_what_the_kernel_decides_waits_for_the_running_jobs() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([question()]).await;
    let (daemon, job, mut device) = job_with_a_page(&state, &provider).await;
    let handle = &daemon.handle;
    device.max_confidentiality = Confidentiality::Confidential;

    add_node(handle, &device).await;

    provider.then(page(&provider));
    provider.then(Turn::Exit("told"));
    reply_as(handle, job, true).await;
    assert_eq!(done(handle, job).await, "told");
    assert!(!asked_for_the_page(&provider));
    linked(handle, "web").await;
    assert_eq!(view(handle, "web").await.state, DriverState::Idle);
    stopped(daemon).await;
}
