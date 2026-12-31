use std::fs;
use std::num::NonZeroU64;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use grusmi_sandbox::{
    Access, BoxOutcome, BoxSpec, Boxes, Ending, Held, Keep, Kept, Layer, Mount, fingerprint,
};
use grusmi_testkit::processes::{waits, waits_for};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio::time;

const IMAGE: &str = "docker.io/library/alpine:3.20";
const MIB: usize = 1024 * 1024;

fn spec(command: &[&str]) -> BoxSpec {
    BoxSpec {
        image: "sha256:abc".to_owned(),
        command: command.iter().map(|part| (*part).to_owned()).collect(),
        memory_mb: NonZeroU64::new(256).unwrap(),
        time: Duration::from_secs(30),
        stdout: Keep::Whole(MIB),
        stderr: Keep::Last(8 * 1024),
        mounts: Vec::new(),
        workdir: None,
    }
}

fn whole(bytes: &[u8]) -> Kept {
    Kept {
        bytes: bytes.to_vec(),
        cut: false,
    }
}

fn eventually(done: impl Fn() -> bool) -> bool {
    (0..500).any(|_| {
        let ended = done();
        if !ended {
            std::thread::sleep(Duration::from_millis(20));
        }
        ended
    })
}

fn alive(pid: &str) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.split_whitespace()
            .nth(2)
            .is_none_or(|state| state != "Z")
    })
}

struct FakePodman {
    dir: TempDir,
}

impl FakePodman {
    fn new(run: &str) -> FakePodman {
        let dir = TempDir::new().unwrap();
        let program = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake/podman");
        symlink(program, dir.path().join("podman")).unwrap();
        FakePodman { dir }.answering("run", run)
    }

    fn answering(self, subcommand: &str, script: &str) -> FakePodman {
        fs::write(self.dir.path().join(subcommand), script).unwrap();
        self
    }

    fn boxes(&self) -> Boxes {
        Boxes::new(&self.dir.path().join("podman").to_string_lossy(), "k1")
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.dir.path().join(file)).unwrap_or_default()
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.read("calls")
            .split_terminator("\n\n")
            .map(|call| call.lines().map(str::to_owned).collect())
            .collect()
    }

    fn name(&self) -> String {
        let calls = self.calls();
        let run = calls.iter().find(|call| call[0] == "run").unwrap();
        run.iter()
            .find_map(|argument| argument.strip_prefix("--name="))
            .unwrap()
            .to_owned()
    }

    fn removals(&self) -> usize {
        let removal = ["rm", "--force", "--time=0", "--ignore", &self.name()];
        self.calls().iter().filter(|call| **call == removal).count()
    }

    fn wait_for_pid(&self) -> String {
        assert!(eventually(|| self.read("pid").ends_with('\n')));
        self.read("pid").trim().to_owned()
    }
}

fn stuck() -> String {
    let waits = waits("$folder");
    format!("echo $$ > \"$folder/pid\"; echo partial; {waits}")
}

#[tokio::test]
async fn a_box_is_closed_by_its_arguments() {
    let podman = FakePodman::new("");
    podman
        .boxes()
        .run(&spec(&["compare", "--days", "7"]), b"")
        .await
        .unwrap();
    let name = podman.name();
    assert!(name.starts_with("grusmi-k1-"), "{name}");
    let expected = [
        "run",
        "--interactive",
        &format!("--name={name}"),
        "--label=grusmi.kernel=k1",
        "--pull=never",
        "--network=none",
        "--no-hosts",
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
        "--read-only",
        "--read-only-tmpfs=false",
        "--tmpfs=/tmp:rw,mode=1777,size=131072k",
        "--image-volume=ignore",
        "--memory=256m",
        "--memory-swap=256m",
        "--pids-limit=128",
        "--cpus=1",
        "--timeout=40",
        "--env-host=false",
        "--http-proxy=false",
        "--sdnotify=ignore",
        "--log-driver=none",
        "--detach-keys=",
        "--entrypoint=",
        "--",
        "sha256:abc",
        "compare",
        "--days",
        "7",
    ];
    assert_eq!(podman.calls()[0], expected);
    assert_eq!(podman.removals(), 1);
    assert_eq!(podman.calls().len(), 2);
}

fn mount(source: &Path, target: &str, access: Access) -> Mount {
    Mount {
        source: source.to_path_buf(),
        target: target.to_owned(),
        access,
        layer: None,
    }
}

