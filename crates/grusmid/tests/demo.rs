mod support;

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use grusmi_abi::control::{Call, Client, JobEvent, JobStatus, Launched};
use grusmi_runtime::DaemonFile;
use grusmi_testkit::processes::waits;
use grusmid::start;
use support::{driver_pool, install_driver, install_program, openai, options};
use tempfile::TempDir;

const CORE_LINE: &str = "base_url = \"http://127.0.0.1:18080/v1\"";
const ROOT_LINE: &str = "root = \"files\"";

fn demo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo")
}

struct FakeCore {
    child: Child,
    port: String,
}

impl FakeCore {
    fn start() -> FakeCore {
        let mut child = Command::new("python3")
            .arg("-B")
            .arg(demo().join("fake_core.py"))
            .arg("0")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut port = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        FakeCore {
            child,
            port: port.trim().to_owned(),
        }
    }
}

impl Drop for FakeCore {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn the_demo_runs_without_asking_anyone() {
    let core = FakeCore::start();
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    fs::create_dir(root.path().join("inbox")).unwrap();
    fs::copy(
        demo().join("files/inbox/visit.txt"),
        root.path().join("inbox/visit.txt"),
    )
    .unwrap();
    let config = fs::read_to_string(demo().join("daemon.toml")).unwrap();
    assert!(!config.contains("ask") && !config.contains("profiles"));
    assert_eq!(config.matches(CORE_LINE).count(), 1);
    assert_eq!(config.matches(ROOT_LINE).count(), 1);
    let config = config
        .replace(
            CORE_LINE,
            &format!("base_url = \"http://127.0.0.1:{}/v1\"", core.port),
        )
        .replace(ROOT_LINE, &format!("root = {:?}", root.path()));
    let mut options = options(state.path());
    options.file = DaemonFile::parse(&config).unwrap();
    let daemon = start(options, driver_pool(&state)).await.unwrap();
    let handle = &daemon.handle;
    install_driver(handle, openai()).await;
    let source = fs::read_to_string(demo().join("visit.grus")).unwrap();
    install_program(handle, &source).await;

    let operator = Client {
        uid: 1000,
        exe: Some("/usr/bin/grusmi".to_owned()),
    };
    let call = Call::RunProgram {
        name: "visit".to_owned(),
        digest: None,
        arguments: [("file".to_owned(), "visit.txt".to_owned())].into(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched: Launched =
        serde_json::from_value(handle.registry(operator, call).await.unwrap()).unwrap();
    let mut attached = handle.attach(launched.job).await.unwrap();
    let summary = tokio::time::timeout(Duration::from_secs(20), &mut attached.done)
        .await
        .expect("the demo never ended")
        .unwrap();
    let mut events = Vec::new();
    while let Ok(event) = attached.events.try_recv() {
        events.push(event);
    }

    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    let turns_of_the_summary = events
        .iter()
        .skip_while(|event| !matches!(event, JobEvent::InstructionStarted { line: 7, .. }))
        .take_while(|event| !matches!(event, JobEvent::InstructionEnded { line: 7, .. }))
        .filter(|event| matches!(event, JobEvent::TurnStarted { .. }))
        .count();
    let writes = events
        .iter()
        .filter(|event| matches!(event, JobEvent::ToolStarted { tool, .. } if tool == "fs.write"))
        .count();
    assert_eq!((turns_of_the_summary, writes), (2, 1), "{events:?}");
    let expected = "Visita (company): Mañana a las diez viene Ana Rivas, de Molinos del Sur.\nPreparar el pedido de harina antes de la reunión.";
    assert_eq!(summary.output.as_deref(), Some(expected));
    assert_eq!(
        fs::read_to_string(root.path().join("notes/summary.txt")).unwrap(),
        expected
    );
    assert!(!root.path().join("summary.txt").exists());
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, JobEvent::Approval { .. } | JobEvent::Question { .. })),
        "{events:?}"
    );
}

#[test]
fn the_scripted_core_passes_its_own_tests() {
    let output = Command::new("python3")
        .args(["-B", "-m", "unittest", "-q"])
        .current_dir(demo())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct Stage {
    dir: TempDir,
}

impl Stage {
    fn new(core: &str) -> Stage {
        let stage = Stage {
            dir: TempDir::new().unwrap(),
        };
        let demo_dir = stage.path("demo");
        fs::create_dir_all(demo_dir.join("files")).unwrap();
        for file in ["run.sh", "daemon.toml", "fake_core.py", "visit.grus"] {
            fs::copy(demo().join(file), demo_dir.join(file)).unwrap();
        }
        let trail = stage.path("trail");
        stage.script(
            "python3",
            &format!(
                "case \"$*\" in *fake_core.py*) {core} ;; *) echo digest ;; esac",
                core = core.replace("TRAIL", &trail.display().to_string())
            ),
        );
        stage.script(
            "grusmi",
            &format!("echo \"grusmi $*\" >> {}; echo '{{}}'", trail.display()),
        );
        stage.script("grusmid", "true");
        stage.script("cat", "true");
        stage.script("grusmi-launcher", "true");
        stage
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.path("bin").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self) -> (bool, Vec<String>) {
        let path = format!(
            "{}:{}",
            self.path("bin").display(),
            std::env::var("PATH").unwrap()
        );
        let status = Command::new("bash")
            .arg(self.path("demo/run.sh"))
            .env("PATH", path)
            .env("GRUSMI_BIN", self.path("bin"))
            .env("GRUSMI_PACKAGES", self.path("bin"))
            .env("XDG_RUNTIME_DIR", self.dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        let trail = fs::read_to_string(self.path("trail")).unwrap_or_default();
        (status.success(), trail.lines().map(str::to_owned).collect())
    }
}

#[test]
fn the_demo_starts_the_daemon_once_its_model_listens() {
    let stage = Stage::new(&format!(
        "sleep 1; echo listening >> TRAIL; echo 18080; {}",
        waits("$(dirname TRAIL)")
    ));
    let (_, trail) = stage.run();
    assert_eq!(
        trail[..2],
        ["listening", "grusmi daemon start"],
        "{trail:?}"
    );
}

#[test]
fn the_demo_stops_when_its_model_cannot_start() {
    let (ok, trail) = Stage::new("exit 1").run();
    assert!(!ok);
    assert!(
        !trail.contains(&"grusmi daemon start".to_owned()),
        "{trail:?}"
    );
}
