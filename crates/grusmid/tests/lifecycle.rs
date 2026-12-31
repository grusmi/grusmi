mod support;

use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::panic;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::Barrier;
use std::thread;
use std::time::Duration;

use clap::Parser;
use grusmi_cli::{Cli, Context, Environment, ErrorCode, Failure, execute};
use grusmi_testkit::processes::{Reaped, waits};
use serde_json::{Value, json};
use tempfile::TempDir;

struct Machine {
    dir: TempDir,
    environment: Environment,
}

impl Machine {
    fn new() -> Machine {
        let dir = TempDir::new().unwrap();
        let environment = Environment {
            runtime_dir: Some(dir.path().join("run")),
            home: Some(dir.path().to_path_buf()),
            daemon: Some(PathBuf::from(env!("CARGO_BIN_EXE_grusmid"))),
            ..Environment::default()
        };
        Machine { dir, environment }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    fn socket(&self) -> PathBuf {
        self.path("run/grusmi/grusmi.sock")
    }

    fn pid_file(&self) -> PathBuf {
        self.path(".local/share/grusmi/grusmid.pid")
    }

    fn configure(&self, text: &str) {
        let config = self.path(".config/grusmi/daemon.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(config, text).unwrap();
    }

    async fn grusmi(&self, args: &[&str]) -> (Result<u8, Failure>, String) {
        self.grusmi_at(&self.socket(), args).await
    }

    async fn grusmi_at(&self, socket: &Path, args: &[&str]) -> (Result<u8, Failure>, String) {
        let cli =
            Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
        let mut out = Vec::new();
        let context = Context {
            environment: self.environment.clone(),
            answers: None,
            socket: socket.to_path_buf(),
            json: cli.json,
            terminal: false,
            display: grusmi_cli::Display::default(),
            input: &mut io::empty(),
        };
        let result = execute(cli.command, context, &mut out, &mut io::sink()).await;
        (result, String::from_utf8(out).unwrap())
    }

    async fn json(&self, args: &[&str]) -> Value {
        let args: Vec<&str> = ["--json"].into_iter().chain(args.iter().copied()).collect();
        let (result, out) = self.grusmi(&args).await;
        assert!(result.is_ok(), "{args:?}: {result:?}");
        serde_json::from_str(&out).unwrap()
    }
}

fn is_a_daemon(pid: &str) -> bool {
    fs::read_link(format!("/proc/{pid}/exe"))
        .is_ok_and(|program| program == Path::new(env!("CARGO_BIN_EXE_grusmid")))
}

fn daemons_of(folder: &Path) -> Vec<String> {
    let folder = folder.as_os_str().as_bytes();
    let names_the_folder = |file: String| {
        fs::read(file).is_ok_and(|text| text.windows(folder.len()).any(|part| part == folder))
    };
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|process| process.file_name().into_string().ok())
        .filter(|pid| is_a_daemon(pid))
        .filter(|pid| {
            names_the_folder(format!("/proc/{pid}/cmdline"))
                || names_the_folder(format!("/proc/{pid}/environ"))
        })
        .collect()
}

impl Drop for Machine {
    fn drop(&mut self) {
        for signal in ["-TERM", "-KILL"] {
            let daemons = daemons_of(self.dir.path());
            for pid in &daemons {
                let _ = Process::new("kill").args([signal, pid]).status();
            }
            for _ in 0..500 {
                if !daemons.iter().any(|pid| is_a_daemon(pid)) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[tokio::test]
async fn start_on_a_fresh_machine_creates_the_configuration_and_answers() {
    let machine = Machine::new();
    let (result, out) = machine.grusmi(&["daemon", "start"]).await;
    assert_eq!(result, Ok(0), "{out}");
    for path in [".config/grusmi/daemon.toml", ".local/share/grusmi/files"] {
        let path = machine.path(path);
        assert!(path.exists(), "{}", path.display());
        assert!(
            out.contains(&format!("created {}", path.display())),
            "{out}"
        );
    }
    assert!(out.contains("http://localhost:11434/v1"), "{out}");
    assert!(out.contains("grusmid is running (pid "), "{out}");
    let nodes = machine.json(&["node", "list"]).await;
    let states: Vec<(&str, &str)> = nodes["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| {
            (
                node["name"].as_str().unwrap(),
                node["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        states,
        [("files", "approved"), ("ollama-small", "approved")]
    );
    let log = || fs::read_to_string(machine.path(".local/share/grusmi/grusmid.log")).unwrap();
    until(|| log().contains("grusmid is ready"));
    let log = log();
    assert!(!log.contains('\x1b'), "{log:?}");
}

#[tokio::test]
async fn a_test_that_fails_leaves_no_daemon_even_without_a_pid_file() {
    let machine = Machine::new();
    let daemon = machine.json(&["daemon", "start"]).await["pid"].clone();
    until(|| machine.pid_file().exists());
    fs::remove_file(machine.pid_file()).unwrap();
    let failed = thread::spawn(move || {
        let _machine = machine;
        panic::resume_unwind(Box::new(()))
    });
    assert!(failed.join().is_err());
    assert!(!is_a_daemon(&daemon.to_string()), "{daemon}");
}

#[tokio::test]
async fn starting_twice_keeps_the_same_daemon() {
    let machine = Machine::new();
    let first = machine.json(&["daemon", "start"]).await;
    let second = machine.json(&["daemon", "start"]).await;
    assert_eq!(first["pid"], second["pid"]);
    assert_eq!(first["started"], json!(true));
    assert_eq!(second["started"], json!(false));
    assert_eq!(second["created"], json!([]));
    assert_eq!(first["schema"], json!(1));
}

#[tokio::test]
async fn an_existing_configuration_is_not_touched() {
    let machine = Machine::new();
    machine.configure("[kernel]\nmultiprogramming = 3\n");
    let started = machine.json(&["daemon", "start"]).await;
    assert_eq!(started["created"], json!([]));
    assert_eq!(
        fs::read_to_string(machine.path(".config/grusmi/daemon.toml")).unwrap(),
        "[kernel]\nmultiprogramming = 3\n"
    );
    assert!(!machine.path(".local/share/grusmi/files").exists());
}

#[tokio::test]
async fn a_daemon_that_cannot_start_reports_its_log() {
    let machine = Machine::new();
    machine.configure("[kernel]\nmultiprogramming = 0\n");
    let (result, _) = machine.grusmi(&["daemon", "start"]).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Daemon);
    assert!(
        failure.message.contains("multiprogramming"),
        "{}",
        failure.message
    );
    assert!(!machine.pid_file().exists());
}

#[tokio::test]
async fn stop_ends_the_daemon_and_removes_the_pid_file() {
    let machine = Machine::new();
    machine.json(&["daemon", "start"]).await;
    let (result, out) = machine.grusmi(&["daemon", "stop"]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(!machine.pid_file().exists());
    assert!(!machine.socket().exists());
    let (result, _) = machine.grusmi(&["daemon", "stop"]).await;
    assert_eq!(result.unwrap_err().code, ErrorCode::NoDaemon);
}

#[tokio::test]
async fn a_stale_pid_file_never_signals_another_process() {
    let machine = Machine::new();
    let mut bystander = Reaped(Process::new("sleep").arg("30").spawn().unwrap());
    fs::create_dir_all(machine.pid_file().parent().unwrap()).unwrap();
    for pid in [
        bystander.id().to_string(),
        "1".into(),
        "-1".into(),
        "x".into(),
    ] {
        fs::write(machine.pid_file(), pid).unwrap();
        let (result, _) = machine.grusmi(&["daemon", "stop"]).await;
        assert_eq!(result.unwrap_err().code, ErrorCode::NoDaemon);
    }
    assert!(bystander.try_wait().unwrap().is_none());
    bystander.kill().unwrap();
    bystander.wait().unwrap();
}

#[tokio::test]
async fn a_daemon_started_by_someone_else_is_reported_and_left_alone() {
    let machine = Machine::new();
    machine.configure("");
    let mut foreign = Process::new(env!("CARGO_BIN_EXE_grusmid"))
        .env_clear()
        .env("HOME", machine.dir.path())
        .env("XDG_RUNTIME_DIR", machine.path("run"))
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..500 {
        if machine.grusmi(&["ps"]).await.0.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let started = machine.json(&["daemon", "start"]).await;
    assert_eq!(started["started"], json!(false));
    assert_eq!(started["pid"], json!(foreign.id()));
    let (result, _) = machine.grusmi(&["daemon", "stop"]).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Daemon);
    assert!(
        failure.message.contains("was not started by grusmi"),
        "{}",
        failure.message
    );
    assert!(foreign.try_wait().unwrap().is_none());
    foreign.kill().unwrap();
    foreign.wait().unwrap();
}

#[tokio::test]
async fn status_tells_the_paths_the_nodes_and_the_jobs() {
    let machine = Machine::new();
    let started = machine.json(&["daemon", "start"]).await;
    let status = machine.json(&["daemon", "status"]).await;
    assert_eq!(status["pid"], started["pid"]);
    assert_eq!(status["socket"], json!(machine.socket()));
    assert_eq!(status["jobs"], json!({ "running": 0, "finished": 0 }));
    assert_eq!(status["waiting"], json!(0));
    let (_, text) = machine.grusmi(&["daemon", "status"]).await;
    for part in ["grusmid is running", "ollama-small", "files", "grusmid.log"] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[tokio::test]
async fn status_without_a_daemon_exits_with_four() {
    let machine = Machine::new();
    let (result, _) = machine.grusmi(&["daemon", "status"]).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code.exit(), 4);
    assert_eq!(
        failure.hint.as_deref(),
        Some("start it with: grusmi daemon start")
    );
}

#[tokio::test]
async fn a_socket_this_user_may_not_reach_is_denied_and_not_missing() {
    let machine = Machine::new();
    fs::create_dir_all(machine.socket().parent().unwrap()).unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(machine.socket()).unwrap();
    fs::set_permissions(machine.socket(), fs::Permissions::from_mode(0o000)).unwrap();
    for command in ["status", "start", "stop"] {
        let (result, _) = machine.grusmi(&["daemon", command]).await;
        let failure = result.unwrap_err();
        assert_eq!(failure.code, ErrorCode::SocketDenied, "{command}");
        assert_eq!(failure.code.exit(), 3);
        assert!(failure.hint.is_some(), "{command}");
    }
    assert!(!machine.path(".config").exists());
}

#[tokio::test]
async fn logs_prints_the_last_lines() {
    let machine = Machine::new();
    let log = machine.path(".local/share/grusmi/grusmid.log");
    let (result, _) = machine.grusmi(&["daemon", "logs"]).await;
    assert_eq!(result.unwrap_err().code, ErrorCode::NotFound);
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "one\ntwo\x1b[2J\nthree\n").unwrap();
    let (_, out) = machine.grusmi(&["daemon", "logs", "--lines", "2"]).await;
    assert_eq!(out, "two [2J\nthree\n");
    let value = machine.json(&["daemon", "logs", "--lines", "1"]).await;
    assert_eq!(value["lines"], json!(["three"]));
}

#[tokio::test]
async fn a_socket_path_over_the_limit_is_explained() {
    let machine = Machine::new();
    let long = machine.path(&format!("{}/grusmi.sock", "x".repeat(110)));
    let (result, _) = machine.grusmi_at(&long, &["daemon", "start"]).await;
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert!(failure.message.contains("107"), "{}", failure.message);
    assert!(!machine.path(".config").exists());
}

fn check_config(config: &Path, secret: Option<&str>) -> std::process::Output {
    let mut command = Process::new(env!("CARGO_BIN_EXE_grusmid"));
    command.arg("--check-config").arg("--config").arg(config);
    if let Some(value) = secret {
        command.env("AK_LIFECYCLE_KEY", value);
    }
    command.output().unwrap()
}

#[test]
fn check_config_names_the_secrets_without_their_values() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("daemon.toml");
    fs::write(
        &config,
        "[secrets.key]\nfrom_env = \"AK_LIFECYCLE_KEY\"\n\n[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nroot = \"/nonexistent/files\"\n",
    )
    .unwrap();
    let output = check_config(&config, Some("hunter2"));
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        !text.contains("hunter2") && !text.contains("AK_LIFECYCLE_KEY"),
        "{text}"
    );
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        report["secrets"],
        json!([{ "name": "key", "available": true }])
    );
    assert_eq!(report["nodes"][0]["name"], json!("files"));
    assert!(
        report["nodes"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("/nonexistent/files")
    );
    let missing: Value = serde_json::from_slice(&check_config(&config, None).stdout).unwrap();
    assert_eq!(missing["secrets"][0]["available"], json!(false));
}

const CREDENTIAL_CONFIG: &str =
    "[secrets.key]\nfrom_credential = \"openai\"\n\n[secrets.other]\nfrom_env = \"NEVER_SET\"\n";

fn secrets_from(dir: &TempDir, credentials: &str) -> Value {
    let config = dir.path().join("daemon.toml");
    fs::write(&config, CREDENTIAL_CONFIG).unwrap();
    let output = Process::new(env!("CARGO_BIN_EXE_grusmid"))
        .arg("--check-config")
        .arg("--config")
        .arg(&config)
        .current_dir(dir.path())
        .env("CREDENTIALS_DIRECTORY", credentials)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    report["secrets"].clone()
}

#[test]
fn check_config_names_the_credential_of_each_secret() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("openai"), "value").unwrap();
    let secrets = secrets_from(&dir, dir.path().to_str().unwrap());
    assert_eq!(
        secrets,
        json!([
            { "name": "key", "available": true, "credential": "openai" },
            { "name": "other", "available": false },
        ])
    );
}

#[test]
fn an_empty_credentials_directory_is_not_the_current_folder() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("openai"), "value").unwrap();
    assert_eq!(secrets_from(&dir, "")[0]["available"], json!(false));
}

