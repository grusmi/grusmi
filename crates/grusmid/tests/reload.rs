mod support;

use std::collections::BTreeMap;
use std::future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use grusmi_abi::control::{Access, Call, Client, JobStatus, Launched, PsResult};
use grusmi_abi::device::Manifest;
use grusmi_abi::{
    Confidentiality, CoreId, CoreProperties, CpuRequest, DriverClass, Isolation, JobId,
    NodeManifest,
};
use grusmi_core::Registry;
use grusmi_hal::{BoxFuture, CoreDriver, CoreStream, Driver, core_manifest, stream_from};
use grusmi_runtime::{CoreSlot, Cores};
use grusmi_sched::default_registry;
use grusmid::{Arguments, Handle, Launch, Observed, start};
use support::{finished, install_program, options, ps, scripted, wait_until, with_file};
use tempfile::TempDir;
use tokio::sync::mpsc::Receiver;

const PROMPT: Duration = Duration::from_secs(1);
const SILENT: &str = "Program silent\n\nReturn \"nothing\"\n";

struct Deaf;

impl Driver for Deaf {
    fn describe(&self) -> Manifest {
        core_manifest("deaf")
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        Box::pin(future::pending())
    }
}

impl CoreDriver for Deaf {
    fn generate(&self, _: CpuRequest) -> CoreStream {
        stream_from(future::pending())
    }
}

fn cloud() -> NodeManifest {
    NodeManifest {
        name: "cloud".to_owned(),
        driver: "openai".to_owned(),
        class: DriverClass::Core,
        max_confidentiality: Confidentiality::Public,
        settings: BTreeMap::from([
            ("base_url".to_owned(), "http://127.0.0.1:9/v1".to_owned()),
            ("model".to_owned(), "m".to_owned()),
        ]),
        secrets: Vec::new(),
        network: Vec::new(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: Some(CoreProperties::default()),
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    }
}

fn with_a_deaf_core() -> Cores {
    let (mut cores, _) = scripted(Vec::new());
    let id = CoreId::new("cloud");
    let mut spec = cores.values().next().unwrap().spec.clone();
    spec.id = id.clone();
    let driver = Arc::new(Deaf);
    cores.insert(id, CoreSlot { spec, driver });
    cores
}

fn operator() -> Client {
    Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    }
}

async fn add_cloud(handle: Handle) {
    let manifest = cloud();
    let approve = Some(manifest.digest());
    let call = Call::NodeAdd {
        manifest: Box::new(manifest),
        approve,
    };
    handle.registry(operator(), call).await.unwrap();
}

