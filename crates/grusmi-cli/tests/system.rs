use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use clap::Parser;
use grusmi_cli::{
    Binary, Cli, Context, Display, Environment, ErrorCode, Failure, SystemFile, SystemPlan,
    execute, system_files, user_name,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

fn plan() -> SystemPlan {
    let binary = |path: &str, digit: &str| Binary {
        path: PathBuf::from(path),
        sha256: digit.repeat(64),
    };
    SystemPlan {
        operators: vec!["ana".to_owned(), "bea".to_owned()],
        credentials: vec!["openai".to_owned()],
        daemon: binary("/home/ana/it's here/grusmid", "a"),
        launcher: binary("/home/ana/it's here/grusmi-launcher", "b"),
    }
}

fn text(files: &[SystemFile], path: &str) -> String {
    let found = files.iter().find(|file| file.path == path);
    found.unwrap_or_else(|| panic!("no {path}")).text.clone()
}

#[test]
fn the_generated_files_match_golden() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/system");
    let files = system_files(&plan());
    let paths: Vec<&str> = files.iter().map(|file| file.path).collect();
    assert_eq!(
        paths,
        [
            "install.sh",
            "uninstall.sh",
            "grusmid.service",
            "daemon.toml",
            "sysusers.d/grusmi.conf",
            "tmpfiles.d/grusmi.conf",
        ]
    );
    for file in &files {
        let path = golden.join(file.path);
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &file.text).unwrap();
        }
        let expected = fs::read_to_string(&path).unwrap();
        assert_eq!(file.text, expected, "{}", file.path);
    }
}

#[test]
fn nothing_is_left_to_fill_in() {
    for file in system_files(&plan()) {
        assert!(!file.text.contains('@'), "{}: {}", file.path, file.text);
    }
}

#[test]
fn a_path_that_looks_like_a_placeholder_stays_as_it_is() {
    let mut plan = plan();
    plan.daemon.path = PathBuf::from("/home/ana/@OPERATORS@/@LAUNCHER@/grusmid");
    plan.launcher.path = PathBuf::from("/home/ana/@CREDENTIALS@/grusmi-launcher");
    let script = text(&system_files(&plan), "install.sh");
    assert!(script.contains("daemon='/home/ana/@OPERATORS@/@LAUNCHER@/grusmid'\n"));
    assert!(script.contains("launcher='/home/ana/@CREDENTIALS@/grusmi-launcher'\n"));
    assert!(script.contains("operators='ana bea'\n"));
}

#[test]
fn an_install_without_credentials_loads_none() {
    let plan = SystemPlan {
        credentials: Vec::new(),
        ..plan()
    };
    let files = system_files(&plan);
    assert!(!text(&files, "grusmid.service").contains("LoadCredential"));
    assert!(!text(&files, "daemon.toml").contains("secrets"));
    assert!(text(&files, "install.sh").contains("credentials=''\n"));
}

#[test]
fn several_restarts_in_a_row_do_not_stop_the_service() {
    let files = system_files(&plan());
    let unit = text(&files, "grusmid.service");
    let (before, after) = unit.split_once("[Service]").unwrap();
    assert!(before.contains("StartLimitIntervalSec=60\nStartLimitBurst=15\n"));
    assert!(after.contains("Restart=on-failure\nRestartSec=2\n"));
    let script = text(&files, "install.sh");
    let reset = script.find("systemctl reset-failed grusmid.service");
    assert!(reset.is_some() && reset < script.find("systemctl restart grusmid.service"));
}

#[test]
fn the_service_writes_only_its_files_and_does_not_see_other_processes() {
    let unit = text(&system_files(&plan()), "grusmid.service");
    let written: Vec<&str> = unit
        .lines()
        .filter(|line| line.starts_with("ReadWritePaths="))
        .collect();
    assert_eq!(written, ["ReadWritePaths=/srv/grusmi/files"]);
    assert!(unit.contains("\nProtectProc=invisible\n"), "{unit}");
}

#[test]
fn the_scripts_are_valid_shell() {
    let dir = TempDir::new().unwrap();
    for file in system_files(&plan()) {
        if !file.path.ends_with(".sh") {
            continue;
        }
        let script = dir.path().join(file.path);
        fs::write(&script, &file.text).unwrap();
        let checked = Command::new("sh").arg("-n").arg(&script).output().unwrap();
        assert!(checked.status.success(), "{checked:?}");
    }
}

#[test]
fn a_script_stops_before_changing_anything_without_root() {
    let dir = TempDir::new().unwrap();
    for file in system_files(&plan()) {
        let script = dir.path().join(file.path);
        if !file.path.ends_with(".sh") {
            continue;
        }
        fs::write(&script, &file.text).unwrap();
        let run = Command::new("sh").arg(&script).output().unwrap();
        assert_eq!(run.status.code(), Some(1), "{run:?}");
        let printed = String::from_utf8_lossy(&run.stderr);
        assert!(printed.contains("needs root"), "{printed}");
        assert!(!printed.contains("did not finish"), "{printed}");
    }
}

