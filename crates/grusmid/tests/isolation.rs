mod support;

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use clap::Parser;
use grusmi_abi::control::Call;
use grusmi_abi::{FenceKind, HostReport, ProbeResult};
use grusmi_cli::{Cli, Context, Environment, execute};
use grusmi_testkit::processes::waits;
use grusmi_testkit::require;
use grusmid::{launch, start};
use serde_json::{Value, json};
use support::{installed, options, ps, scripted, static_launcher};
use tempfile::TempDir;
use tokio::time::timeout;

fn assert_works(report: &HostReport) {
    for (kind, result) in [
        (FenceKind::Landlock, &report.landlock),
        (FenceKind::MountNamespace, &report.mount_namespace),
    ] {
        if require(kind) {
            assert!(matches!(result, ProbeResult::Works { .. }), "{report:?}");
        }
    }
}

async fn doctor(home: &Path, socket: &Path, daemon: Option<PathBuf>) -> Vec<Value> {
    let cli = Cli::try_parse_from(["grusmi", "--json", "doctor"]).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: Environment {
            runtime_dir: Some(home.join("run")),
            home: Some(home.to_path_buf()),
            daemon,
            ..Environment::default()
        },
        answers: None,
        socket: socket.to_path_buf(),
        json: true,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut io::empty(),
    };
    let _ = execute(cli.command, context, &mut out, &mut io::sink()).await;
    let value: Value = serde_json::from_slice(&out).unwrap();
    let checks = value["checks"].as_array().unwrap().iter();
    checks
        .filter(|check| check["name"].as_str().unwrap().starts_with("isolation"))
        .cloned()
        .collect()
}

#[tokio::test]
async fn the_daemon_measures_its_own_isolation() {
    let state = TempDir::new().unwrap();
    let mut options = options(state.path());
    options.launcher = static_launcher();
    let daemon = start(options, scripted(Vec::new()).0).await.unwrap();
    let answer = daemon.handle.call(Call::Isolation).await.unwrap();
    assert_works(&serde_json::from_value(answer).unwrap());
    daemon.handle.stop();
}

#[tokio::test]
async fn measuring_the_isolation_does_not_stop_the_daemon() {
    let state = TempDir::new().unwrap();
    let slow = state.path().join("slow-launcher");
    let started = state.path().join("started");
    let script = format!(
        "#!/bin/sh\necho > {started:?}\n{}\n",
        waits(&state.path().display().to_string())
    );
    fs::write(&slow, script).unwrap();
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o700)).unwrap();
    let mut options = options(state.path());
    options.launcher = slow;
    let daemon = start(options, scripted(Vec::new()).0).await.unwrap();
    tokio::select! {
        answer = daemon.handle.call(Call::Isolation) => panic!("{answer:?}"),
        () = async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            timeout(Duration::from_secs(5), ps(&daemon.handle)).await.unwrap();
        } => {}
    }
    daemon.handle.stop();
}

#[tokio::test]
async fn doctor_asks_the_daemon_when_it_runs() {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let service = launch(options(state.path()), &socket, scripted(Vec::new()).0)
        .await
        .unwrap();
    let (_folder, program) = installed(true);
    let checks = doctor(state.path(), &socket, Some(program)).await;
    let detail = checks[0]["detail"].as_str().unwrap();
    assert!(detail.contains("/nonexistent/grusmi-launcher"), "{detail}");
    assert_eq!(checks[0]["status"], json!("fail"));
    service.stop().await.unwrap();
}

#[tokio::test]
async fn doctor_checks_the_host_without_a_daemon() {
    let home = TempDir::new().unwrap();
    let socket = home.path().join("grusmi.sock");
    let (_folder, program) = installed(true);
    let checks = doctor(home.path(), &socket, Some(program)).await;
    let names: Vec<_> = checks.iter().map(|check| &check["name"]).collect();
    assert_eq!(names, ["isolation", "isolation files"]);
    for check in &checks {
        assert_eq!(check["status"], json!("ok"), "{check}");
    }
    assert_eq!(
        doctor(home.path(), &socket, None).await,
        Vec::<Value>::new()
    );
}

#[test]
fn check_host_prints_the_report_and_leaves_nothing() {
    for with_launcher in [true, false] {
        let (folder, program) = installed(with_launcher);
        let temporary = folder.path().join("tmp");
        fs::create_dir(&temporary).unwrap();
        let output = Command::new(&program)
            .arg("--check-host")
            .env("TMPDIR", &temporary)
            .env("HOME", folder.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let report: HostReport = serde_json::from_slice(&output.stdout).unwrap();
        if with_launcher {
            assert_works(&report);
        } else {
            let ProbeResult::Fails(failure) = &report.landlock else {
                panic!("{report:?}");
            };
            assert!(failure.reason.contains("grusmi-launcher"), "{failure}");
        }
        assert_eq!(fs::read_dir(&temporary).unwrap().count(), 0);
        assert!(!folder.path().join(".local").exists());
    }
}