#[test]
fn check_config_rejects_a_broken_file() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("daemon.toml");
    fs::write(&config, "[kernel]\nmultiprogramming = 0\n").unwrap();
    let output = check_config(&config, None);
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("multiprogramming"), "{text}");
}

fn check_named<'a>(value: &'a Value, name: &str) -> &'a Value {
    value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == json!(name))
        .unwrap_or_else(|| panic!("no check `{name}` in {value}"))
}

#[tokio::test]
async fn doctor_works_without_a_daemon() {
    let machine = Machine::new();
    let programs = machine.path(".local/share/grusmi/programs");
    fs::create_dir_all(&programs).unwrap();
    fs::write(
        programs.join("old.json"),
        r#"{"format":1,"name":"old","can":[],"inputs":[],"body":[]}"#,
    )
    .unwrap();
    fs::write(programs.join("old.allow.json"), "[]").unwrap();
    let value = machine.json(&["doctor"]).await;
    assert_eq!(value["ok"], json!(true), "{value}");
    assert_eq!(
        check_named(&value, "configuration")["status"],
        json!("warn")
    );
    assert_eq!(check_named(&value, "daemon")["status"], json!("warn"));
    assert_eq!(check_named(&value, "program old")["status"], json!("warn"));
    let (result, text) = machine.grusmi(&["doctor"]).await;
    assert_eq!(result, Ok(0));
    assert!(text.contains("fix: grusmi daemon start"), "{text}");
}