async fn run_silent(handle: Handle) -> JobId {
    let call = Call::RunProgram {
        name: "silent".to_owned(),
        digest: None,
        arguments: BTreeMap::new(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = handle.registry(operator(), call).await.unwrap();
    serde_json::from_value::<Launched>(launched).unwrap().job
}

async fn promptly(handle: &Handle) -> PsResult {
    tokio::time::timeout(PROMPT, ps(handle))
        .await
        .expect("the daemon did not answer in time")
}

fn online(result: &PsResult, name: &str) -> Option<bool> {
    result
        .cores
        .iter()
        .find(|core| core.id.0 == name)
        .map(|core| core.online)
}

#[tokio::test]
async fn the_daemon_answers_while_it_probes_a_new_node() {
    let state = TempDir::new().unwrap();
    let daemon = start(options(state.path()), with_a_deaf_core())
        .await
        .unwrap();
    add_cloud(daemon.handle.clone()).await;

    let result = promptly(&daemon.handle).await;

    assert!(online(&result, "cloud").is_some(), "{result:?}");
}

#[tokio::test]
async fn the_daemon_starts_while_it_probes_and_then_knows_which_node_is_down() {
    let state = TempDir::new().unwrap();
    let mut settings = with_file(&state, "");
    settings.file.nodes.push(cloud());
    let before = Instant::now();
    let daemon = start(settings, with_a_deaf_core()).await.unwrap();
    assert!(before.elapsed() < Duration::from_secs(3));

    promptly(&daemon.handle).await;

    let result = wait_until(&daemon.handle, |result| {
        online(result, "cloud") == Some(false)
    })
    .await;
    assert_eq!(online(&result, "ollama-small"), Some(true));
}

fn stalling(stalled: Arc<AtomicBool>) -> Registry {
    let mut registry = default_registry();
    registry.register_admission("fifo", move |params| {
        if stalled.swap(false, Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(2));
        }
        default_registry().admission("fifo", params)
    });
    registry
}

#[tokio::test]
async fn the_daemon_answers_while_it_reloads_and_keeps_what_was_asked_meanwhile() {
    let state = TempDir::new().unwrap();
    let stalled = Arc::new(AtomicBool::new(false));
    let mut settings = options(state.path());
    settings.registry = Arc::new(stalling(Arc::clone(&stalled)));
    let daemon = start(settings, with_a_deaf_core()).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, SILENT).await;
    let first = run_silent(handle.clone()).await;
    stalled.store(true, Ordering::SeqCst);
    let added = tokio::spawn(add_cloud(handle.clone()));
    tokio::time::sleep(Duration::from_millis(300)).await;

    let result = promptly(handle).await;

    assert_eq!(online(&result, "cloud"), None, "{result:?}");
    assert_eq!(result.jobs.len(), 1);
    assert_eq!(
        finished(handle.attach(first).await.unwrap()).await.job,
        first
    );
    assert!(!added.is_finished());
    let second = tokio::spawn(run_silent(handle.clone()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    promptly(handle).await;
    added.await.unwrap();
    assert!(online(&promptly(handle).await, "cloud").is_some());
    let second = second.await.unwrap();
    assert_ne!(first, second);
    let summary = finished(handle.attach(second).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done);
}

const HELLO: &str =
    "Program hello\nInput who: a person\n\nGreet {who} warmly, into greeting\nReturn greeting\n";

fn caller() -> Client {
    Client {
        uid: 1000,
        exe: Some("/usr/bin/caller".to_owned()),
    }
}

fn greet(who: &str) -> Launch {
    Launch {
        program: "hello".to_owned(),
        digest: support::compile(HELLO).unwrap().digest(),
        arguments: Arguments::Text([("who".to_owned(), who.to_owned())].into()),
        request_id: who.to_owned(),
        public: Vec::new(),
        confidential: Vec::new(),
    }
}

async fn ends(events: &mut Receiver<Observed>, expected: usize) -> Vec<(JobId, JobStatus)> {
    let mut seen = Vec::new();
    while seen.len() < expected {
        let next = tokio::time::timeout(Duration::from_secs(20), events.recv()).await;
        if let Observed::Finished(summary) = next.unwrap().unwrap() {
            seen.push((summary.job, summary.status));
        }
    }
    seen.sort_by_key(|(job, _)| *job);
    seen
}

#[tokio::test]
async fn a_reload_archives_the_finished_jobs_and_never_ends_them_twice() {
    let state = TempDir::new().unwrap();
    let settings = with_file(&state, "[kernel]\nmultiprogramming = 1\n");
    let daemon = start(settings, with_a_deaf_core()).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, SILENT).await;
    install_program(handle, HELLO).await;
    let Client { uid, exe } = caller();
    let allow = Call::Allow {
        program: "hello".to_owned(),
        uid,
        exe,
        access: Access::Launch,
    };
    handle.call(allow).await.unwrap();
    let mut events = handle.subscribe(caller()).await.unwrap();
    let running = handle.launch(caller(), greet("Ana")).await.unwrap();
    let queued = handle.launch(caller(), greet("Eva")).await.unwrap();
    for job in [queued, running] {
        handle.cancel(caller(), job).await.unwrap();
    }
    let killed = [(running, JobStatus::Killed), (queued, JobStatus::Killed)];
    assert_eq!(ends(&mut events, 2).await, killed);
    let operated = run_silent(handle.clone()).await;
    finished(handle.attach(operated).await.unwrap()).await;

    add_cloud(handle.clone()).await;

    assert!(online(&promptly(handle).await, "cloud").is_some());
    assert!(promptly(handle).await.jobs.is_empty());
    for (job, status) in killed {
        let summary = finished(handle.wait(caller(), job).await.unwrap()).await;
        assert_eq!((summary.job, summary.status), (job, status));
        let standing = handle.status(caller(), job).await.unwrap();
        assert_eq!(standing.status, Some(status));
    }
    assert_eq!(handle.launch(caller(), greet("Ana")).await, Ok(running));
    let next = handle.launch(caller(), greet("Leo")).await.unwrap();
    handle.cancel(caller(), next).await.unwrap();
    assert_eq!(ends(&mut events, 1).await, [(next, JobStatus::Killed)]);
}