#[test]
fn the_script_never_overwrites_the_configuration() {
    let script = text(&system_files(&plan()), "install.sh");
    let named = script.lines().find(|line| line.starts_with("pieces="));
    assert!(!named.unwrap().contains("daemon.toml"), "{named:?}");
    let guard = "! is_absent \"$configuration\" || pieces=\"$pieces daemon.toml\"";
    assert_eq!(script.matches(guard).count(), 1, "{script}");
    assert_eq!(script.matches("pieces=").count(), 2, "{script}");
}

#[test]
fn every_file_gets_its_label_before_anything_reads_it() {
    let script = text(&system_files(&plan()), "install.sh");
    assert!(
        !script.contains("cp -a"),
        "a copy would keep the label of its source"
    );
    let body = |name: &str| {
        let (_, after) = script.split_once(&format!("\n{name}() {{\n")).unwrap();
        after.split_once("\n}\n").unwrap().0.to_owned()
    };
    assert!(body("put").contains("restorecon \"$2\""), "{script}");
    let installed = body("install_files");
    let put = installed.find("put \"$stage/$piece\"").unwrap();
    assert!(put < installed.find("systemd-sysusers ").unwrap());
    assert!(put < installed.find("systemd-tmpfiles ").unwrap());
}

#[test]
fn every_file_the_script_copies_is_pinned() {
    let files = system_files(&plan());
    let script = text(&files, "install.sh");
    for file in &files {
        if file.path.ends_with(".sh") {
            continue;
        }
        let digest: String = Sha256::digest(&file.text)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert!(
            script.contains(&format!("_sha256={digest}\n")),
            "{}",
            file.path
        );
    }
    for digit in ["a", "b"] {
        assert!(script.contains(&format!("_sha256={}\n", digit.repeat(64))));
    }
}

#[test]
fn the_name_of_a_user_comes_from_the_accounts() {
    let passwd = "root:x:0:0::/root:/bin/sh\nbroken\nana:x:1001:1001::/home/ana:/bin/sh\n";
    assert_eq!(user_name(passwd, 1001), Some("ana"));
    assert_eq!(user_name(passwd, 1002), None);
}

struct Bench {
    dir: TempDir,
    daemon: PathBuf,
}

impl Bench {
    fn new() -> Bench {
        let dir = TempDir::new().unwrap();
        for name in ["grusmid", "grusmi-launcher"] {
            fs::write(dir.path().join(name), name).unwrap();
        }
        let daemon = dir.path().join("grusmid");
        Bench { dir, daemon }
    }

    fn out(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    async fn run(&self, options: &[&str]) -> (Result<u8, Failure>, String) {
        let out = self.out();
        let mut args = vec!["grusmi", "daemon", "system-files", "--out"];
        args.push(out.to_str().unwrap());
        args.extend(options);
        let cli = Cli::try_parse_from(args).unwrap();
        let mut printed = Vec::new();
        let context = Context {
            environment: Environment {
                daemon: Some(self.daemon.clone()),
                ..Environment::default()
            },
            answers: None,
            socket: PathBuf::new(),
            json: cli.json,
            terminal: false,
            display: Display::default(),
            input: &mut io::empty(),
        };
        let result = execute(cli.command, context, &mut printed, &mut io::sink()).await;
        (result, String::from_utf8(printed).unwrap())
    }
}

#[tokio::test]
async fn system_files_writes_every_file_and_says_what_to_run() {
    let bench = Bench::new();
    let (result, printed) = bench.run(&["--operator", "ana", "--operator", "ana"]).await;
    assert_eq!(result, Ok(0));
    let out = bench.out();
    assert!(
        printed.ends_with(&format!(
            "next: review {0}, then run: sudo sh {0}/install.sh\n",
            out.display()
        )),
        "{printed}"
    );
    let folder = fs::metadata(&out).unwrap().permissions().mode();
    assert_eq!(folder & 0o777, 0o700);
    for file in system_files(&plan()) {
        let mode = fs::metadata(out.join(file.path))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, file.mode, "{}", file.path);
        assert!(printed.contains(file.path), "{printed}");
    }
    let script = fs::read_to_string(out.join("install.sh")).unwrap();
    assert!(script.contains("operators='ana'\n"), "{script}");
    assert!(script.contains(&format!(
        "daemon='{}/grusmid'",
        bench.dir.path().canonicalize().unwrap().display()
    )));
}

#[tokio::test]
async fn system_files_refuses_a_folder_with_content() {
    let bench = Bench::new();
    fs::create_dir(bench.out()).unwrap();
    fs::write(bench.out().join("mine"), "").unwrap();
    let failure = bench.run(&["--operator", "ana"]).await.0.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(fs::read_dir(bench.out()).unwrap().count(), 1);
    fs::remove_file(bench.out().join("mine")).unwrap();
    assert_eq!(bench.run(&["--operator", "ana"]).await.0, Ok(0));
}