#[tokio::test]
async fn doctor_reads_a_relative_root_like_the_daemon_does() {
    let machine = Machine::new();
    machine.configure(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nroot = \"notes-of-ana\"\n",
    );
    let missing = machine.grusmi(&["doctor"]).await.1;
    assert!(missing.contains("notes-of-ana"), "{missing}");
    fs::create_dir_all(machine.path(".local/share/grusmi/notes-of-ana")).unwrap();
    let value = machine.json(&["doctor"]).await;
    assert_eq!(
        check_named(&value, "node files")["status"],
        json!("ok"),
        "{value}"
    );
}

#[tokio::test]
async fn doctor_tells_which_nodes_share_a_folder() {
    let machine = Machine::new();
    let node = |name: &str, root: &str| {
        format!(
            "[[nodes]]\nname = \"{name}\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nroot = \"{root}\"\n"
        )
    };
    let nodes = [
        node("notes", "notes"),
        node("drafts", "notes/drafts"),
        node("alone", "notes-of-ana"),
    ];
    machine.configure(&nodes.concat());
    for folder in ["notes/drafts", "notes-of-ana"] {
        fs::create_dir_all(machine.path(".local/share/grusmi").join(folder)).unwrap();
    }
    let stopped = machine.json(&["doctor"]).await;
    machine.json(&["daemon", "start"]).await;
    let running = machine.json(&["doctor"]).await;
    for value in [stopped, running] {
        let shared: Vec<&Value> = value["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|check| check["name"].as_str().unwrap().starts_with("folder of"))
            .collect();
        assert_eq!(shared.len(), 1, "{value}");
        let check = check_named(&value, "folder of drafts and notes");
        assert_eq!(check["status"], json!("warn"), "{value}");
    }
}

#[tokio::test]
async fn doctor_checks_a_running_daemon() {
    let machine = Machine::new();
    machine.json(&["daemon", "start"]).await;
    let value = machine.json(&["doctor"]).await;
    for name in ["configuration", "daemon", "node files", "programs", "disk"] {
        assert_eq!(check_named(&value, name)["status"], json!("ok"), "{value}");
    }
    assert!(!check_named(&value, "node ollama-small")["status"].is_null());
}

#[tokio::test]
async fn doctor_never_prints_a_secret_value() {
    let machine = Machine::new();
    let secret = machine.path("key.txt");
    fs::write(&secret, "hunter2-value\n").unwrap();
    machine.configure(&format!(
        "[secrets.key]\nfrom_file = {secret:?}\n\n[secrets.gone]\nfrom_file = \"/nonexistent/key\"\n"
    ));
    let value = machine.json(&["doctor"]).await;
    assert_eq!(check_named(&value, "secret key")["status"], json!("ok"));
    assert_eq!(check_named(&value, "secret gone")["status"], json!("warn"));
    let (_, text) = machine.grusmi(&["doctor"]).await;
    for printed in [value.to_string(), text] {
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(!printed.contains("key.txt"), "{printed}");
    }
}

#[tokio::test]
async fn doctor_fails_on_a_broken_configuration() {
    let machine = Machine::new();
    machine.configure("[kernel]\nmultiprogramming = 0\n");
    let (result, text) = machine.grusmi(&["doctor"]).await;
    assert_eq!(result, Ok(1));
    assert!(text.contains("multiprogramming"), "{text}");
}

#[tokio::test]
async fn doctor_without_grusmid_blames_only_the_missing_program() {
    let mut machine = Machine::new();
    machine.environment.daemon = None;
    let value = machine.json(&["doctor"]).await;
    assert_eq!(value["ok"], json!(false));
    assert_eq!(check_named(&value, "daemon")["status"], json!("fail"));
    let failed = value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|check| check["status"] == json!("fail"))
        .count();
    assert_eq!(failed, 1, "{value}");
}

