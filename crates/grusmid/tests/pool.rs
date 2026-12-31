#[path = "support/nodes.rs"]
mod nodes;
#[path = "support/provider.rs"]
mod provider;
mod support;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use grusmi_abi::Confidentiality;
use grusmi_abi::control::{Call, JobStatus};
use grusmi_abi::registry::DriverState;
use grusmi_testkit::denying;
use grusmid::PROCESS_PREFIX;
use nodes::{
    add_node, alive, answers, ask, core, done, entry, freeze, launch, manifest, next_version,
    stopped, view, web,
};
use provider::{Provider, Turn};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::json;
use support::{finished, install_driver, local_core, openai, packaged, ps, run_task, wait_until};
use tempfile::TempDir;
use tokio::time::sleep;
use tracing_subscriber::fmt::MakeWriter;

const TICK: Duration = Duration::from_millis(20);

#[tokio::test]
async fn a_program_runs_on_a_confined_core() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([Turn::Exit("hello")]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let idle = view(handle, "local").await;
    assert_eq!((idle.state, idle.pid), (DriverState::Idle, None));

    assert_eq!(answers(handle, "one").await, "hello");

    let ready = view(handle, "local").await;
    assert_eq!((ready.state, ready.generation), (DriverState::Ready, 1));
    assert!(ready.fence.is_some());
    let pid = ready.pid.unwrap();
    let command = fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap();
    assert!(
        command.starts_with(&format!("{PROCESS_PREFIX}local")),
        "{command:?}"
    );
    stopped(daemon).await;
    assert!(!alive(pid));
}

#[tokio::test]
async fn killing_the_driver_during_a_generation_finishes_the_job() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([Turn::Hang("half an ans"), Turn::Exit("whole")]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let job = run_task(handle, "one", "", "Say it").await;
    provider.hangs().await;

    let pid = view(handle, "local").await.pid.unwrap();
    kill_process(Pid::from_raw(pid as i32).unwrap(), Signal::KILL).unwrap();

    assert_eq!(done(handle, job).await, "whole");
    let after = view(handle, "local").await;
    assert_eq!((after.state, after.generation), (DriverState::Ready, 2));
    assert_ne!(after.pid, Some(pid));
    assert_eq!(provider.asked(), 2);
    stopped(daemon).await;
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        log.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Log;

    fn make_writer(&'a self) -> Log {
        self.clone()
    }
}

fn files_under(folder: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn the_secret_only_travels_to_the_provider() {
    const SECRET: &str = "sk-hunter2-hunter2";
    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(log.clone())
        .finish();
    let _logged = tracing::subscriber::set_default(subscriber);
    let (state, keys) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let key = keys.path().join("key");
    fs::write(&key, format!("{SECRET}\n")).unwrap();
    let provider = Provider::start([Turn::Exit("hello")]).await;
    let file = core("local", provider.port).replacen(
        "[nodes.settings]",
        "secrets = [\"key\"]\n[nodes.settings]",
        1,
    ) + &format!("[secrets.key]\nfrom_file = {key:?}\n");
    let daemon = launch(&state, &file).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;

    answers(handle, "one").await;

    assert!(
        provider.heads()[0].contains(&format!("Bearer {SECRET}"))
            || provider.heads()[0].contains(&format!("bearer {SECRET}")),
        "{:?}",
        provider.heads()
    );
    let pid = view(handle, "local").await.pid.unwrap();
    let command = fs::read(format!("/proc/{pid}/cmdline")).unwrap();
    assert!(!String::from_utf8_lossy(&command).contains(SECRET));
    assert!(fs::read(format!("/proc/{pid}/environ")).is_err());
    let registry = ask(handle, Call::Registry).await.to_string();
    assert!(!registry.contains(SECRET));
    stopped(daemon).await;
    for path in files_under(state.path()) {
        let bytes = fs::read(&path).unwrap();
        let leaks = bytes
            .windows(SECRET.len())
            .any(|window| window == SECRET.as_bytes());
        assert!(!leaks, "{}", path.display());
    }
    let logged = log.0.lock().unwrap_or_else(PoisonError::into_inner);
    assert!(!String::from_utf8_lossy(&logged).contains(SECRET));
}

#[test]
fn without_a_fence_the_node_is_degraded_with_its_layer() {
    support::static_launcher();
    let package = openai();
    let denied = [
        (libc::SYS_landlock_create_ruleset, libc::EOPNOTSUPP as u32),
        (libc::SYS_mount, libc::EACCES as u32),
    ];
    let runs = || async {
        let state = TempDir::new().unwrap();
        let provider = Provider::start([]).await;
        let daemon = launch(&state, &core("local", provider.port)).await;
        let handle = &daemon.handle;
        install_driver(handle, package.clone()).await;
        let job = run_task(handle, "one", "", "Say it").await;
        let summary = finished(handle.attach(job).await.unwrap()).await;
        assert_eq!(summary.status, JobStatus::Failed);
        let degraded = view(handle, "local").await;
        assert_eq!(degraded.state, DriverState::Degraded);
        let reason = degraded.reason.unwrap();
        assert!(reason.starts_with("file system: "), "{reason}");
        assert_eq!(provider.asked(), 0);
        stopped(daemon).await;
    };
    denying(&denied, || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(runs());
    });
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_tree(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}

#[tokio::test]
async fn an_approved_node_keeps_its_digest_and_waits_for_its_driver() {
    let state = TempDir::new().unwrap();
    let before = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/before-e3");
    copy_tree(&before, state.path());
    let daemon = launch(&state, "").await;
    let handle = &daemon.handle;

    let waiting = entry(handle, "cloud").await;
    let missing = "driver \"openai\" is not installed: grusmi driver install <folder>";
    assert_eq!(waiting.degraded.as_deref(), Some(missing));
    assert_eq!(waiting.approved_digest, Some(waiting.digest.clone()));
    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.contains(missing)),
        "{:?}",
        daemon.warnings
    );
    assert!(ps(handle).await.cores.is_empty());

    install_driver(handle, openai()).await;

    wait_until(handle, |result| result.cores.len() == 1).await;
    let ready = entry(handle, "cloud").await;
    assert_eq!(ready.degraded, None);
    assert_eq!(ready.approved_digest, waiting.approved_digest);
    assert_eq!(ready.process.unwrap().state, DriverState::Idle);
    stopped(daemon).await;
}