#[tokio::test]
async fn system_files_refuses_a_link_in_place_of_the_folder() {
    let bench = Bench::new();
    let elsewhere = TempDir::new().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), bench.out()).unwrap();
    let failure = bench.run(&["--operator", "ana"]).await.0.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn system_files_json_lists_every_path() {
    let bench = Bench::new();
    let (result, printed) = bench.run(&["--json", "--operator", "ana"]).await;
    assert_eq!(result, Ok(0));
    let printed: Value = serde_json::from_str(&printed).unwrap();
    let listed: Vec<&str> = printed["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    let files = system_files(&plan());
    let paths: Vec<&str> = files.iter().map(|file| file.path).collect();
    assert_eq!(listed, paths);
    assert_eq!(printed["dir"], bench.out().to_str().unwrap());
}

const RESERVED: [&str; 3] = ["root", "grusmi", "nobody"];

#[tokio::test]
async fn an_operator_name_cannot_inject_a_line() {
    let hostile = [
        "ana\nm root wheel",
        "ana bea",
        "ana'",
        "$(id)",
        "-ana",
        "Ana",
        "",
        "root",
        "grusmi",
        "nobody",
    ];
    for option in ["--operator", "--credential"] {
        for name in hostile {
            if option == "--credential" && RESERVED.contains(&name) {
                continue;
            }
            let bench = Bench::new();
            let named = format!("{option}={name}");
            let mut options = vec![named.as_str()];
            if option == "--credential" {
                options.push("--operator=ana");
            }
            let failure = bench.run(&options).await.0.unwrap_err();
            assert_eq!(failure.code, ErrorCode::Usage, "{named:?}");
            assert!(!bench.out().exists(), "{named:?}");
        }
    }
}

#[tokio::test]
async fn an_install_without_the_launcher_is_refused() {
    let bench = Bench::new();
    fs::remove_file(bench.dir.path().join("grusmi-launcher")).unwrap();
    let failure = bench.run(&["--operator", "ana"]).await.0.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert!(
        failure.message.contains("grusmi-launcher"),
        "{}",
        failure.message
    );
    assert!(!bench.out().exists());
}

fn analyze(arguments: &[&str], unit: &Path) -> Option<Output> {
    match Command::new("systemd-analyze")
        .args(arguments)
        .arg(unit)
        .output()
    {
        Ok(output) => Some(output),
        Err(_) => {
            eprintln!("systemd-analyze is not installed: the unit was not checked");
            None
        }
    }
}

#[test]
fn the_unit_passes_systemd_analyze() {
    let dir = TempDir::new().unwrap();
    let unit = dir.path().join("grusmid.service");
    let written = text(&system_files(&plan()), "grusmid.service");
    let runnable: Vec<&str> = written
        .lines()
        .map(|line| {
            if line.starts_with("ExecStart=") {
                "ExecStart=/bin/true"
            } else {
                line
            }
        })
        .collect();
    fs::write(&unit, runnable.join("\n") + "\n").unwrap();
    if let Some(checked) = analyze(&["verify", "--man=no"], &unit) {
        assert!(checked.status.success(), "{checked:?}");
    }
    if let Some(rated) = analyze(&["security", "--offline=true", "--threshold=50"], &unit) {
        assert!(
            rated.status.success(),
            "{}",
            String::from_utf8_lossy(&rated.stdout)
        );
    }
}

fn elf(segment: u32) -> Vec<u8> {
    let mut bytes = vec![0; 120];
    bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
    bytes[32] = 64;
    bytes[54] = 56;
    bytes[56] = 1;
    bytes[64..68].copy_from_slice(&segment.to_le_bytes());
    bytes
}

#[tokio::test]
async fn a_launcher_that_needs_shared_libraries_is_refused() {
    let bench = Bench::new();
    let launcher = bench.dir.path().join("grusmi-launcher");
    fs::write(&launcher, elf(3)).unwrap();
    let failure = bench.run(&["--operator", "ana"]).await.0.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert!(failure.message.contains("static"), "{}", failure.message);
    fs::write(&launcher, elf(1)).unwrap();
    assert_eq!(bench.run(&["--operator", "ana"]).await.0, Ok(0));
}

#[tokio::test]
async fn a_path_that_misleads_whoever_reviews_the_script_is_refused() {
    let mut bench = Bench::new();
    let folder = bench.dir.path().join("a\u{202e}b");
    fs::create_dir(&folder).unwrap();
    for name in ["grusmid", "grusmi-launcher"] {
        fs::write(folder.join(name), name).unwrap();
    }
    bench.daemon = folder.join("grusmid");
    let failure = bench.run(&["--operator", "ana"]).await.0.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert!(
        failure.message.contains("cannot be written in a script"),
        "{}",
        failure.message
    );
    assert!(!failure.message.contains('\u{202e}'), "{}", failure.message);
    assert!(!bench.out().exists());
}