#[tokio::test]
async fn what_is_mounted_says_whether_its_changes_stay() {
    let podman = FakePodman::new("");
    let mounted = BoxSpec {
        mounts: vec![
            mount(Path::new("/c/work"), "/work", Access::Discarded),
            mount(Path::new("/c/kept"), "/work/kept", Access::Kept),
            mount(Path::new("/c/one file"), "/work/one", Access::ReadOnly),
            Mount {
                layer: Some(Layer {
                    changes: "/c/new".into(),
                    scratch: "/c/scratch".into(),
                }),
                ..mount(Path::new("/c/seen"), "/work/seen", Access::Discarded)
            },
        ],
        workdir: Some("/work".to_owned()),
        ..spec(&["compare"])
    };
    podman.boxes().run(&mounted, b"").await.unwrap();
    let call = &podman.calls()[0];
    let entry = call
        .iter()
        .position(|word| word == "--entrypoint=")
        .unwrap();
    assert_eq!(
        call[entry + 1..],
        [
            "--user=0:0",
            "--volume=/c/work:/work:O",
            "--volume=/c/kept:/work/kept:Z",
            "--volume=/c/one file:/work/one:ro,Z",
            "--volume=/c/seen:/work/seen:O,upperdir=/c/new,workdir=/c/scratch",
            "--workdir=/work",
            "--",
            "sha256:abc",
            "compare",
        ]
    );
}

#[tokio::test]
async fn what_a_box_changes_is_not_kept_in_a_path_that_podman_would_read_as_options() {
    for path in ["/a,ro", "/a:b", "a", "/a\\,b"] {
        let podman = FakePodman::new("");
        let layer = Layer {
            changes: path.into(),
            scratch: "/c/scratch".into(),
        };
        let mounted = BoxSpec {
            mounts: vec![Mount {
                layer: Some(layer),
                ..mount(Path::new("/c/work"), "/work", Access::Discarded)
            }],
            ..spec(&["compare"])
        };
        let error = podman.boxes().run(&mounted, b"").await.unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with(&format!("`{path}` cannot hold"))
        );
        assert!(podman.calls().is_empty());
    }
}

#[tokio::test]
async fn a_path_that_podman_would_read_as_something_else_is_not_mounted() {
    for (source, target) in [("/a:b", "/work"), ("work", "/work"), ("/a", "/work/a:O")] {
        let podman = FakePodman::new("");
        let mounted = BoxSpec {
            mounts: vec![mount(Path::new(source), target, Access::Discarded)],
            ..spec(&["compare"])
        };
        let error = podman.boxes().run(&mounted, b"").await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "`{source}` cannot be mounted: its path must be whole, in UTF-8 and without `:`"
            )
        );
        assert!(podman.calls().is_empty());
    }
}

#[tokio::test]
async fn every_box_has_its_own_name() {
    let podman = FakePodman::new("");
    let boxes = podman.boxes();
    boxes.run(&spec(&["true"]), b"").await.unwrap();
    boxes.run(&spec(&["true"]), b"").await.unwrap();
    podman.boxes().run(&spec(&["true"]), b"").await.unwrap();
    let mut names: Vec<String> = podman
        .calls()
        .into_iter()
        .filter(|call| call[0] == "run")
        .map(|call| call[2].clone())
        .collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 3, "{names:?}");
}

#[tokio::test]
async fn the_input_goes_in_and_both_outputs_come_back_apart() {
    let podman = FakePodman::new("cat; echo careful >&2; exit 3");
    let outcome = podman
        .boxes()
        .run(&spec(&["compare"]), b"a\0b")
        .await
        .unwrap();
    assert_eq!(
        outcome,
        BoxOutcome {
            ending: Ending::Exited(3),
            stdout: whole(b"a\0b"),
            stderr: whole(b"careful\n"),
        }
    );
}

#[tokio::test]
async fn a_command_that_ignores_its_input_is_not_an_error() {
    let podman = FakePodman::new("exec <&-; echo done");
    let outcome = podman
        .boxes()
        .run(&spec(&["compare"]), &vec![b'x'; MIB])
        .await
        .unwrap();
    assert_eq!(outcome.ending, Ending::Exited(0));
    assert_eq!(outcome.stdout, whole(b"done\n"));
}

#[tokio::test]
async fn a_box_that_never_started_is_an_error_of_the_box() {
    for status in ["exit 125", "echo created"] {
        let podman = FakePodman::new("echo 'Error: image not known' >&2; exit 125")
            .answering("container", status);
        let error = podman
            .boxes()
            .run(&spec(&["compare"]), b"")
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "the box did not start: Error: image not known"
        );
        let name = podman.name();
        let inspect = ["container", "inspect", "--format={{.State.Status}}", &name];
        assert_eq!(podman.calls()[1], inspect);
        assert_eq!(podman.removals(), 1);
    }
}

#[tokio::test]
async fn a_command_may_end_with_the_codes_podman_uses() {
    for code in [125, 126, 127] {
        let podman = FakePodman::new(&format!("exit {code}")).answering("container", "echo exited");
        let outcome = podman.boxes().run(&spec(&["compare"]), b"").await.unwrap();
        assert_eq!(outcome.ending, Ending::Exited(code));
    }
}

#[tokio::test]
async fn a_whole_output_fits_up_to_its_limit() {
    let podman = FakePodman::new("printf 12345");
    let mut asked = spec(&["compare"]);
    asked.stdout = Keep::Whole(5);
    let outcome = podman.boxes().run(&asked, b"").await.unwrap();
    assert_eq!(outcome.ending, Ending::Exited(0));
    assert_eq!(outcome.stdout, whole(b"12345"));
}