#[tokio::test]
async fn a_private_name_in_base_url_asks_for_the_exact_line() {
    let state = TempDir::new().unwrap();
    let daemon = launch(&state, "").await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let mut node = manifest(&core("ollama", 1));
    let url = "http://ollama.lan:11434/v1".to_owned();
    node.settings.insert("base_url".to_owned(), url);
    add_node(handle, &node).await;
    let line = "ollama.lan:11434/private";
    let expected = format!("add network = [\"{line}\"] and approve the node again");
    assert_eq!(entry(handle, "ollama").await.degraded, Some(expected));

    node.network = vec![line.to_owned()];
    add_node(handle, &node).await;
    let fixed = entry(handle, "ollama").await;
    assert_eq!(fixed.degraded, None);
    assert!(fixed.process.is_some());
    stopped(daemon).await;
}

#[tokio::test]
async fn an_external_device_offers_its_operations() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([]).await;
    let port = provider.port;
    let url = format!("http://127.0.0.1:{port}/page");
    provider.then(Turn::Call("http.get", json!({ "url": url })));
    provider.then(Turn::Exit("fetched"));
    let host = format!("127.0.0.1:{port}");
    let users = "[users.cli]\ncapabilities = [\"tool:*\"]\n";
    let file = core("local", port) + &web("web", &host) + &web("web-two", &host) + users;
    let daemon = launch(&state, &file).await;
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    install_driver(handle, packaged("grusmi-driver-http", "http")).await;

    let second = entry(handle, "web-two").await;
    assert_eq!(
        second.degraded.as_deref(),
        Some("node `web` already offers the operation `http.get`")
    );
    assert_eq!(second.process, None);
    let job = run_task(handle, "fetch", "http.get", "Load it").await;
    assert_eq!(done(handle, job).await, "fetched");
    let page = provider
        .heads()
        .iter()
        .any(|head| head.starts_with("GET /page"));
    assert!(page, "{:?}", provider.heads());
    assert_eq!(view(handle, "web").await.state, DriverState::Ready);
    stopped(daemon).await;
}

#[tokio::test]
async fn a_node_of_another_class_than_its_driver_is_refused() {
    let state = TempDir::new().unwrap();
    let file = web("web", "example.com").replace("\"http\"", "\"openai\"");
    let daemon = launch(&state, &file).await;
    install_driver(&daemon.handle, openai()).await;
    let refused = entry(&daemon.handle, "web").await;
    assert_eq!(
        refused.degraded.as_deref(),
        Some("driver \"openai\" is of class core and the node is of class device")
    );
    stopped(daemon).await;
}

#[tokio::test]
async fn only_what_changed_gets_a_new_process_after_a_reload() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start((0..4).map(|_| Turn::Exit("hello"))).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    let package = openai();
    install_driver(handle, package.clone()).await;
    answers(handle, "one").await;
    let first = view(handle, "local").await.pid.unwrap();

    let mut other = manifest(&core("other", provider.port));
    other.max_confidentiality = Confidentiality::Public;
    add_node(handle, &other).await;
    wait_until(handle, |result| result.cores.len() == 2).await;
    assert_eq!(view(handle, "local").await.pid, Some(first));

    let mut changed = manifest(&core("other", provider.port));
    changed
        .settings
        .insert("model".to_owned(), "new".to_owned());
    add_node(handle, &changed).await;
    assert_eq!(view(handle, "local").await.pid, Some(first));
    assert_eq!(view(handle, "other").await.generation, 0);

    install_driver(handle, next_version(&package)).await;
    for _ in 0..500 {
        if view(handle, "local").await.pid != Some(first) {
            break;
        }
        sleep(TICK).await;
    }
    let renewed = view(handle, "local").await;
    assert_eq!((renewed.state, renewed.pid), (DriverState::Idle, None));
    answers(handle, "two").await;
    assert_ne!(view(handle, "local").await.pid, Some(first));
    stopped(daemon).await;
    assert!(!alive(first));
}

