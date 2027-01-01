use std::fs;
use std::num::NonZeroU64;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use grusmi_sandbox::{Access, BoxSpec, Boxes, End, Keep, Mount, Serving};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::{Instant, sleep, timeout};

const PATIENCE: Duration = Duration::from_secs(20);

struct FakePodman {
    dir: TempDir,
}

impl FakePodman {
    fn new(run: &str) -> FakePodman {
        let dir = TempDir::new().unwrap();
        let program = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake/podman");
        symlink(program, dir.path().join("podman")).unwrap();
        fs::write(dir.path().join("run"), run).unwrap();
        FakePodman { dir }
    }

    fn boxes(&self) -> Boxes {
        Boxes::new(&self.dir.path().join("podman").to_string_lossy(), "k1")
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default()
    }

    async fn is_removed(&self) {
        let limit = Instant::now() + PATIENCE;
        while !self.calls().contains("rm\n--force") {
            assert!(Instant::now() < limit, "{}", self.calls());
            sleep(Duration::from_millis(20)).await;
        }
    }
}

struct Flag(Arc<AtomicBool>);

impl Drop for Flag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn spec() -> BoxSpec {
    BoxSpec {
        image: "sha256:abc".to_owned(),
        command: vec!["stock-mcp".to_owned()],
        memory_mb: NonZeroU64::new(64).unwrap(),
        time: Duration::from_secs(60),
        stdout: Keep::Last(0),
        stderr: Keep::Last(16),
        mounts: Vec::new(),
        workdir: None,
    }
}

async fn said(serving: &mut Serving, text: &str) -> String {
    serving.stdin.write_all(text.as_bytes()).await.unwrap();
    let mut line = String::new();
    let mut reader = BufReader::new(&mut serving.stdout);
    timeout(PATIENCE, reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    line
}

#[tokio::test]
async fn a_serving_box_talks_for_as_long_as_it_is_held() {
    let podman = FakePodman::new("while read -r line; do echo \"got $line\"; done");
    let released = Arc::new(AtomicBool::new(false));
    let held = Box::new(Flag(Arc::clone(&released)));
    let mut serving = podman.boxes().serve(&spec(), held).unwrap();
    assert_eq!(said(&mut serving, "one\n").await, "got one\n");
    assert_eq!(said(&mut serving, "two\n").await, "got two\n");
    assert!(!released.load(Ordering::SeqCst));
    let Serving {
        stdin,
        stdout: _stdout,
        held,
        epitaph,
    } = serving;
    drop(stdin);
    drop(held);
    let end = epitaph.read(PATIENCE).await.unwrap();
    assert!(matches!(end, End::Exited { code: Some(0), .. }), "{end:?}");
    podman.is_removed().await;
    let limit = Instant::now() + PATIENCE;
    while !released.load(Ordering::SeqCst) {
        assert!(Instant::now() < limit);
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_server_that_does_not_leave_is_removed() {
    let podman = FakePodman::new("trap '' TERM; echo up; while :; do sleep 0.1; done");
    let mut serving = podman.boxes().serve(&spec(), Box::new(())).unwrap();
    assert_eq!(said(&mut serving, "").await, "up\n");
    let began = Instant::now();
    drop(serving.stdin);
    drop(serving.held);
    podman.is_removed().await;
    assert!(began.elapsed() >= Duration::from_secs(2));
    let mut rest = String::new();
    timeout(PATIENCE, serving.stdout.read_to_string(&mut rest))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_server_that_ends_alone_leaves_its_last_words() {
    let podman = FakePodman::new("echo 'a long story about a missing file' >&2; exit 3");
    let serving = podman.boxes().serve(&spec(), Box::new(())).unwrap();
    match serving.epitaph.read(PATIENCE).await.unwrap() {
        End::Exited { code, errors } => {
            assert_eq!(code, Some(3));
            assert!(errors.cut);
            assert_eq!(errors.bytes, b"ut a missing file\n"[2..].to_vec());
        }
        end => panic!("{end:?}"),
    }
    podman.is_removed().await;
}

#[tokio::test]
async fn a_box_that_never_started_says_so() {
    let podman = FakePodman::new("echo 'no such program' >&2; exit 127");
    fs::write(podman.dir.path().join("container"), "echo created").unwrap();
    let serving = podman.boxes().serve(&spec(), Box::new(())).unwrap();
    let end = serving.epitaph.read(PATIENCE).await.unwrap();
    assert!(matches!(end, End::NotStarted { .. }), "{end:?}");
    let missing = Boxes::new("/nowhere/podman", "k1").serve(&spec(), Box::new(()));
    assert!(missing.err().unwrap().0.contains("not found"));
}

#[tokio::test]
async fn a_server_does_not_outlive_its_time() {
    let podman = FakePodman::new("while :; do sleep 0.1; done");
    let short = BoxSpec {
        time: Duration::from_millis(200),
        ..spec()
    };
    let serving = podman.boxes().serve(&short, Box::new(())).unwrap();
    assert_eq!(serving.epitaph.read(PATIENCE).await, Some(End::TooOld));
    podman.is_removed().await;
}

#[tokio::test]
async fn folders_of_a_person_are_shared_between_boxes() {
    let podman = FakePodman::new("cat");
    let mount = |path: &str, target: &str, access| Mount {
        source: path.into(),
        target: target.to_owned(),
        access,
        layer: None,
    };
    let with_folders = BoxSpec {
        mounts: vec![
            mount("/home/ana/bakery", "/data", Access::SharedToRead),
            mount("/home/ana/orders", "/orders", Access::Shared),
        ],
        ..spec()
    };
    let mut serving = podman.boxes().serve(&with_folders, Box::new(())).unwrap();
    assert_eq!(said(&mut serving, "hello\n").await, "hello\n");
    let calls = podman.calls();
    for argument in [
        "--volume=/home/ana/bakery:/data:ro,z",
        "--volume=/home/ana/orders:/orders:z",
        "--network=none",
        "--pull=never",
        "--timeout=70",
    ] {
        assert!(
            calls.lines().any(|line| line == argument),
            "{argument}: {calls}"
        );
    }
}
