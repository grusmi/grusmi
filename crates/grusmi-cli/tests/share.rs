use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Parser;
use grusmi_abi::NodeManifest;
use grusmi_cli::{
    Cli, Context, Display, Environment, ErrorCode, Failure, SharePlan, execute, share_files,
};
use serde_json::Value;
use tempfile::TempDir;

fn plan(folder: &str, read_only: bool) -> SharePlan {
    SharePlan {
        folder: folder.to_owned(),
        owner: "ana".to_owned(),
        node: "notes".to_owned(),
        read_only,
    }
}

fn texts(plan: &SharePlan) -> Vec<(String, String)> {
    share_files(plan)
        .into_iter()
        .map(|file| (file.path, file.text))
        .collect()
}

#[test]
fn share_writes_the_three_pieces() {
    let files = texts(&plan("/home/ana/notes", false));
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        ["share.sh", "unshare.sh", "folder-notes.conf", "notes.toml"]
    );
    assert!(files[0].1.contains("folder='/home/ana/notes'\n"));
    assert!(files[0].1.contains("u:grusmi:rwX,u:ana:rwX"));
    assert_eq!(
        files[2].1,
        "[Service]\nBindPaths=-/home/ana/notes\nReadWritePaths=-/home/ana/notes\n"
    );
    let node: NodeManifest = toml::from_str(&files[3].1).unwrap();
    assert_eq!(node.name, "notes");
    assert_eq!(node.driver, "files");
    assert_eq!(node.settings["root"], "/home/ana/notes");
    let files = texts(&plan("/home/ana/notes", true));
    assert!(files[0].1.contains("u:grusmi:rX,u:ana:rwX"));
    assert_eq!(
        files[2].1,
        "[Service]\nBindReadOnlyPaths=-/home/ana/notes\n"
    );
}

#[test]
fn a_folder_that_looks_like_a_placeholder_is_the_same_in_every_file() {
    let folder = "/home/ana/dir-@OWNER@-@RIGHTS@";
    for (name, text) in texts(&plan(folder, false)) {
        assert!(text.contains(folder), "{name}: {text}");
        assert!(!text.contains("dir-ana"), "{name}: {text}");
    }
}

struct Bench {
    dir: TempDir,
    mode: &'static str,
}