#[tokio::test]
async fn a_whole_output_past_its_limit_ends_the_box() {
    let podman = FakePodman::new("echo $$ > \"$folder/pid\"; exec yes");
    let mut asked = spec(&["compare"]);
    asked.stdout = Keep::Whole(5);
    let outcome = podman.boxes().run(&asked, b"").await.unwrap();
    assert_eq!(outcome.ending, Ending::TooMuchOutput);
    assert_eq!(
        outcome.stdout,
        Kept {
            bytes: b"y\ny\ny".to_vec(),
            cut: true,
        }
    );
    assert!(!alive(&podman.wait_for_pid()));
    assert_eq!(podman.removals(), 1);
}

#[tokio::test]
async fn the_last_bytes_of_an_output_say_that_it_was_cut() {
    let podman = FakePodman::new("head -c 100000 /dev/zero; printf end; printf 123 >&2");
    let mut asked = spec(&["compare"]);
    asked.stdout = Keep::Last(4);
    asked.stderr = Keep::Last(3);
    let outcome = podman.boxes().run(&asked, b"").await.unwrap();
    assert_eq!(outcome.ending, Ending::Exited(0));
    assert_eq!(
        outcome.stdout,
        Kept {
            bytes: b"\0end".to_vec(),
            cut: true,
        }
    );
    assert_eq!(outcome.stderr, whole(b"123"));
}