#[tokio::test]
async fn a_new_driver_version_is_approved_when_the_old_process_is_gone() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([Turn::Exit("hello")]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    let package = openai();
    install_driver(handle, package.clone()).await;
    answers(handle, "one").await;
    let old = view(handle, "local").await.pid.unwrap();
    freeze(old);

    install_driver(handle, next_version(&package)).await;

    assert!(!alive(old), "the old version is alive after the approval");
    stopped(daemon).await;
}

#[tokio::test]
async fn a_new_driver_version_retires_the_old_one_while_a_job_waits() {
    let state = TempDir::new().unwrap();
    let question = Turn::Call("sys_request_human", json!({ "question": "Go on?" }));
    let provider = Provider::start([question]).await;
    let daemon = launch(&state, &core("local", provider.port)).await;
    let handle = &daemon.handle;
    let package = openai();
    install_driver(handle, package.clone()).await;
    let job = run_task(handle, "one", "sys_request_human", "Consult first").await;
    wait_until(handle, |result| {
        result.jobs.iter().any(|row| row.state == "waiting")
    })
    .await;
    let old = view(handle, "local").await.pid.unwrap();

    install_driver(handle, next_version(&package)).await;

    assert!(!alive(old), "the old version is alive after the approval");
    handle.call(Call::Kill { job }).await.unwrap();
    stopped(daemon).await;
}

fn archived(state: &TempDir) -> BTreeSet<String> {
    fs::read_dir(state.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("wal-"))
        .collect()
}

#[tokio::test]
async fn a_new_driver_version_retires_the_log_and_starts() {
    let state = TempDir::new().unwrap();
    let turns = [Turn::Hang("half"), Turn::Hang("half"), Turn::Exit("new")];
    let provider = Provider::start(turns).await;
    let file = core("local", provider.port);
    let package = openai();
    let daemon = launch(&state, &file).await;
    install_driver(&daemon.handle, package.clone()).await;
    run_task(&daemon.handle, "one", "", "Say it").await;
    provider.hangs().await;
    let before = archived(&state).len();
    let pid = view(&daemon.handle, "local").await.pid.unwrap();
    install_driver(&daemon.handle, next_version(&package)).await;
    provider.hangs().await;
    stopped(daemon).await;
    assert!(!alive(pid));

    let daemon = launch(&state, &file).await;

    assert!(
        daemon
            .warnings
            .iter()
            .any(|warning| warning.starts_with("driver `openai` changed since")),
        "{:?}",
        daemon.warnings
    );
    assert_eq!(archived(&state).len(), before + 1);
    assert!(state.path().join("jobs/1/lost.json").exists());
    assert_eq!(answers(&daemon.handle, "two").await, "new");
    stopped(daemon).await;
}

#[tokio::test]
async fn revoking_a_driver_stops_every_node_that_uses_it() {
    let state = TempDir::new().unwrap();
    let provider = Provider::start([Turn::Hang("half"), Turn::Hang("half")]).await;
    let file =
        core("a", provider.port) + &core("b", provider.port) + "[kernel]\nmultiprogramming = 4\n";
    let daemon = launch(&state, &file).await;
    let handle = &daemon.handle;
    let digest = install_driver(handle, openai()).await;
    let mut endings = Vec::new();
    for name in ["one", "two"] {
        let job = run_task(handle, name, "", "Say it").await;
        endings.push(handle.attach(job).await.unwrap());
        provider.hangs().await;
    }
    let pids = [
        view(handle, "a").await.pid.unwrap(),
        view(handle, "b").await.pid.unwrap(),
    ];
    assert!(pids.into_iter().all(alive));

    ask(handle, Call::Revoke { digest }).await;

    assert!(!pids.into_iter().any(alive));
    for name in ["a", "b"] {
        assert_eq!(entry(handle, name).await.process, None);
    }
    for ending in endings {
        assert_eq!(finished(ending).await.status, JobStatus::Failed);
    }
    wait_until(handle, |result| result.cores.is_empty()).await;
    for name in ["a", "b"] {
        assert_eq!(
            entry(handle, name).await.degraded.as_deref(),
            Some("driver \"openai\" is revoked")
        );
    }
    stopped(daemon).await;
}

#[tokio::test]
async fn a_missing_secret_degrades_its_node_and_names_it() {
    let state = TempDir::new().unwrap();
    let file = core("cloud", 1).replacen(
        "[nodes.settings]",
        "secrets = [\"key\"]\n[nodes.settings]",
        1,
    ) + "[secrets.key]\nfrom_env = \"GRUSMI_TEST_POOL_KEY_MISSING\"\n"
        + &local_core();
    let daemon = launch(&state, &file).await;
    install_driver(&daemon.handle, openai()).await;
    assert_eq!(
        entry(&daemon.handle, "cloud").await.degraded.as_deref(),
        Some("node `cloud` needs the secret `key`, which is not available")
    );
    assert_eq!(entry(&daemon.handle, "ollama-small").await.degraded, None);
    stopped(daemon).await;
}