impl Bench {
    fn new() -> Bench {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("notes")).unwrap();
        fs::create_dir(dir.path().join("home")).unwrap();
        Bench {
            dir,
            mode: "system",
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    async fn share(&self, folder: &Path, name: &str, json: bool) -> (Result<u8, Failure>, String) {
        self.share_to(folder, name, json, &self.path("out")).await
    }

    async fn share_to(
        &self,
        folder: &Path,
        name: &str,
        json: bool,
        out: &Path,
    ) -> (Result<u8, Failure>, String) {
        let cli = Cli::try_parse_from([
            "grusmi",
            "daemon",
            "share",
            folder.to_str().unwrap(),
            "--name",
            name,
            "--out",
            out.to_str().unwrap(),
        ])
        .unwrap();
        let mut printed = Vec::new();
        let context = Context {
            environment: Environment {
                home: Some(self.path("home")),
                system_socket: Some(self.path("system")),
                system_unit: Some(self.path("grusmid.service")),
                ..Environment::default()
            },
            answers: None,
            socket: self.path(self.mode),
            json,
            terminal: false,
            display: Display::default(),
            input: &mut io::empty(),
        };
        let result = execute(cli.command, context, &mut printed, &mut io::sink()).await;
        (result, String::from_utf8(printed).unwrap())
    }

    async fn refused(&self, folder: &Path) -> String {
        let failure = self.share(folder, "notes", false).await.0.unwrap_err();
        assert_eq!(failure.code, ErrorCode::Usage, "{failure:?}");
        assert!(!self.path("out").exists());
        failure.message
    }
}

#[tokio::test]
async fn share_tells_the_cost_and_the_three_steps_in_order() {
    let bench = Bench::new();
    let (result, printed) = bench.share(&bench.path("notes"), "notes", false).await;
    assert_eq!(result, Ok(0));
    assert!(
        printed.contains("read and write the whole folder"),
        "{printed}"
    );
    assert!(printed.contains("belongs to grusmi"), "{printed}");
    assert!(printed.contains("only by you and grusmi"), "{printed}");
    let at = |text: &str| {
        printed
            .find(text)
            .unwrap_or_else(|| panic!("{text}: {printed}"))
    };
    let steps = [
        at("/out/share.sh"),
        at("sudo install -D -m 0644"),
        at("sudo systemctl daemon-reload"),
        at("sudo systemctl restart grusmid"),
        at("grusmi node add"),
    ];
    assert!(steps.is_sorted(), "{printed}");
    for name in ["share.sh", "unshare.sh", "folder-notes.conf", "notes.toml"] {
        assert!(bench.path("out").join(name).is_file(), "{name}");
    }
}

#[tokio::test]
async fn share_in_json_has_the_cost_the_steps_and_the_warnings() {
    let bench = Bench::new();
    let (result, printed) = bench.share(&bench.path("notes"), "notes", true).await;
    assert_eq!(result, Ok(0));
    let printed: Value = serde_json::from_str(&printed).unwrap();
    assert_eq!(printed["steps"].as_array().unwrap().len(), 3);
    assert_eq!(printed["files"].as_array().unwrap().len(), 4);
    assert!(!printed["cost"].as_array().unwrap().is_empty());
    assert_eq!(printed["warnings"], serde_json::json!([]));
}

#[tokio::test]
async fn the_scripts_never_land_where_programs_can_write() {
    let bench = Bench::new();
    let notes = bench.path("notes");
    symlink(&notes, bench.path("way")).unwrap();
    for out in [notes.clone(), notes.join("a/b"), bench.path("way/out")] {
        let failure = bench
            .share_to(&notes, "notes", false, &out)
            .await
            .0
            .unwrap_err();
        assert_eq!(failure.code, ErrorCode::Usage, "{}", out.display());
        assert!(
            failure.message.contains("programs could change"),
            "{failure:?}"
        );
        assert_eq!(fs::read_dir(&notes).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn a_whole_home_is_refused() {
    let bench = Bench::new();
    for folder in [bench.path("home"), PathBuf::from("/")] {
        let message = bench.refused(&folder).await;
        assert!(message.contains("whole"), "{message}");
    }
}

#[tokio::test]
async fn a_path_systemd_would_expand_is_refused() {
    let bench = Bench::new();
    for name in [
        "%h", "a b", "a:b", "a'b", "a\"b", "a\\b", "a\nb", "$x", "a;b",
    ] {
        let folder = bench.path(name);
        fs::create_dir(&folder).unwrap();
        bench.refused(&folder).await;
    }
    let accented = bench.path("diseño");
    fs::create_dir(&accented).unwrap();
    assert_eq!(bench.share(&accented, "notes", false).await.0, Ok(0));
}

#[tokio::test]
async fn a_link_or_a_file_is_refused() {
    let bench = Bench::new();
    symlink(bench.path("notes"), bench.path("link")).unwrap();
    fs::create_dir(bench.path("notes/inner")).unwrap();
    fs::write(bench.path("file"), "").unwrap();
    for name in ["link", "link/inner", "file", "missing"] {
        bench.refused(&bench.path(name)).await;
    }
}

#[tokio::test]
async fn the_folder_of_someone_else_is_refused() {
    let bench = Bench::new();
    let message = bench.refused(Path::new("/usr/share")).await;
    assert!(message.contains("owner"), "{message}");
}

#[tokio::test]
async fn a_node_name_the_kernel_would_refuse_is_refused_first() {
    let bench = Bench::new();
    for name in [
        "files",
        "fs",
        "http",
        "openai",
        "Notes",
        "my-notes",
        "sys_notes",
        "a/b",
        "",
    ] {
        let (result, _) = bench.share(&bench.path("notes"), name, false).await;
        assert_eq!(result.unwrap_err().code, ErrorCode::Usage, "{name}");
    }
}

#[tokio::test]
async fn a_folder_with_keys_is_warned_about() {
    let bench = Bench::new();
    fs::create_dir_all(bench.path("notes/project/.git")).unwrap();
    fs::create_dir(bench.path("notes/.ssh")).unwrap();
    let (result, printed) = bench.share(&bench.path("notes"), "notes", false).await;
    assert_eq!(result, Ok(0));
    for name in ["notes/.ssh", "notes/project/.git"] {
        assert!(
            printed.contains(&format!("warning: it has {}", bench.path(name).display())),
            "{printed}"
        );
    }
}

#[tokio::test]
async fn a_daemon_of_the_same_person_needs_no_share() {
    let mut bench = Bench::new();
    bench.mode = "user";
    let _own = UnixListener::bind(bench.path("user")).unwrap();
    let message = bench.refused(&bench.path("notes")).await;
    assert!(message.contains("already runs as you"), "{message}");
}

#[tokio::test]
async fn an_own_daemon_does_not_hide_the_service_from_a_share() {
    let mut bench = Bench::new();
    bench.mode = "user";
    let _own = UnixListener::bind(bench.path("user")).unwrap();
    fs::write(bench.path("grusmid.service"), "").unwrap();
    let (result, printed) = bench.share(&bench.path("notes"), "notes", false).await;
    assert_eq!(result, Ok(0));
    let named = format!("grusmi --socket {} node", bench.path("system").display());
    for step in ["add", "remove"] {
        assert!(printed.contains(&format!("{named} {step}")), "{printed}");
    }
}

#[tokio::test]
async fn a_folder_can_be_shared_while_the_service_is_stopped() {
    let mut bench = Bench::new();
    bench.mode = "user";
    let (result, printed) = bench.share(&bench.path("notes"), "notes", false).await;
    assert_eq!(result, Ok(0));
    assert!(printed.contains(" grusmi node add "), "{printed}");
}

fn entries(path: &Path) -> String {
    let listed = Command::new("getfacl")
        .args(["-R", "-p", "-n"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8(listed.stdout).unwrap()
}

#[test]
fn unshare_removes_exactly_what_share_added() {
    if Command::new("setfacl").arg("--version").output().is_err() {
        eprintln!("setfacl is not installed: the scripts were not run");
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("notes");
    let outside = dir.path().join("outside");
    fs::create_dir_all(folder.join("inner")).unwrap();
    fs::create_dir(folder.join("kept")).unwrap();
    for file in [
        folder.join("private.txt"),
        folder.join("inner/a.txt"),
        outside.clone(),
    ] {
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    symlink(&outside, folder.join("link")).unwrap();
    fs::create_dir(folder.join("closed")).unwrap();
    for (entries, name) in [
        ("u:4242:r-x,d:u:4242:r-x", "kept"),
        ("d:u::rwx,d:g::r-x,d:o::---", "closed"),
    ] {
        let set = Command::new("setfacl")
            .args(["-m", entries])
            .arg(folder.join(name))
            .status()
            .unwrap();
        assert!(set.success());
    }
    let before = entries(dir.path());
    let mut plan = plan(folder.to_str().unwrap(), false);
    plan.owner = "4343".to_owned();
    let run = |name: &str| {
        let files = texts(&plan);
        let (_, text) = files.iter().find(|(path, _)| path == name).unwrap();
        let script = dir.path().join("script");
        fs::write(&script, text.replace("grusmi", "4444")).unwrap();
        let ran = Command::new("sh").arg(&script).output().unwrap();
        fs::remove_file(&script).unwrap();
        assert!(ran.status.success(), "{name}: {ran:?}");
    };
    run("share.sh");
    let shared = entries(dir.path());
    assert!(shared.contains("user:4444:rw-") && shared.contains("default:user:4343:rwx"));
    assert!(!entries(&outside).contains("4444"), "a link was followed");
    let mine = entries(&folder.join("inner"));
    assert!(mine.contains("default:group::---\n"), "{mine}");
    assert!(mine.contains("default:other::---\n"), "{mine}");
    let kept = entries(&folder.join("closed"));
    assert!(kept.contains("default:group::r-x"), "{kept}");
    run("share.sh");
    assert_eq!(entries(dir.path()), shared);
    run("unshare.sh");
    assert_eq!(entries(dir.path()), before);
    run("unshare.sh");
    assert_eq!(entries(dir.path()), before);
}

#[test]
fn a_folder_that_became_a_link_is_not_touched() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("private")).unwrap();
    symlink(root.join("private"), root.join("notes")).unwrap();
    for (name, text) in texts(&plan(root.join("notes").to_str().unwrap(), false)) {
        if !name.ends_with(".sh") {
            continue;
        }
        let ran = Command::new("sh").arg("-c").arg(&text).output().unwrap();
        let printed = String::from_utf8_lossy(&ran.stderr);
        assert_eq!(ran.status.code(), Some(1), "{name}: {ran:?}");
        assert!(printed.contains("goes through a link"), "{name}: {printed}");
    }
}