#[test]
fn starts_at_the_same_time_converge_on_one_daemon() {
    const STARTS: usize = 4;
    for configured in [false, true] {
        let machine = Machine::new();
        if configured {
            machine.configure("");
        }
        let gate = Barrier::new(STARTS);
        let started: Vec<Value> = thread::scope(|scope| {
            let starts: Vec<_> = (0..STARTS)
                .map(|_| {
                    scope.spawn(|| {
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .unwrap();
                        gate.wait();
                        runtime.block_on(machine.json(&["daemon", "start"]))
                    })
                })
                .collect();
            starts
                .into_iter()
                .map(|start| start.join().unwrap())
                .collect()
        });
        let ours: Vec<&Value> = started
            .iter()
            .filter(|start| start["started"] == json!(true))
            .collect();
        assert_eq!(ours.len(), 1, "{started:?}");
        assert!(
            started.iter().all(|start| start["pid"] == ours[0]["pid"]),
            "{started:?}"
        );
        let left: Vec<_> = fs::read_dir(machine.path(".config/grusmi"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["daemon.toml"]);
    }
}

#[tokio::test]
async fn another_socket_never_reaches_the_daemon_of_this_one() {
    let machine = Machine::new();
    let started = machine.json(&["daemon", "start"]).await;
    let other = machine.path("other.sock");
    let (result, _) = machine.grusmi_at(&other, &["daemon", "stop"]).await;
    assert_eq!(result.unwrap_err().code, ErrorCode::NoDaemon);
    let (result, out) = machine.grusmi_at(&other, &["daemon", "start"]).await;
    let failure = result.expect_err(&out);
    assert_eq!(failure.code, ErrorCode::Daemon);
    for part in [
        machine.path(".local/share/grusmi").display().to_string(),
        started["pid"].to_string(),
    ] {
        assert!(failure.message.contains(&part), "{}", failure.message);
    }
    assert!(!other.exists());
    let status = machine.json(&["daemon", "status"]).await;
    assert_eq!(status["pid"], started["pid"]);
}

#[tokio::test]
async fn a_process_that_only_looks_like_the_daemon_is_never_signaled() {
    let machine = Machine::new();
    let state = machine.path(".local/share/grusmi");
    fs::create_dir_all(&state).unwrap();
    let waits = waits(&machine.dir.path().display().to_string());
    let mut impostor = Process::new("sh")
        .arg0("/usr/bin/grusmid")
        .args(["-c", &waits, "x", "--state-dir"])
        .arg(&state)
        .arg("--socket")
        .arg(machine.socket())
        .arg("--pid-file")
        .arg(machine.pid_file())
        .process_group(0)
        .spawn()
        .unwrap();
    fs::write(machine.pid_file(), impostor.id().to_string()).unwrap();
    let (result, _) = machine.grusmi(&["daemon", "stop"]).await;
    assert_eq!(result.unwrap_err().code, ErrorCode::NoDaemon);
    assert!(impostor.try_wait().unwrap().is_none());
    fs::remove_file(machine.pid_file()).unwrap();
    let group = format!("-{}", impostor.id());
    Process::new("kill").args(["--", &group]).status().unwrap();
    impostor.wait().unwrap();
}

impl Machine {
    fn grusmid(&self, socket: &Path) -> Child {
        Process::new(env!("CARGO_BIN_EXE_grusmid"))
            .env_clear()
            .env("HOME", self.dir.path())
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .arg("--socket")
            .arg(socket)
            .arg("--pid-file")
            .arg(self.pid_file())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }
}

fn until(done: impl Fn() -> bool) {
    for _ in 0..5_000 {
        if done() {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("it never happened");
}

fn terminate(child: &Child) {
    let pid = child.id().to_string();
    assert!(Process::new("kill").arg(pid).status().unwrap().success());
}

#[test]
fn a_daemon_stopped_while_it_starts_cleans_after_itself() {
    let machine = Machine::new();
    let mut daemon = machine.grusmid(&machine.socket());
    until(|| machine.socket().exists());
    terminate(&daemon);
    let status = daemon.wait().unwrap();
    assert!(status.success(), "{status}");
    assert!(!machine.socket().exists());
    assert!(!machine.pid_file().exists());
}

#[test]
fn a_daemon_leaves_the_pid_file_of_another_one() {
    let machine = Machine::new();
    let mut daemon = machine.grusmid(&machine.socket());
    until(|| fs::read_to_string(machine.pid_file()).is_ok_and(|text| text.ends_with('\n')));
    fs::write(machine.pid_file(), "1\n").unwrap();
    terminate(&daemon);
    assert!(daemon.wait().unwrap().success());
    assert_eq!(fs::read_to_string(machine.pid_file()).unwrap(), "1\n");
}

#[test]
fn a_state_directory_has_one_daemon_at_a_time() {
    let machine = Machine::new();
    let mut first = machine.grusmid(&machine.socket());
    until(|| machine.pid_file().exists());
    let other = machine.path("other.sock");
    let second = machine.grusmid(&other).wait_with_output().unwrap();
    assert_eq!(second.status.code(), Some(2));
    let log = String::from_utf8_lossy(&second.stderr);
    assert!(
        log.contains(&format!("in use by another grusmid (pid {})", first.id())),
        "{log}"
    );
    assert!(!other.exists() && machine.socket().exists());
    terminate(&first);
    assert!(first.wait().unwrap().success());
}

struct SystemDaemon {
    _state: TempDir,
    _service: grusmid::Service,
    socket: PathBuf,
}

async fn system_daemon(uids: Vec<u32>) -> SystemDaemon {
    let state = TempDir::new().unwrap();
    let socket = state.path().join("grusmi.sock");
    let mut options = support::options(state.path());
    options.file.operators = Some(grusmi_runtime::OperatorsFile { uids, group: None });
    let (cores, _) = support::scripted(Vec::new());
    let service = grusmid::launch(options, &socket, cores).await.unwrap();
    SystemDaemon {
        _state: state,
        _service: service,
        socket,
    }
}

fn own_uid() -> u32 {
    fs::metadata("/proc/self").unwrap().uid()
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_the_system_daemon_prints_the_command() {
    let system = system_daemon(vec![own_uid()]).await;
    let mut machine = Machine::new();
    machine.environment.system_socket = Some(system.socket.clone());
    for socket in [&machine.socket(), &system.socket] {
        for (command, wanted) in [
            ("stop", "sudo systemctl stop grusmid"),
            ("logs", "journalctl -u grusmid"),
        ] {
            let (result, _) = machine.grusmi_at(socket, &["daemon", command]).await;
            let failure = result.unwrap_err();
            assert_eq!(failure.code, ErrorCode::Usage, "{command}");
            assert!(
                failure.hint.as_deref().unwrap().contains(wanted),
                "{failure:?}"
            );
        }
    }
    let (result, _) = machine.grusmi_at(&system.socket, &["ps"]).await;
    assert_eq!(result, Ok(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn start_leaves_an_operator_of_the_system_daemon_with_that_one() {
    let system = system_daemon(vec![own_uid()]).await;
    let mut machine = Machine::new();
    machine.environment.system_socket = Some(system.socket.clone());
    let (result, out) = machine.grusmi(&["daemon", "start"]).await;
    assert_eq!(result, Ok(0));
    assert!(out.contains(system.socket.to_str().unwrap()), "{out}");
    assert!(!machine.path(".config").exists());
    machine.environment.socket = Some(machine.socket());
    let started = machine.json(&["daemon", "start"]).await;
    assert_eq!(started["started"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn start_never_hides_a_system_daemon_that_refuses_this_user() {
    let system = system_daemon(vec![own_uid() + 1]).await;
    let mut machine = Machine::new();
    machine.environment.system_socket = Some(system.socket.clone());
    for mode in [0o666, 0o000] {
        fs::set_permissions(&system.socket, fs::Permissions::from_mode(mode)).unwrap();
        let (result, _) = machine.grusmi(&["daemon", "start"]).await;
        let failure = result.unwrap_err();
        assert_eq!(failure.code, ErrorCode::SocketDenied);
        let hint = failure.hint.unwrap();
        assert!(hint.contains("log in again"), "{hint}");
        assert!(hint.contains(machine.socket().to_str().unwrap()), "{hint}");
        assert!(!machine.path(".config").exists());
    }
    machine.environment.socket = Some(machine.socket());
    let started = machine.json(&["daemon", "start"]).await;
    assert_eq!(started["started"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_log_does_not_hide_the_one_of_the_service() {
    let system = system_daemon(vec![own_uid()]).await;
    let mut machine = Machine::new();
    let log = machine.path(".local/share/grusmi/grusmid.log");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "old\n").unwrap();
    let (result, out) = machine.grusmi(&["daemon", "logs"]).await;
    assert_eq!((result, out.as_str()), (Ok(0), "old\n"));
    machine.environment.system_socket = Some(system.socket.clone());
    let (result, _) = machine.grusmi(&["daemon", "logs"]).await;
    let hint = result.unwrap_err().hint.unwrap();
    assert!(hint.contains("journalctl -u grusmid"), "{hint}");
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_in_system_mode_uses_what_the_daemon_answers() {
    let system = system_daemon(vec![own_uid()]).await;
    let mut machine = Machine::new();
    machine.environment.system_socket = Some(system.socket.clone());
    let (_, out) = machine
        .grusmi_at(&system.socket, &["--json", "doctor"])
        .await;
    let value: Value = serde_json::from_str(&out).unwrap();
    let detail = check_named(&value, "mode")["detail"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        detail.contains(&format!("operators: uid {}", own_uid())),
        "{detail}"
    );
    let checks = value["checks"].as_array().unwrap();
    for absent in ["configuration", "sandbox", "other daemon"] {
        assert!(
            checks.iter().all(|check| check["name"] != json!(absent)),
            "{absent}: {value}"
        );
    }
    let (_, out) = machine
        .grusmi_at(&system.socket, &["--json", "daemon", "status"])
        .await;
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["mode"], json!("system"));
    machine.environment.socket = Some(machine.socket());
    machine.json(&["daemon", "start"]).await;
    let value = machine.json(&["doctor"]).await;
    assert_eq!(check_named(&value, "other daemon")["status"], json!("warn"));
}

const SLOW_PODMAN: &str = r#"#!/bin/sh
here="$(dirname "$0")"
case "$1" in
  run)
    echo started >> "$here/log"
    @WAITS@ ;;
  rm)
    case "$*" in
      *--ignore*)
        sleep 1
        echo removed >> "$here/log" ;;
    esac ;;
esac
"#;

#[tokio::test]
async fn a_daemon_that_stops_waits_for_its_boxes_to_be_removed() {
    let machine = Machine::new();
    let podman = machine.path("podman");
    fs::write(&podman, SLOW_PODMAN.replace("@WAITS@", &waits("$here"))).unwrap();
    fs::set_permissions(&podman, fs::Permissions::from_mode(0o755)).unwrap();
    let image = "a".repeat(64);
    machine.configure(&format!(
        "[boxes]\npodman = {podman:?}\n[commands.wait]\nimage = \"sha256:{image}\"\nrun = [\"wait\"]\n"
    ));
    let program = machine.path("waiter.grus");
    fs::write(
        &program,
        "Program waiter\n\nRun wait on \"x\", into done\nReturn done\n",
    )
    .unwrap();
    let program = program.to_str().unwrap();
    machine.json(&["daemon", "start"]).await;
    let asked = machine.grusmi(&["--json", "run", program]).await.0;
    let asked = asked.unwrap_err();
    let digest = asked.data["digest"]
        .as_str()
        .unwrap_or_else(|| panic!("{asked:?}"));
    machine
        .json(&["run", program, "--digest", digest, "--detach"])
        .await;
    let log = || fs::read_to_string(machine.path("log")).unwrap_or_default();
    for _ in 0..500 {
        if log() == "started\n" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(log(), "started\n");
    let (result, out) = machine.grusmi(&["daemon", "stop"]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert_eq!(log(), "started\nremoved\n");
}