#[tokio::test]
async fn the_deadline_ends_the_box_and_keeps_what_it_said() {
    let podman = FakePodman::new(&stuck());
    let mut asked = spec(&["compare"]);
    asked.time = Duration::from_millis(500);
    let started = Instant::now();
    let outcome = podman.boxes().run(&asked, b"").await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(outcome.ending, Ending::TimedOut);
    assert_eq!(outcome.stdout, whole(b"partial\n"));
    assert!(!alive(&podman.wait_for_pid()));
    assert_eq!(podman.removals(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_box_is_removed() {
    let podman = FakePodman::new(&stuck());
    let boxes = podman.boxes();
    let running = tokio::spawn(async move { boxes.run(&spec(&["compare"]), b"").await });
    let pid = podman.wait_for_pid();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert!(eventually(|| !alive(&pid)));
    assert!(eventually(|| podman.removals() == 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_that_is_starting_is_removed_once_it_started() {
    let podman = FakePodman::new(&stuck()).answering(
        "container",
        "[ -e \"$folder/up\" ] && echo running || echo created",
    );
    let boxes = Arc::new(podman.boxes());
    let started = Arc::clone(&boxes);
    let running = tokio::spawn(async move { started.run(&spec(&["compare"]), b"").await });
    let pid = podman.wait_for_pid();
    running.abort();
    assert!(!boxes.settled(Duration::from_millis(300)).await);
    assert!(alive(&pid));
    assert_eq!(podman.removals(), 0);
    fs::write(podman.dir.path().join("up"), "").unwrap();
    assert!(boxes.settled(Duration::from_secs(20)).await);
    assert!(!alive(&pid));
    assert_eq!(podman.removals(), 1);
}

struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn guard() -> (Held, Arc<AtomicBool>) {
    let let_go = Arc::new(AtomicBool::new(false));
    (Box::new(Guard(Arc::clone(&let_go))), let_go)
}

fn is_a_zombie(pid: &str) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.split_whitespace().nth(2) == Some("Z"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_box_holds_what_it_uses_until_it_ended() {
    let podman = FakePodman::new(&stuck()).answering(
        "container",
        "[ -e \"$folder/up\" ] && echo running || echo created",
    );
    let boxes = Arc::new(podman.boxes());
    let (held, let_go) = guard();
    let started = Arc::clone(&boxes);
    let running =
        tokio::spawn(async move { started.run_holding(&spec(&["compare"]), b"", held).await });
    let pid = podman.wait_for_pid();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    time::sleep(Duration::from_millis(300)).await;
    assert!(alive(&pid));
    assert!(!let_go.load(Ordering::Relaxed));
    fs::write(podman.dir.path().join("up"), "").unwrap();
    assert!(eventually(|| let_go.load(Ordering::Relaxed)));
    assert!(!alive(&pid));
    assert_eq!(podman.removals(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_that_could_not_be_removed_holds_what_it_uses() {
    let podman = FakePodman::new(&stuck()).answering("rm", "[ -e \"$folder/free\" ] || exit 1");
    let mut asked = spec(&["compare"]);
    asked.time = Duration::from_millis(500);
    let boxes = podman.boxes();
    let (held, let_go) = guard();
    let outcome = boxes.run_holding(&asked, b"", held).await.unwrap();
    assert_eq!(outcome.ending, Ending::TimedOut);
    time::sleep(Duration::from_millis(300)).await;
    assert!(!let_go.load(Ordering::Relaxed));
    fs::write(podman.dir.path().join("free"), "").unwrap();
    assert!(eventually(|| let_go.load(Ordering::Relaxed)));
}

#[tokio::test]
async fn a_box_that_ended_by_itself_holds_nothing() {
    let podman = FakePodman::new("echo done").answering("rm", "exit 1");
    let (held, let_go) = guard();
    let outcome = podman
        .boxes()
        .run_holding(&spec(&["compare"]), b"", held)
        .await
        .unwrap();
    assert_eq!(outcome.stdout, whole(b"done\n"));
    assert!(let_go.load(Ordering::Relaxed));
    assert_eq!(podman.removals(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_group_of_a_client_stays_its_own_until_it_is_killed() {
    let leaving = waits_for("$folder", "leave");
    let answering = waits_for("$folder", "answer");
    let podman = FakePodman::new(&format!("echo $$ > \"$folder/pid\"; {leaving}"))
        .answering("container", &format!("{answering}; echo running"));
    let boxes = Arc::new(podman.boxes());
    let started = Arc::clone(&boxes);
    let running = tokio::spawn(async move { started.run(&spec(&["compare"]), b"").await });
    let pid = podman.wait_for_pid();
    running.abort();
    assert!(eventually(|| podman.calls().len() == 2));
    fs::write(podman.dir.path().join("leave"), "").unwrap();
    assert!(eventually(|| !alive(&pid)));
    time::sleep(Duration::from_millis(500)).await;
    assert!(is_a_zombie(&pid), "somebody else can take its number");
    fs::write(podman.dir.path().join("answer"), "").unwrap();
    assert!(boxes.settled(Duration::from_secs(20)).await);
    assert!(!is_a_zombie(&pid));
}

#[tokio::test]
async fn a_long_answer_of_podman_is_read_while_it_is_awaited() {
    let podman = FakePodman::new("echo done").answering(
        "rm",
        "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2; echo x > \"$folder/removed\"",
    );
    let started = Instant::now();
    podman.boxes().run(&spec(&["compare"]), b"").await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(podman.read("removed"), "x\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_box_holds_is_let_go_once_the_box_is_gone() {
    let podman = FakePodman::new(&stuck()).answering(
        "container",
        "[ -e \"$folder/up\" ] && echo running || echo created",
    );
    let boxes = Arc::new(podman.boxes());
    let started = Arc::clone(&boxes);
    let (held, is_free) = guard();
    let running = tokio::spawn(async move {
        let spec = spec(&["compare"]);
        started.run_holding(&spec, b"", held).await
    });
    podman.wait_for_pid();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert!(!boxes.settled(Duration::from_millis(300)).await);
    assert!(!is_free.load(Ordering::Relaxed));
    fs::write(podman.dir.path().join("up"), "").unwrap();
    assert!(eventually(|| is_free.load(Ordering::Relaxed)));
    assert_eq!(podman.removals(), 1);
}

#[test]
fn a_runtime_that_stops_removes_its_boxes() {
    let podman = FakePodman::new(&stuck());
    let boxes = podman.boxes();
    let runtime = Runtime::new().unwrap();
    runtime.spawn(async move { boxes.run(&spec(&["compare"]), b"").await });
    let pid = podman.wait_for_pid();
    drop(runtime);
    assert!(eventually(|| !alive(&pid)));
    assert!(eventually(|| podman.removals() == 1));
}

#[tokio::test]
async fn a_removal_that_fails_keeps_the_outcome() {
    let podman = FakePodman::new("echo done").answering("rm", "exit 1");
    let outcome = podman.boxes().run(&spec(&["compare"]), b"").await.unwrap();
    assert_eq!(outcome.stdout, whole(b"done\n"));
}

#[tokio::test]
async fn a_box_needs_a_command() {
    let podman = FakePodman::new("");
    let error = podman.boxes().run(&spec(&[]), b"").await.unwrap_err();
    assert_eq!(error.to_string(), "the command is empty");
    assert!(podman.calls().is_empty());
}

#[tokio::test]
async fn a_missing_podman_is_named() {
    let boxes = Boxes::new("definitely-not-podman", "k1");
    let missing = "`definitely-not-podman` not found";
    let error = boxes.run(&spec(&["true"]), b"").await.unwrap_err();
    assert_eq!(error.to_string(), missing);
    let error = boxes.remove_leftovers().await.unwrap_err();
    assert_eq!(error.to_string(), missing);
    let error = boxes.has_image("sha256:abc").await.unwrap_err();
    assert_eq!(error.to_string(), missing);
}

#[tokio::test]
async fn leftovers_are_removed_by_the_label_of_their_kernel() {
    let podman = FakePodman::new("");
    podman.boxes().remove_leftovers().await.unwrap();
    let removal = [
        "rm",
        "--force",
        "--time=0",
        "--filter=label=grusmi.kernel=k1",
    ];
    assert_eq!(podman.calls(), [removal]);
    let failing = FakePodman::new("").answering("rm", "echo 'Error: locked' >&2; exit 125");
    let error = failing.boxes().remove_leftovers().await.unwrap_err();
    assert_eq!(error.to_string(), "podman rm failed: Error: locked");
}

#[tokio::test]
async fn an_image_is_looked_for_and_never_pulled() {
    for (script, answer) in [
        ("exit 0", Some(true)),
        ("exit 1", Some(false)),
        ("exit 125", None),
    ] {
        let podman = FakePodman::new("").answering("image", script);
        let found = podman.boxes().has_image("sha256:abc").await;
        assert_eq!(found.ok(), answer, "{script}");
        assert_eq!(podman.calls(), [["image", "exists", "sha256:abc"]]);
    }
}

#[test]
fn fingerprints_are_stable_and_distinct() {
    assert_eq!(fingerprint(Path::new("/a")), fingerprint(Path::new("/a")));
    assert_ne!(fingerprint(Path::new("/a")), fingerprint(Path::new("/b")));
    assert_eq!(fingerprint(Path::new("/a")).len(), 12);
}

const NEEDED_BY_PODMAN: [&str; 6] = [
    "DBUS_SESSION_BUS_ADDRESS",
    "HOME",
    "PATH",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
];
const ADDED_BY_SH: [&str; 4] = ["OLDPWD", "PWD", "SHLVL", "_"];

#[tokio::test]
async fn podman_starts_with_nothing_of_the_daemon_but_what_it_needs() {
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let write = "env >> \"$folder/environment\"";
    let podman = FakePodman::new(&format!("{write}; exit 125"))
        .answering("container", &format!("{write}; echo created"))
        .answering("rm", write)
        .answering("image", write);
    let boxes = podman.boxes();
    boxes.run(&spec(&["compare"]), b"").await.unwrap_err();
    boxes.has_image("sha256:abc").await.unwrap();
    boxes.remove_leftovers().await.unwrap();
    let environment = podman.read("environment");
    let names: Vec<&str> = environment
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names.iter().filter(|name| **name == "PATH").count(), 5);
    let is_known = |name: &&str| NEEDED_BY_PODMAN.contains(name) || ADDED_BY_SH.contains(name);
    let others: Vec<&&str> = names.iter().filter(|name| !is_known(name)).collect();
    assert!(others.is_empty(), "{others:?}");
}

async fn tried(podman: &FakePodman, time: Duration) -> Result<(), String> {
    let boxes = podman.boxes();
    let tried = boxes.try_out("sha256:abc", time).await;
    assert_eq!(podman.removals(), 1);
    tried.map_err(|error| error.to_string())
}

#[tokio::test]
async fn trying_a_box_runs_something_harmless_and_needs_it_to_end() {
    let long = Duration::from_secs(30);
    let podman = FakePodman::new("");
    assert_eq!(tried(&podman, long).await, Ok(()));
    let run = &podman.calls()[0];
    assert_eq!(run[run.len() - 3..], ["--", "sha256:abc", "true"]);
    assert_eq!(tried(&FakePodman::new("exit 1"), long).await, Ok(()));
    assert_eq!(
        tried(&FakePodman::new(&stuck()), Duration::from_secs(1)).await,
        Err("a box that should end at once did not end in 1 s".to_owned())
    );
    let noisy = FakePodman::new("head -c 100000 /dev/zero");
    assert_eq!(
        tried(&noisy, long).await,
        Err("a box that should say nothing wrote too much".to_owned())
    );
}

#[tokio::test]
async fn an_image_without_the_harmless_program_still_proves_that_boxes_start() {
    let long = Duration::from_secs(30);
    let missing = |code: u8| {
        FakePodman::new(&format!("echo 'Error: crun: not found' >&2; exit {code}"))
            .answering("container", "echo created")
    };
    assert_eq!(tried(&missing(127), long).await, Ok(()));
    assert_eq!(
        tried(&missing(125), long).await,
        Err("the box did not start: Error: crun: not found".to_owned())
    );
}

fn podman(arguments: &[&str]) -> String {
    let output = Command::new("podman").args(arguments).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn image_id() -> String {
    let id = podman(&["image", "inspect", "--format={{.Id}}", IMAGE]);
    format!("sha256:{id}")
}

fn alpine(command: &[&str]) -> BoxSpec {
    BoxSpec {
        image: image_id(),
        ..spec(command)
    }
}

struct RealPodman {
    kernel: String,
    boxes: Arc<Boxes>,
    _dir: TempDir,
}

impl RealPodman {
    fn new() -> RealPodman {
        let dir = TempDir::new().unwrap();
        let kernel = fingerprint(dir.path());
        RealPodman {
            boxes: Arc::new(Boxes::new("podman", &kernel)),
            kernel,
            _dir: dir,
        }
    }

    fn left(&self) -> String {
        podman(&[
            "ps",
            "--all",
            "--external",
            &format!("--filter=name=grusmi-{}-", self.kernel),
            "--format={{.Names}} {{.Status}}",
        ])
    }

    async fn shell(&self, script: &str) -> BoxOutcome {
        let outcome = self
            .boxes
            .run(&alpine(&["sh", "-c", script]), b"")
            .await
            .unwrap();
        assert_eq!(self.left(), "");
        outcome
    }
}

fn text(outcome: &BoxOutcome) -> String {
    String::from_utf8(outcome.stdout.bytes.clone()).unwrap()
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn a_box_reaches_nothing_outside() {
    let real = RealPodman::new();
    let home = std::env::var("HOME").unwrap();
    let outcome = real
        .shell(&format!(
            "grep -E '^(CapEff|CapBnd|NoNewPrivs)' /proc/self/status; \
             ls /sys/class/net; ls -d {home}; \
             wget -q -T 2 -O /dev/null http://1.1.1.1 && echo NET; \
             touch /written && echo ROOT; touch /dev/shm/written && echo SHM; \
             touch /tmp/written && echo tmp; \
             cat /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory.swap.max \
               /sys/fs/cgroup/pids.max /sys/fs/cgroup/cpu.max; \
             env | cut -d= -f1 | sort | tr '\\n' ' '"
        ))
        .await;
    assert_eq!(
        text(&outcome),
        "CapEff:\t0000000000000000\n\
         CapBnd:\t0000000000000000\n\
         NoNewPrivs:\t1\n\
         lo\ntmp\n268435456\n0\n128\n100000 100000\n\
         HOME HOSTNAME PATH PWD SHLVL container "
    );
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn any_data_reaches_the_command_as_it_is() {
    let real = RealPodman::new();
    let every_byte: Vec<u8> = (0..=u8::MAX).cycle().take(MIB).collect();
    for data in [
        &b"--help"[..],
        b"a\0b\0",
        b"",
        b"\x10\x11 after",
        &every_byte,
    ] {
        let outcome = real.boxes.run(&alpine(&["cat"]), data).await.unwrap();
        assert_eq!(outcome.ending, Ending::Exited(0));
        assert!(outcome.stdout == whole(data), "{} bytes", data.len());
        assert_eq!(outcome.stderr, whole(b""));
    }
    assert_eq!(real.left(), "");
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn a_command_may_leave_its_input_unread() {
    let real = RealPodman::new();
    for command in [&["true"][..], &["sleep", "1"]] {
        let outcome = real
            .boxes
            .run(&alpine(command), &vec![b'x'; MIB])
            .await
            .unwrap();
        assert_eq!(outcome.ending, Ending::Exited(0), "{command:?}");
    }
    assert_eq!(real.left(), "");
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn an_endless_output_is_cut_by_its_limit_or_by_the_deadline() {
    let real = RealPodman::new();
    let endless = alpine(&["sh", "-c", "yes & yes & wait"]);
    let started = Instant::now();
    let outcome = real.boxes.run(&endless, b"").await.unwrap();
    assert_eq!(outcome.ending, Ending::TooMuchOutput);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(real.left(), "");
    let last = BoxSpec {
        stdout: Keep::Last(64 * 1024),
        time: Duration::from_secs(2),
        ..endless
    };
    let outcome = real.boxes.run(&last, b"").await.unwrap();
    assert_eq!(outcome.ending, Ending::TimedOut);
    assert!(outcome.stdout.cut);
    assert_eq!(outcome.stdout.bytes.len(), 64 * 1024);
    assert_eq!(real.left(), "");
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn children_end_with_their_command() {
    let real = RealPodman::new();
    let started = Instant::now();
    let outcome = real.shell("sleep 25 & sleep 25 & echo done").await;
    assert_eq!(text(&outcome), "done\n");
    assert!(started.elapsed() < Duration::from_secs(10));
    let forks = real
        .shell("i=0; while [ $i -lt 200 ]; do sleep 5 & i=$((i+1)); done; echo all")
        .await;
    assert_ne!(forks.ending, Ending::Exited(0), "{forks:?}");
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn memory_and_temporary_files_have_a_limit() {
    let real = RealPodman::new();
    let outcome = real
        .shell("head -c 200m /dev/zero > /tmp/big; wc -c < /tmp/big")
        .await;
    assert_eq!(text(&outcome), format!("{}\n", 128 * MIB));
    let outcome = real.shell("exec tail -c 400m /dev/zero").await;
    assert_eq!(outcome.ending, Ending::Exited(137));
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn a_cancelled_box_leaves_no_container() {
    let real = RealPodman::new();
    for wait in [0, 10, 20, 30, 40, 50, 60, 70, 80, 100, 150, 1_000] {
        let boxes = Arc::clone(&real.boxes);
        let slow = alpine(&["sleep", "25"]);
        let running = tokio::spawn(async move { boxes.run(&slow, b"").await });
        time::sleep(Duration::from_millis(wait)).await;
        running.abort();
        assert!(running.await.unwrap_err().is_cancelled());
        assert!(real.boxes.settled(Duration::from_secs(60)).await);
        assert_eq!(real.left(), "", "after {wait} ms");
    }
}

#[test]
#[ignore = "needs podman and the alpine image"]
fn a_daemon_that_stops_leaves_no_container() {
    let real = RealPodman::new();
    let runtime = Runtime::new().unwrap();
    let boxes = Arc::clone(&real.boxes);
    let slow = alpine(&["sleep", "25"]);
    runtime.spawn(async move { boxes.run(&slow, b"").await });
    assert!(eventually(|| real.left().contains("Up")));
    drop(runtime);
    let stopping = Runtime::new().unwrap();
    assert!(stopping.block_on(real.boxes.settled(Duration::from_secs(30))));
    assert_eq!(real.left(), "");
}

fn abandon(real: &RealPodman) {
    podman(&[
        "run",
        "--detach",
        "--rm",
        "--pull=never",
        "--network=none",
        &format!("--name=grusmi-{}-left", real.kernel),
        &format!("--label=grusmi.kernel={}", real.kernel),
        &image_id(),
        "sleep",
        "25",
    ]);
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn each_daemon_removes_only_the_boxes_it_left() {
    let mine = RealPodman::new();
    let other = RealPodman::new();
    abandon(&mine);
    abandon(&other);
    mine.boxes.remove_leftovers().await.unwrap();
    let (left, kept) = (mine.left(), other.left());
    other.boxes.remove_leftovers().await.unwrap();
    other.boxes.remove_leftovers().await.unwrap();
    assert_eq!(left, "");
    assert!(kept.contains("Up"), "{kept}");
    assert_eq!(other.left(), "");
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn a_box_that_cannot_start_is_told_from_a_command_that_fails() {
    let real = RealPodman::new();
    let missing = format!("sha256:{}", "a".repeat(64));
    assert!(!real.boxes.has_image(&missing).await.unwrap());
    assert!(real.boxes.has_image(&image_id()).await.unwrap());
    let without_image = BoxSpec {
        image: missing,
        ..alpine(&["true"])
    };
    for asked in [
        without_image,
        alpine(&["not-a-program"]),
        alpine(&["/etc/passwd"]),
    ] {
        let error = real.boxes.run(&asked, b"").await.unwrap_err().to_string();
        assert!(error.starts_with("the box did not start: "), "{error}");
        assert_eq!(real.left(), "");
    }
    for code in [1, 125, 126, 127] {
        let outcome = real.shell(&format!("exit {code}")).await;
        assert_eq!(outcome.ending, Ending::Exited(code));
    }
    let outcome = real.shell("sh -c 'kill -9 $$'; exit $?").await;
    assert_eq!(outcome.ending, Ending::Exited(137));
}

struct Project {
    dir: TempDir,
}

impl Project {
    fn new() -> Project {
        let dir = TempDir::new().unwrap();
        for folder in ["copy/tests", "original/tests"] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        for (path, content) in [
            ("copy/run", "changed\n"),
            ("copy/tests/one", "cheat\n"),
            ("copy/tests/extra", "cheat\n"),
            ("copy/Makefile", "cheat\n"),
            ("original/tests/one", "original\n"),
            ("original/Makefile", "original\n"),
        ] {
            fs::write(dir.path().join(path), content).unwrap();
        }
        Project { dir }
    }

    fn path(&self, path: &str) -> std::path::PathBuf {
        self.dir.path().join(path)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }

    fn spec(&self, script: &str, access: Access, protected: &[(&str, Access)]) -> BoxSpec {
        let mut mounts = vec![mount(&self.path("copy"), "/work", access)];
        mounts.extend(protected.iter().map(|(name, access)| {
            let original = self.path("original").join(name);
            mount(&original, &format!("/work/{name}"), *access)
        }));
        BoxSpec {
            mounts,
            workdir: Some("/work".to_owned()),
            ..alpine(&["sh", "-c", script])
        }
    }
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn a_box_works_on_a_copy_without_changing_it() {
    let real = RealPodman::new();
    let project = Project::new();
    let protected = [("tests", Access::ReadOnly), ("Makefile", Access::ReadOnly)];
    let script = "cat run tests/one Makefile; ls tests; echo x > run && echo x > new && ls .; \
        for change in 'rm tests/one' 'echo x > tests/one' 'echo x > tests/two' \
          'chmod 777 tests/one' 'chmod 777 tests' 'mv tests old' 'rm -rf tests' 'umount tests' \
          'echo x > Makefile' 'rm Makefile' 'mv new Makefile'; do \
          sh -c \"$change\" 2>/dev/null && echo \"$change\"; \
        done; cat tests/one Makefile";
    let spec = project.spec(script, Access::Discarded, &protected);
    let outcome = real.boxes.run(&spec, b"").await.unwrap();
    assert_eq!(
        text(&outcome),
        "changed\noriginal\noriginal\none\nMakefile\nnew\nrun\ntests\noriginal\noriginal\n",
        "{}",
        String::from_utf8_lossy(&outcome.stderr.bytes)
    );
    assert_eq!(project.read("copy/run"), "changed\n");
    assert_eq!(project.read("copy/tests/one"), "cheat\n");
    assert_eq!(project.read("copy/tests/extra"), "cheat\n");
    assert!(!project.path("copy/new").exists());
    assert_eq!(project.read("original/tests/one"), "original\n");
    assert!(!project.path("original/tests/two").exists());
    assert_eq!(project.read("original/Makefile"), "original\n");
    assert_eq!(real.left(), "");
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn a_protected_place_is_there_even_if_the_copy_lost_it() {
    let real = RealPodman::new();
    let project = Project::new();
    fs::remove_dir_all(project.path("copy/tests")).unwrap();
    fs::remove_file(project.path("copy/Makefile")).unwrap();
    let protected = [("tests", Access::ReadOnly), ("Makefile", Access::ReadOnly)];
    let spec = project.spec("cat tests/one Makefile", Access::Discarded, &protected);
    let outcome = real.boxes.run(&spec, b"").await.unwrap();
    assert_eq!(text(&outcome), "original\noriginal\n");
    assert!(!project.path("copy/tests").exists());
    assert!(!project.path("copy/Makefile").exists());
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn what_a_box_may_keep_stays_and_can_be_mounted_again() {
    let real = RealPodman::new();
    let project = Project::new();
    let script = "echo fixed > run; mkdir made; echo x > made/file; ln -s /etc/passwd link";
    let spec = project.spec(script, Access::Kept, &[]);
    let outcome = real.boxes.run(&spec, b"").await.unwrap();
    assert_eq!(outcome.ending, Ending::Exited(0), "{outcome:?}");
    assert_eq!(project.read("copy/run"), "fixed\n");
    assert_eq!(project.read("copy/made/file"), "x\n");
    fs::write(project.path("copy/run"), "again\n").unwrap();
    fs::remove_file(project.path("copy/made/file")).unwrap();
    for access in [Access::Discarded, Access::Kept] {
        let spec = project.spec("cat run; readlink link", access, &[]);
        let outcome = real.boxes.run(&spec, b"").await.unwrap();
        assert_eq!(text(&outcome), "again\n/etc/passwd\n", "{access:?}");
    }
    assert_eq!(real.left(), "");
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn a_real_box_is_tried_with_and_without_the_harmless_program() {
    let real = RealPodman::new();
    let time = Duration::from_secs(60);
    assert_eq!(real.boxes.try_out(&image_id(), time).await, Ok(()));
    let label = format!("grusmi.test={}", real.kernel);
    let folder = TempDir::new().unwrap();
    fs::write(
        folder.path().join("Containerfile"),
        "FROM scratch\nCOPY Containerfile /\n",
    )
    .unwrap();
    let context = folder.path().to_str().unwrap();
    let bare = podman(&["build", "--quiet", "--label", &label, context]);
    let tried = real.boxes.try_out(&format!("sha256:{bare}"), time).await;
    podman(&["image", "rm", &bare]);
    assert_eq!(tried, Ok(()));
    let error = real.boxes.try_out(&format!("sha256:{bare}"), time).await;
    assert!(error.is_err());
    assert_eq!(real.left(), "");
}

#[tokio::test]
#[ignore = "needs podman and the alpine image"]
async fn a_box_cancelled_while_it_starts_leaves_nothing() {
    let real = RealPodman::new();
    let command = alpine(&["sleep", "60"]);
    for step in 0..30 {
        let running = real.boxes.run(&command, b"");
        let wait = Duration::from_millis(step * 25);
        assert!(time::timeout(wait, running).await.is_err());
        if step % 3 == 2 {
            assert!(real.boxes.settled(Duration::from_secs(60)).await);
        }
    }
    let watching = Command::new("pgrep")
        .args(["--full", "--list-full", &format!("grusmi-{}-", real.kernel)])
        .output()
        .unwrap();
    let watching = String::from_utf8(watching.stdout).unwrap();
    assert_eq!((real.left().as_str(), watching.as_str()), ("", ""));
}

struct Emptied(std::path::PathBuf);

impl Drop for Emptied {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs podman and the alpine image"]
async fn a_cancelled_box_writes_nothing_once_its_folder_is_let_go() {
    let real = RealPodman::new();
    for wait in [0, 100, 300, 1_000] {
        let project = Project::new();
        let copy = project.path("copy");
        let script = "i=0; while true; do i=$((i+1)); mkdir -p d$i; echo x > d$i/f; done";
        let spec = project.spec(script, Access::Kept, &[]);
        let boxes = Arc::clone(&real.boxes);
        let held: Held = Box::new(Emptied(copy.clone()));
        let running = tokio::spawn(async move { boxes.run_holding(&spec, b"", held).await });
        time::sleep(Duration::from_millis(wait)).await;
        assert!(copy.exists());
        running.abort();
        assert!(running.await.unwrap_err().is_cancelled());
        assert!(real.boxes.settled(Duration::from_secs(60)).await);
        time::sleep(Duration::from_millis(100)).await;
        assert!(!copy.exists(), "after {wait} ms");
        assert_eq!(real.left(), "");
    }
}
