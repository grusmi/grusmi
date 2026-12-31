use std::fs::{self, File};
use std::io::{BufRead, BufReader as BlockingReader, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use grusmi_abi::{
    Confidentiality, FenceKind, FileFence, HostReport, Isolation, LaunchFailure, Layer, ProbeResult,
};
use grusmi_driver::{
    DriverProcess, LAUNCH_DEADLINE, LaunchRequest, Launcher, RemoteDevice, beside, connect,
};
use grusmi_hal::{DeviceCall, DeviceDriver};
use grusmi_testkit::processes::{Reaped, waits};
use grusmi_testkit::{Target, denying, native_example, require, static_binary};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(20);
const SECOND: Duration = Duration::from_secs(1);

fn program() -> PathBuf {
    static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"))
}

fn runtime() -> PathBuf {
    static_binary("grusmi-launcher", Target::Example("runtime"))
}

fn digest(path: &Path) -> String {
    Sha256::digest(fs::read(path).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn launcher(state: &TempDir) -> Launcher {
    Launcher::new(program(), state.path().join("drivers/empty"))
}

fn request(binary: &Path) -> LaunchRequest {
    LaunchRequest {
        name: "acme.runtime".to_owned(),
        binary: File::open(binary).unwrap(),
        sha256: digest(binary),
        paths: Vec::new(),
        isolation: Isolation::Full,
        egress: false,
    }
}

async fn echo(process: &mut DriverProcess, word: &str) -> String {
    process
        .channel
        .write_all(format!("{word}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    timeout(
        PATIENCE,
        BufReader::new(&mut process.channel).read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    line
}

fn is_gone(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z')),
    }
}

async fn assert_dies(pid: u32) {
    let start = Instant::now();
    while !is_gone(pid) {
        assert!(start.elapsed() < SECOND, "process {pid} is still alive");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn script(dir: &TempDir, body: &str) -> PathBuf {
    let path = dir.path().join("launcher");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn stuck(state: &TempDir) -> PathBuf {
    let waits = waits(&state.path().display().to_string());
    script(state, &format!("echo $$ > pid; {waits}"))
}

#[tokio::test]
async fn a_launched_driver_answers_on_its_channel() {
    let state = TempDir::new().unwrap();
    let launcher = launcher(&state);
    let mut process = launcher.launch(request(&runtime())).await.unwrap();
    assert_ne!(process.fence, FileFence::Open);
    assert!(process.egress.is_none());
    assert_eq!(echo(&mut process, "hello").await, "echo hello\n");
    let name = fs::read(format!("/proc/{}/cmdline", process.pid())).unwrap();
    assert_eq!(name, b"acme.runtime\0");
    let mode = fs::metadata(state.path().join("drivers/empty"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[tokio::test]
async fn no_other_process_of_the_same_user_can_read_a_driver() {
    for kind in [FenceKind::Landlock, FenceKind::MountNamespace] {
        if !require(kind) {
            continue;
        }
        let state = TempDir::new().unwrap();
        let launcher = launcher(&state).with_only(kind);
        let mut process = launcher.launch(request(&runtime())).await.unwrap();
        echo(&mut process, "hello").await;
        assert_eq!(process.memory, Ok(()), "{kind:?}");
        for file in ["mem", "environ", "maps"] {
            let path = format!("/proc/{}/{file}", process.pid());
            let read = File::open(&path).and_then(|mut file| file.read(&mut [0]));
            assert!(read.is_err(), "{kind:?}: {path}");
        }
    }
}

#[tokio::test]
async fn its_log_arrives_line_by_line() {
    let state = TempDir::new().unwrap();
    let launcher = launcher(&state);
    let mut process = launcher.launch(request(&runtime())).await.unwrap();
    echo(&mut process, "hello").await;
    let mut lines = BufReader::new(&mut process.log).lines();
    assert_eq!(
        lines.next_line().await.unwrap().as_deref(),
        Some("the runtime started")
    );
    assert_eq!(
        lines.next_line().await.unwrap().as_deref(),
        Some("echoing hello")
    );
}

#[tokio::test]
async fn a_driver_with_network_gets_its_egress_channel() {
    let state = TempDir::new().unwrap();
    let launcher = launcher(&state);
    let mut wanted = request(&runtime());
    wanted.egress = true;
    let mut process = launcher.launch(wanted).await.unwrap();
    let mut egress = process.egress.take().unwrap();
    process.kill().await;
    let mut rest = Vec::new();
    timeout(PATIENCE, egress.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    assert!(rest.is_empty());
}

#[tokio::test]
async fn closing_the_channel_ends_the_driver_and_says_how() {
    let state = TempDir::new().unwrap();
    let launcher = launcher(&state);
    let mut process = launcher.launch(request(&runtime())).await.unwrap();
    process.channel.shutdown().await.unwrap();
    let ended = timeout(PATIENCE, process.wait()).await.unwrap();
    assert_eq!(ended, "exited with code 0");

    let mut process = launcher.launch(request(&runtime())).await.unwrap();
    process.kill().await;
    assert_eq!(process.wait().await, "killed by signal 9");
}

#[tokio::test]
async fn a_failed_launch_returns_the_layer() {
    let state = TempDir::new().unwrap();
    let launcher = launcher(&state);
    let mut wrong = request(&runtime());
    wrong.sha256 = "0".repeat(64);
    let failure = launcher.launch(wrong).await.unwrap_err();
    assert_eq!(failure.layer, Layer::ExecutableMemory);

    let mut missing = request(&runtime());
    missing.paths = vec!["/srv/grusmi/does-not-exist".into()];
    let failure = launcher.launch(missing).await.unwrap_err();
    assert_eq!(failure.layer, Layer::Filesystem);
    assert!(failure.reason.contains("does-not-exist"), "{failure}");
}

#[tokio::test]
async fn a_missing_launcher_says_where_it_was_expected() {
    let state = TempDir::new().unwrap();
    let expected = beside(&state.path().join("bin/grusmid"));
    assert_eq!(expected, state.path().join("bin/grusmi-launcher"));
    let launcher = Launcher::new(expected.clone(), state.path().join("empty"));
    let failure = launcher.launch(request(&runtime())).await.unwrap_err();
    assert_eq!(failure.layer, Layer::Protocol);
    assert!(
        failure.reason.contains(expected.to_str().unwrap()),
        "{failure}"
    );
}

#[test]
fn a_host_without_threads_says_why_nothing_can_be_launched() {
    let state = TempDir::new().unwrap();
    let program = program();
    let request = request(&runtime());
    let refused = libc::EAGAIN as u32;
    let failure = denying(
        &[(libc::SYS_clone3, refused), (libc::SYS_clone, refused)],
        || {
            let launcher = Launcher::new(program, state.path().join("empty"));
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(launcher.launch(request))
                .unwrap_err()
        },
    );
    assert_eq!(failure.layer, Layer::Protocol);
    assert!(failure.reason.contains("os error 11"), "{failure}");
}

#[tokio::test]
async fn a_launcher_that_ends_without_an_answer_is_a_failure() {
    let state = TempDir::new().unwrap();
    let launcher = Launcher::new(script(&state, "exit 3"), state.path().join("empty"));
    let failure = launcher.launch(request(&runtime())).await.unwrap_err();
    assert_eq!(failure.layer, Layer::Protocol, "{failure}");
}

#[tokio::test]
async fn a_launcher_that_dies_after_its_answer_is_a_failure() {
    let state = TempDir::new().unwrap();
    let answer = r#"{"ready":{"fence":"mount_namespace"}}"#;
    let read_the_request = "dd bs=65536 count=1 of=/dev/null 2>/dev/null";
    let dies = format!("{read_the_request}; printf '{answer}' >&0; kill -9 $$");
    let launcher = Launcher::new(script(&state, &dies), state.path().join("empty"));
    for _ in 0..20 {
        let failure = launcher.launch(request(&runtime())).await.unwrap_err();
        assert_eq!(failure.layer, Layer::Execution, "{failure}");
        assert!(failure.reason.contains("killed by signal 9"), "{failure}");
    }
}

#[tokio::test]
async fn the_launcher_does_not_inherit_the_environment_of_the_daemon() {
    assert!(std::env::var_os("HOME").is_some());
    let state = TempDir::new().unwrap();
    let empty = state.path().join("empty");
    let launcher = Launcher::new(script(&state, "env > environment"), empty.clone());
    launcher.launch(request(&runtime())).await.unwrap_err();
    let environment = fs::read_to_string(empty.join("environment")).unwrap();
    assert!(environment.contains("PWD="), "{environment}");
    assert!(!environment.contains("HOME="), "{environment}");
}

#[tokio::test]
async fn a_launcher_that_never_answers_is_killed_at_the_deadline() {
    let state = TempDir::new().unwrap();
    let empty = state.path().join("empty");
    let launcher = Launcher::new(stuck(&state), empty.clone());
    let request = request(&runtime());
    let launching = tokio::spawn(async move { launcher.launch(request).await.err() });
    let start = Instant::now();
    let pid: u32 = loop {
        assert!(start.elapsed() < LAUNCH_DEADLINE / 2);
        let text = fs::read_to_string(empty.join("pid")).unwrap_or_default();
        match text.trim().parse() {
            Ok(pid) => break pid,
            Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    };
    assert!(!is_gone(pid));
    tokio::time::pause();
    tokio::time::advance(LAUNCH_DEADLINE).await;
    let failure: LaunchFailure = launching.await.unwrap().unwrap();
    assert_eq!(failure.layer, Layer::Protocol);
    assert!(failure.reason.contains("10"), "{failure}");
    assert_dies(pid).await;
}

#[tokio::test]
async fn an_abandoned_launch_leaves_no_process() {
    let state = TempDir::new().unwrap();
    let empty = state.path().join("empty");
    let launcher = Launcher::new(stuck(&state), empty.clone());
    let read = || fs::read_to_string(empty.join("pid")).unwrap_or_default();
    let pid: u32 = tokio::select! {
        _ = launcher.launch(request(&runtime())) => panic!("the launch ended"),
        pid = async {
            loop {
                if let Ok(pid) = read().trim().parse() {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => pid,
    };
    assert_dies(pid).await;
}

#[tokio::test]
async fn dropping_the_process_kills_it() {
    let state = TempDir::new().unwrap();
    let launcher = launcher(&state);
    let process = launcher.launch(request(&runtime())).await.unwrap();
    let pid = process.pid();
    assert!(!is_gone(pid));
    drop(process);
    assert_dies(pid).await;
}

#[tokio::test]
async fn dropping_the_launcher_kills_its_drivers() {
    let state = TempDir::new().unwrap();
    let launcher = launcher(&state);
    let mut process = launcher.launch(request(&runtime())).await.unwrap();
    drop(launcher);
    let ended = timeout(SECOND, process.wait()).await.unwrap();
    assert_eq!(ended, "killed by signal 9");
}

#[tokio::test]
async fn a_driver_outlives_the_runtime_thread_that_asked_for_it() {
    let state = TempDir::new().unwrap();
    let launcher = Arc::new(launcher(&state));
    let asking = Arc::clone(&launcher);
    let handle = tokio::runtime::Handle::current();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    thread::spawn(move || {
        let process = handle.block_on(asking.launch(request(&runtime())));
        assert!(sender.send(process).is_ok());
    });
    let mut process = receiver.await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(echo(&mut process, "still here").await, "echo still here\n");
}

#[tokio::test]
async fn killing_the_parent_leaves_no_driver() {
    let parent = native_example("grusmi-driver", "parent");
    for kind in [FenceKind::Landlock, FenceKind::MountNamespace] {
        if !require(kind) {
            continue;
        }
        let state = TempDir::new().unwrap();
        let mut command = Command::new(&parent);
        command
            .arg(program())
            .arg(state.path().join("empty"))
            .arg(runtime())
            .arg(digest(&runtime()))
            .arg(serde_json::to_string(&kind).unwrap())
            .stdout(Stdio::piped());
        let mut child = Reaped(command.spawn().unwrap());
        let mut line = String::new();
        BlockingReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let pid: u32 = line.trim().parse().unwrap();
        assert!(!is_gone(pid));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_dies(pid).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_launches_at_once_all_answer() {
    let state = TempDir::new().unwrap();
    let launcher = Arc::new(launcher(&state));
    let launches: Vec<_> = (0..16)
        .map(|index| {
            let launcher = Arc::clone(&launcher);
            tokio::spawn(async move {
                let mut process = launcher.launch(request(&runtime())).await.unwrap();
                echo(&mut process, &index.to_string()).await
            })
        })
        .collect();
    for (index, launch) in launches.into_iter().enumerate() {
        assert_eq!(launch.await.unwrap(), format!("echo {index}\n"));
    }
}

fn landlock_works(report: &HostReport) -> bool {
    matches!(
        report.landlock,
        ProbeResult::Works {
            fence: FileFence::Landlock { .. }
        }
    )
}

fn namespace_works(report: &HostReport) -> bool {
    report.mount_namespace
        == ProbeResult::Works {
            fence: FileFence::MountNamespace,
        }
}

fn probe_under(denied: &[(i64, u32)]) -> HostReport {
    let state = TempDir::new().unwrap();
    let program = program();
    denying(denied, || {
        let launcher = Launcher::new(program, state.path().join("empty"));
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(launcher.probe())
    })
}

#[test]
fn the_probe_reports_both_fences() {
    let report = probe_under(&[]);
    if require(FenceKind::Landlock) {
        assert!(landlock_works(&report), "{report:?}");
    }
    if require(FenceKind::MountNamespace) {
        assert!(namespace_works(&report), "{report:?}");
    }
}

#[test]
fn the_probe_names_the_missing_one() {
    let refusal = |result: &ProbeResult| match result {
        ProbeResult::Fails(failure) => failure.clone(),
        works => panic!("{works:?}"),
    };
    let no_landlock = (libc::SYS_landlock_create_ruleset, libc::EOPNOTSUPP as u32);
    let report = probe_under(&[no_landlock]);
    let failure = refusal(&report.landlock);
    assert_eq!(failure.layer, Layer::Filesystem);
    assert!(failure.reason.contains("os error 95"), "{failure}");
    assert!(!failure.reason.contains("namespace"), "{failure}");
    if require(FenceKind::MountNamespace) {
        assert!(namespace_works(&report), "{report:?}");
    }

    let report = probe_under(&[(libc::SYS_mount, libc::EACCES as u32)]);
    let failure = refusal(&report.mount_namespace);
    assert_eq!(failure.layer, Layer::Filesystem);
    assert!(failure.reason.contains("os error 13"), "{failure}");
    assert!(!failure.reason.contains("landlock"), "{failure}");
    if require(FenceKind::Landlock) {
        assert!(landlock_works(&report), "{report:?}");
    }

    let sealed = probe_under(&[(libc::SYS_memfd_create, libc::EACCES as u32)]);
    for result in [&sealed.landlock, &sealed.mount_namespace] {
        assert_eq!(refusal(result).layer, Layer::ExecutableMemory);
    }
}

#[tokio::test]
async fn the_probe_says_where_the_launcher_was_expected() {
    let state = TempDir::new().unwrap();
    let missing = state.path().join("grusmi-launcher");
    let report = Launcher::new(missing.clone(), state.path().join("empty"))
        .probe()
        .await;
    let ProbeResult::Fails(failure) = report.landlock else {
        panic!("{report:?}");
    };
    assert_eq!(failure.layer, Layer::Protocol);
    let expected = missing.to_str().unwrap();
    assert!(failure.reason.contains(expected), "{failure}");
    assert!(failure.reason.contains("os error 2"), "{failure}");
}

#[tokio::test]
async fn a_driver_that_reads_its_input_does_not_touch_its_channel() {
    let (channel, driver_channel) = std::os::unix::net::UnixStream::pair().unwrap();
    let (_egress, driver_egress) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut command = Command::new(native_example("grusmi-driver", "reader"));
    command
        .stdin(Stdio::from(OwnedFd::from(driver_channel)))
        .stdout(Stdio::from(OwnedFd::from(driver_egress)));
    let mut child = Reaped(command.spawn().unwrap());
    drop(command);
    channel.set_nonblocking(true).unwrap();
    let channel = tokio::net::UnixStream::from_std(channel).unwrap();
    let device = RemoteDevice::open(connect(channel).await.unwrap())
        .await
        .unwrap();
    let call = DeviceCall {
        op: "t.read".to_owned(),
        arguments: serde_json::json!({}),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    };
    let answer = timeout(PATIENCE, device.call(&call)).await;
    drop(device);
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(answer.unwrap(), Ok("Ok(0) \"\"".to_owned()));
}
