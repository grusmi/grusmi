mod support;

use std::path::Path;
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::control::{
    Call, Client, JobStatus, Launched, OBSERVER_BEHIND, Outcome, Response, ServerLine,
};
use grusmi_runtime::Cores;
use grusmid::{Handle, launch};
use serde_json::json;
use support::{Reply, calls, exit, install_program, pool, ps, wait_until, with_file};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const CALLS: usize = 200;
const TURNS: usize = 4;
const NOISY: &str = "Program noisy\nCan fs.read\n\nOpen a lot, into a\nReturn a\n";
const SILENT: &str = "Program silent\n\nReturn \"nothing\"\n";

fn read_a_lot(_: &str, _: usize, step: usize, _: &[String]) -> Reply {
    if step >= CALLS * TURNS {
        return exit(step, "read");
    }
    let read = ("fs.read", json!({ "path": "a.txt" }));
    calls(step, vec![read; CALLS])
}

fn configuration(root: &Path) -> String {
    format!(
        "[[nodes]]\nname = \"wide\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"m\"\n[nodes.core]\ncontext_window = 1000000\n\n[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {root:?}\n"
    )
}

fn operator() -> Client {
    Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    }
}

async fn run(handle: &Handle, program: &str) -> JobId {
    let call = Call::RunProgram {
        name: program.to_owned(),
        digest: None,
        arguments: Default::default(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = handle.registry(operator(), call).await.unwrap();
    serde_json::from_value::<Launched>(launched).unwrap().job
}

fn cores(file: &str) -> (Cores, std::sync::Arc<support::Pool>) {
    pool(file, read_a_lot)
}

async fn subscribe(socket: &Path, request: &str) -> UnixStream {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    stream
}

async fn last_answer(stream: UnixStream) -> (usize, Response) {
    let mut lines = BufReader::new(stream).lines();
    let mut events = 0;
    loop {
        let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line())
            .await
            .expect("the observer was never closed")
            .unwrap()
            .expect("the observer was closed without a reason");
        match ServerLine::parse(&line).unwrap() {
            ServerLine::Response(response) => return (events, response),
            _ => events += 1,
        }
    }
}

fn refusal(response: Response) -> String {
    let Outcome::Error(error) = response.outcome else {
        panic!("the observer kept up: {response:?}");
    };
    assert_eq!(error.code, OBSERVER_BEHIND, "{error:?}");
    error.message
}

#[tokio::test]
async fn an_attached_client_that_stops_reading_is_closed_and_the_job_goes_on() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("a.txt"), "a").unwrap();
    let socket = state.path().join("grusmi.sock");
    let file = configuration(root.path());
    let (cores, pool) = cores(&file);
    pool.hold("Program noisy");
    let service = launch(with_file(&state, &file), &socket, cores)
        .await
        .unwrap();
    let handle = &service.handle;
    install_program(handle, NOISY).await;
    let job = run(handle, "noisy").await;
    let stuck = subscribe(
        &socket,
        r#"{"jsonrpc":"2.0","id":1,"method":"attach","params":{"job":1}}"#,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let waited = handle.attach(job).await.unwrap();
    pool.release("Program noisy");

    let result = wait_until(handle, |result| result.jobs[0].state == "done").await;

    assert_eq!(result.jobs[0].state, "done");
    let (events, response) = last_answer(stuck).await;
    assert!(events < 2 * CALLS * TURNS, "{events}");
    let message = refusal(response);
    assert!(message.contains("grusmi job watch 1"), "{message}");
    assert!(waited.done.await.is_err());
}

#[tokio::test]
async fn waiting_for_a_noisy_job_gives_its_summary() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("a.txt"), "a").unwrap();
    let socket = state.path().join("grusmi.sock");
    let file = configuration(root.path());
    let (cores, pool) = cores(&file);
    pool.hold("Program noisy");
    let service = launch(with_file(&state, &file), &socket, cores)
        .await
        .unwrap();
    let handle = &service.handle;
    install_program(handle, NOISY).await;
    let job = run(handle, "noisy").await;
    let summary = handle.wait(operator(), job).await.unwrap();
    pool.release("Program noisy");
    let summary = tokio::time::timeout(Duration::from_secs(20), summary)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    let again = handle.wait(operator(), job).await.unwrap().await.unwrap();
    assert_eq!(again, summary);
}

#[tokio::test]
async fn a_watcher_of_every_job_that_stops_reading_is_closed() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let (cores, _) = cores("");
    let service = launch(with_file(&state, ""), &socket, cores).await.unwrap();
    let handle = &service.handle;
    install_program(handle, SILENT).await;
    let stuck = subscribe(&socket, r#"{"jsonrpc":"2.0","id":1,"method":"watch"}"#).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let jobs = 1000;
    for _ in 0..jobs {
        run(handle, "silent").await;
    }
    let (events, response) = last_answer(stuck).await;
    assert!(events < 2 * jobs, "{events}");
    let message = refusal(response);
    assert!(message.contains("grusmi job watch"), "{message}");
    assert_eq!(ps(handle).await.jobs.len(), jobs);
}
