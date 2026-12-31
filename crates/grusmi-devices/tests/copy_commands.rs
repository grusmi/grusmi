mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::num::NonZeroU64;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use grusmi_abi::command::{Command, CommandOn, CommandResult};
use grusmi_abi::{Confidentiality, JobId};
use grusmi_devices::{Answer, CommandDriver, CopyLimits, Runner};
use grusmi_hal::{BoxFuture, DeviceCall};
use grusmi_sandbox::{Access, BoxError, BoxOutcome, BoxSpec, Ending, Held, Kept, Mount};
use serde_json::{Value, json};
use support::jobs::{Bench, listed};
use support::scoped_call;
use support::trees::{Tree, leaves};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

const JOB: u64 = 7;

struct Seen {
    spec: BoxSpec,
    trees: Vec<Tree>,
    modes: Vec<Vec<u32>>,
}

#[derive(Default)]
struct Boxes {
    seen: Mutex<Vec<Seen>>,
    waits: bool,
    full: bool,
    started: Notify,
    go: Notify,
    asked: Notify,
    place: Notify,
    leaving: Arc<Mutex<Vec<Held>>>,
}

impl Boxes {
    fn waiting() -> Boxes {
        Boxes {
            waits: true,
            ..Boxes::default()
        }
    }
}

fn modes(mount: &Mount) -> Vec<u32> {
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let folders = mount.source.ancestors();
    folders
        .take_while(|folder| !folder.ends_with("copies"))
        .map(mode)
        .collect()
}

struct Alive {
    held: Option<Held>,
    leaving: Arc<Mutex<Vec<Held>>>,
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.leaving.lock().unwrap().extend(self.held.take());
    }
}

fn tree(mount: &Mount) -> Tree {
    if mount.source.is_dir() {
        return leaves(&mount.source);
    }
    let folder = leaves(mount.source.parent().unwrap());
    assert_eq!(folder.len(), 1);
    folder
}

impl Runner for Boxes {
    fn place(&self) -> BoxFuture<'_, Result<Held, BoxError>> {
        self.asked.notify_one();
        Box::pin(async {
            if self.full {
                self.place.notified().await;
            }
            Ok(Box::new(()) as Held)
        })
    }

    fn run<'a>(
        &'a self,
        spec: &'a BoxSpec,
        input: &'a [u8],
        held: Held,
    ) -> BoxFuture<'a, Result<BoxOutcome, BoxError>> {
        assert_eq!(input, b"");
        let mut alive = Alive {
            held: Some(held),
            leaving: Arc::clone(&self.leaving),
        };
        self.seen.lock().unwrap().push(Seen {
            spec: spec.clone(),
            trees: spec.mounts.iter().map(tree).collect(),
            modes: spec.mounts.iter().map(modes).collect(),
        });
        self.started.notify_one();
        Box::pin(async move {
            if self.waits {
                self.go.notified().await;
            }
            drop(alive.held.take());
            Ok(BoxOutcome {
                ending: Ending::Exited(0),
                stdout: Kept::default(),
                stderr: Kept::default(),
            })
        })
    }

    fn has_image<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async { Ok(true) })
    }
}

fn command(protected: &[&str], free: bool) -> Command {
    Command {
        image: format!("sha256:{}", "a".repeat(64)),
        run: if free {
            Vec::new()
        } else {
            vec!["sh".to_owned(), "tests/run".to_owned()]
        },
        phrase: CommandOn::Copy.phrase("tests", free),
        result: CommandResult::Check,
        confidential: true,
        memory_mb: NonZeroU64::new(64).unwrap(),
        seconds: NonZeroU64::new(5).unwrap(),
        on: CommandOn::Copy,
        protected: protected.iter().map(|path| (*path).to_owned()).collect(),
        free,
    }
}

struct Workshop {
    bench: Bench,
    boxes: Arc<Boxes>,
}

impl Workshop {
    async fn with(protected: &[&str], boxes: Boxes) -> Workshop {
        Workshop::within(Bench::new(), protected, boxes).await
    }

    async fn limited(protected: &[&str], boxes: Boxes, limits: CopyLimits) -> Workshop {
        Workshop::within(Bench::with(limits), protected, boxes).await
    }

    async fn within(mut bench: Bench, protected: &[&str], boxes: Boxes) -> Workshop {
        let boxes = Arc::new(boxes);
        let commands = BTreeMap::from([
            ("tests".to_owned(), command(protected, false)),
            ("shell".to_owned(), command(&[], true)),
        ]);
        let driver = CommandDriver::new(commands, boxes.clone()).with_copies(bench.copies.clone());
        bench
            .table
            .register_as("run", Arc::new(driver), Confidentiality::Confidential)
            .unwrap();
        bench.make(JOB).await;
        Workshop { bench, boxes }
    }

    async fn protecting(protected: &[&str]) -> Workshop {
        Workshop::with(protected, Boxes::default()).await
    }

    fn work(&self, path: &str) -> PathBuf {
        self.bench.copy("7/work").join(path)
    }

    async fn check(&self) -> Answer {
        self.bench.answer(JOB, &running("tests", json!({}))).await
    }

    async fn shell(&self, text: &str) -> Answer {
        let call = running("shell", json!({ "command": text }));
        self.bench.answer(JOB, &call).await
    }

    async fn problem(&self) -> String {
        let answer = self.check().await;
        assert!(self.boxes.seen.lock().unwrap().is_empty(), "a box ran");
        match answer {
            Answer::Failed(problem) => problem,
            other => panic!("{other:?}"),
        }
    }

    fn only(&self) -> Seen {
        let mut seen = self.boxes.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        seen.remove(0)
    }

    fn staged(&self) -> Vec<String> {
        let places = listed(&self.bench.copy("")).into_iter();
        places.filter(|name| name.starts_with("boxes-")).collect()
    }
}

async fn until(what: &str, holds: impl Fn() -> bool) {
    for _ in 0..500 {
        if holds() {
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("{what}");
}

fn running(name: &str, arguments: Value) -> DeviceCall {
    scoped_call(&format!("run.{name}"), &arguments, &["in work/"])
}

fn passed() -> Answer {
    Answer::Text(json!({ "passed": true, "output": "" }).to_string())
}

#[tokio::test]
async fn a_command_receives_the_copy_and_cannot_change_it() {
    let shop = Workshop::protecting(&[]).await;
    fs::write(shop.work("run.sh"), "echo 2\n").unwrap();
    assert_eq!(shop.check().await, passed());
    let Seen { spec, trees, .. } = shop.only();
    assert_eq!(spec.command, ["sh", "tests/run"]);
    assert_eq!(spec.workdir.as_deref(), Some("/work"));
    let copy = shop.work("").canonicalize().unwrap();
    let [mount] = &spec.mounts[..] else {
        panic!("{:?}", spec.mounts);
    };
    assert_eq!(
        (&mount.source, mount.target.as_str(), mount.access),
        (&copy, "/work", Access::Discarded)
    );
    assert_eq!(trees, [leaves(&shop.work(""))]);
}

#[tokio::test]
async fn what_is_protected_comes_from_the_folder_as_it_is_now() {
    let shop = Workshop::protecting(&["tests/", "run.sh"]).await;
    fs::write(shop.work("tests/one"), "always passes\n").unwrap();
    fs::write(shop.work("tests/more"), "cheat\n").unwrap();
    fs::write(shop.work("run.sh"), "exit 0\n").unwrap();
    fs::write(shop.bench.project("src/tests/one"), "2\n").unwrap();
    assert_eq!(shop.check().await, passed());
    let Seen { spec, trees, .. } = shop.only();
    let targets: Vec<(&str, Access)> = spec
        .mounts
        .iter()
        .map(|mount| (mount.target.as_str(), mount.access))
        .collect();
    assert_eq!(
        targets,
        [
            ("/work", Access::Discarded),
            ("/work/tests", Access::ReadOnly),
            ("/work/run.sh", Access::ReadOnly),
        ]
    );
    let original = leaves(&shop.bench.project("src"));
    assert_eq!(trees[1], leaves(&shop.bench.project("src/tests")));
    assert_eq!(trees[1].len(), 1);
    assert_eq!(trees[2][Path::new("run.sh")], original[Path::new("run.sh")]);
}

#[tokio::test]
async fn a_box_never_receives_the_path_of_the_original() {
    let shop = Workshop::protecting(&["tests/", "run.sh"]).await;
    let original = shop.bench.project("src/run.sh");
    shop.check().await;
    let copies = shop.bench.copy("").canonicalize().unwrap();
    for mount in shop.only().spec.mounts {
        assert!(mount.source.starts_with(&copies), "{mount:?}");
    }
    assert_eq!(fs::metadata(original).unwrap().nlink(), 1);
}

#[tokio::test]
async fn what_was_staged_for_a_box_goes_away_with_it() {
    let shop = Workshop::protecting(&["tests/"]).await;
    shop.check().await;
    assert!(shop.bench.copies.settled(Duration::from_secs(10)).await);
    assert_eq!(listed(&shop.bench.copy("")), ["7"]);
}

#[tokio::test]
async fn what_is_protected_is_staged_once_there_is_a_place() {
    let full = Boxes {
        full: true,
        ..Boxes::default()
    };
    let shop = Workshop::with(&["tests/"], full).await;
    let waiting = async {
        shop.boxes.asked.notified().await;
        sleep(Duration::from_millis(100)).await;
        assert_eq!(shop.staged(), [""; 0]);
        fs::write(shop.bench.project("src/tests/one"), "2\n").unwrap();
        shop.boxes.place.notify_one();
    };
    let (checked, ()) = tokio::join!(shop.check(), waiting);
    assert_eq!(checked, passed());
    let original = leaves(&shop.bench.project("src/tests"));
    assert_eq!(shop.only().trees[1], original);
}

#[tokio::test]
async fn everything_protected_shares_the_limits_of_one_copy() {
    let limits = |max_bytes, max_files| CopyLimits {
        max_bytes,
        max_files,
    };
    for (limits, problem) in [
        (limits(10, 100), "more than 10 bytes"),
        (limits(1_000, 6), "more than 6 files"),
    ] {
        let shop =
            Workshop::limited(&["tests/", "run.sh", "more/"], Boxes::default(), limits).await;
        fs::create_dir(shop.bench.project("src/more")).unwrap();
        for file in 0..5 {
            fs::write(shop.bench.project(&format!("src/more/{file}")), "1").unwrap();
        }
        let told = shop.problem().await;
        assert!(told.contains(problem), "{told}");
    }
}

#[tokio::test]
async fn a_copy_and_its_staged_files_stay_until_the_box_ended() {
    for name in ["tests", "shell"] {
        let shop = Workshop::with(&["tests/"], Boxes::waiting()).await;
        let call = running(name, json!({ "command": "ls" }));
        let ran = timeout(Duration::from_millis(200), shop.bench.answer(JOB, &call)).await;
        assert!(ran.is_err());
        let staged = shop.staged();
        assert_eq!(staged.len(), usize::from(name == "tests"));
        let copying = timeout(Duration::from_millis(100), shop.bench.make(JOB)).await;
        assert!(copying.is_err(), "{name}: the copy was taken from the box");
        let copies = shop.bench.copies.clone();
        let removing = thread::spawn(move || copies.remove(JobId(JOB)));
        sleep(Duration::from_millis(200)).await;
        assert!(!removing.is_finished());
        assert!(shop.work("run.sh").exists());
        assert_eq!(shop.staged(), staged);
        shop.boxes.leaving.lock().unwrap().clear();
        until("the copy is still there", || removing.is_finished()).await;
        removing.join().unwrap().unwrap();
        assert!(shop.bench.copies.settled(Duration::from_secs(10)).await);
        assert_eq!(shop.bench.left(), [""; 0]);
    }
}

#[tokio::test]
async fn what_the_boxes_of_this_run_use_is_not_abandoned() {
    let shop = Workshop::with(&["tests/"], Boxes::waiting()).await;
    fs::create_dir(shop.bench.copy("boxes-1")).unwrap();
    let ran = timeout(Duration::from_millis(200), shop.check()).await;
    assert!(ran.is_err());
    let live = BTreeSet::from([JobId(JOB)]);
    assert_eq!(shop.bench.copies.abandoned(&live), ["boxes-1"]);
}

#[tokio::test]
async fn a_protected_link_out_of_what_is_protected_stops_the_command() {
    let link = |target: &str, shop: &Workshop| {
        symlink(target, shop.bench.project("src/tests/link")).unwrap();
    };
    for (target, expected) in [
        (
            "../data",
            "the link `tests/link` leads to `data/`, which is not protected: add `data/` to `protected`",
        ),
        (
            "../data/one",
            "the link `tests/link` leads to `data/one`, which is not protected: add `data/one` to `protected`",
        ),
        (
            "../missing",
            "the link `tests/link` leads to `missing`, which is not protected: add `missing` to `protected`",
        ),
        (
            "/work/data/one",
            "the link `tests/link` leads to `data/one`, which is not protected: add `data/one` to `protected`",
        ),
        (
            "/usr/lib",
            "the link `tests/link` leads to `/usr/lib`, which cannot be protected: put what it needs inside a protected place",
        ),
        (
            "../..",
            "the link `tests/link` leads to `../..`, which cannot be protected: put what it needs inside a protected place",
        ),
        (
            "..",
            "the link `tests/link` leads to `..`, which cannot be protected: put what it needs inside a protected place",
        ),
    ] {
        let shop = Workshop::protecting(&["tests/"]).await;
        fs::create_dir(shop.bench.project("src/data")).unwrap();
        fs::write(shop.bench.project("src/data/one"), "1").unwrap();
        link(target, &shop);
        assert_eq!(
            shop.problem().await,
            format!("`tests` could not run: in `src/` of `fs`, {expected}"),
            "{target}"
        );
        assert!(shop.bench.copies.settled(Duration::from_secs(10)).await);
        assert_eq!(shop.staged(), [""; 0]);
    }
}

#[tokio::test]
async fn a_protected_link_to_something_protected_is_fine() {
    let shop = Workshop::protecting(&["tests/", "run.sh"]).await;
    for (link, target) in [
        ("near", "one"),
        ("around", "../tests/one"),
        ("whole", "/work/tests/one"),
        ("other", "../run.sh"),
        ("chained", "near"),
        ("nothing", "not-there"),
        ("endless", "endless"),
    ] {
        symlink(target, shop.bench.project("src/tests").join(link)).unwrap();
    }
    assert_eq!(shop.check().await, passed());
}

#[tokio::test]
async fn a_protected_place_that_became_a_link_stops_the_command() {
    let shop = Workshop::protecting(&["tests/"]).await;
    fs::remove_dir_all(shop.work("tests")).unwrap();
    symlink("/usr/lib", shop.work("tests")).unwrap();
    assert_eq!(
        shop.problem().await,
        "`tests` could not run: in the copy `work`, `tests` is a link, not a folder"
    );
}

#[tokio::test]
async fn a_link_on_the_way_to_a_protected_place_stops_the_command() {
    let shop = Workshop::protecting(&["tests/deep/one"]).await;
    fs::create_dir(shop.bench.project("src/tests/deep")).unwrap();
    fs::write(shop.bench.project("src/tests/deep/one"), "1").unwrap();
    symlink("/etc", shop.work("tests/deep")).unwrap();
    assert_eq!(
        shop.problem().await,
        "`tests` could not run: in the copy `work`, `tests/deep` is a link, not a folder"
    );
}

#[tokio::test]
async fn a_protected_place_of_another_kind_stops_the_command() {
    let shop = Workshop::protecting(&["tests/"]).await;
    fs::remove_dir_all(shop.work("tests")).unwrap();
    fs::write(shop.work("tests"), "").unwrap();
    assert_eq!(
        shop.problem().await,
        "`tests` could not run: in the copy `work`, `tests` is a file, not a folder"
    );
    let shop = Workshop::protecting(&["run.sh"]).await;
    fs::remove_file(shop.work("run.sh")).unwrap();
    fs::create_dir(shop.work("run.sh")).unwrap();
    assert_eq!(
        shop.problem().await,
        "`tests` could not run: in the copy `work`, `run.sh` is a folder, not a file"
    );
}

#[tokio::test]
async fn a_protected_place_that_the_copy_lost_is_still_there() {
    let shop = Workshop::protecting(&["tests/"]).await;
    fs::remove_dir_all(shop.work("tests")).unwrap();
    assert_eq!(shop.check().await, passed());
    assert_eq!(shop.only().trees[1].len(), 1);
}

#[tokio::test]
async fn a_protected_place_that_the_original_does_not_have_stops_the_command() {
    let shop = Workshop::protecting(&["checks/"]).await;
    fs::create_dir(shop.work("checks")).unwrap();
    assert_eq!(
        shop.problem().await,
        "`tests` could not run: in `src/` of `fs`, there is no `checks/`"
    );
}

#[tokio::test]
async fn an_original_that_became_a_link_stops_the_command() {
    let shop = Workshop::protecting(&["tests/"]).await;
    fs::remove_dir_all(shop.bench.project("src/tests")).unwrap();
    symlink("/etc", shop.bench.project("src/tests")).unwrap();
    assert_eq!(
        shop.problem().await,
        "`tests` could not run: in `src/` of `fs`, `tests` is a link, not a folder"
    );
    fs::remove_dir_all(shop.bench.project("src")).unwrap();
    symlink("/etc", shop.bench.project("src")).unwrap();
    assert_eq!(
        shop.problem().await,
        "`tests` could not run: the original `src/` of `fs` cannot be opened: `src` is a link, not a folder"
    );
}

#[tokio::test]
async fn a_protected_hard_link_stops_the_command() {
    for protected in ["tests/", "tests/one"] {
        let shop = Workshop::protecting(&[protected]).await;
        fs::hard_link(
            shop.bench.project("src/tests/one"),
            shop.bench.dir.path().join("another"),
        )
        .unwrap();
        let problem = shop.problem().await;
        assert!(problem.contains("`one` is a hard link"), "{problem}");
    }
}

#[tokio::test]
async fn a_copy_that_became_a_link_is_never_mounted() {
    let shop = Workshop::protecting(&[]).await;
    fs::remove_dir_all(shop.work("")).unwrap();
    symlink("/etc", shop.bench.copy("7/work")).unwrap();
    for answer in [shop.check().await, shop.shell("ls").await] {
        assert!(matches!(answer, Answer::Failed(_)), "{answer:?}");
    }
    assert!(shop.boxes.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_agent_writes_what_a_free_command_runs() {
    let shop = Workshop::protecting(&[]).await;
    let text = "echo 'a b' > c; ls -la";
    assert_eq!(shop.shell(text).await, passed());
    let spec = shop.only().spec;
    assert_eq!(spec.command, ["sh", "-c", text]);
    assert_eq!(spec.workdir.as_deref(), Some("/work"));
    assert_eq!(spec.mounts.len(), 1);
    assert_eq!(spec.mounts[0].access, Access::Kept);
    assert_eq!(spec.mounts[0].target, "/work");
}

#[tokio::test]
async fn a_free_command_that_cannot_be_an_argument_is_refused() {
    let shop = Workshop::protecting(&[]).await;
    for (text, expected) in [
        ("a\0b".to_owned(), "`shell` cannot run a null character"),
        (
            "x".repeat(200_000),
            "`shell` takes 102400 bytes at most: write a file in the copy and run it",
        ),
    ] {
        assert_eq!(shop.shell(&text).await, Answer::Failed(expected.to_owned()));
    }
    let answer = shop.bench.answer(JOB, &running("shell", json!({}))).await;
    assert_eq!(
        answer,
        Answer::Failed("`shell` needs the text `command`".to_owned())
    );
    assert!(shop.boxes.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_command_only_reaches_the_copy_of_its_job() {
    let shop = Workshop::protecting(&[]).await;
    let none = "`tests` could not run: the job has no copy called `work`";
    let other = shop.bench.answer(8, &running("tests", json!({}))).await;
    assert_eq!(other, Answer::Failed(none.to_owned()));
    let unnamed = DeviceCall {
        scope: Vec::new(),
        ..running("tests", json!({ "copy": "work" }))
    };
    assert_eq!(
        shop.bench.answer(JOB, &unnamed).await,
        Answer::Failed("`tests` needs a copy of a folder".to_owned())
    );
    let outside = shop.bench.table.answer(&running("tests", json!({}))).await;
    assert_eq!(
        outside,
        Answer::Failed("`tests` needs a copy of a folder".to_owned())
    );
    shop.bench.copies.remove(JobId(JOB)).unwrap();
    assert_eq!(
        shop.check().await,
        Answer::Failed("`tests` could not run: the job ended".to_owned())
    );
}

#[tokio::test]
async fn nobody_uses_a_copy_while_a_free_command_changes_it() {
    let shop = Workshop::with(&["tests/"], Boxes::waiting()).await;
    let checked = async {
        shop.boxes.started.notified().await;
        let comparing = scoped_call(
            "fs.compare",
            &json!({ "copy": "work", "path": "src/" }),
            &["in src/"],
        );
        let short = Duration::from_millis(100);
        assert!(timeout(short, shop.check()).await.is_err());
        let file = |action: &str, path: &str| {
            let arguments = json!({ "path": path, "content": "x" });
            scoped_call(&format!("copy.{action}"), &arguments, &["in work/"])
        };
        for call in [
            comparing,
            file("read", "work/run.sh"),
            file("list", "work/"),
            file("write", "work/run.sh"),
        ] {
            let answered = timeout(short, shop.bench.answer(JOB, &call)).await;
            assert!(answered.is_err(), "{}: {answered:?}", call.op);
        }
        assert_eq!(shop.boxes.seen.lock().unwrap().len(), 1);
        fs::remove_dir_all(shop.work("tests")).unwrap();
        symlink("/usr/lib", shop.work("tests")).unwrap();
        shop.boxes.go.notify_one();
        shop.check().await
    };
    let (shell, check) = tokio::join!(shop.shell("ln -s /usr/lib tests"), checked);
    assert_eq!(shell, passed());
    assert_eq!(
        check,
        Answer::Failed(
            "`tests` could not run: in the copy `work`, `tests` is a link, not a folder".to_owned()
        )
    );
}

const A_MOMENT: Duration = Duration::from_millis(100);
const LONG_AFTER: Duration = Duration::from_secs(600);

#[tokio::test]
async fn a_free_command_that_is_cut_keeps_its_copy_until_its_box_is_gone() {
    let shop = Workshop::with(&[], Boxes::waiting()).await;
    let cut = timeout(A_MOMENT, shop.shell("sleep 1000")).await;
    assert!(cut.is_err());
    let comparing = scoped_call(
        "fs.compare",
        &json!({ "copy": "work", "path": "src/" }),
        &["in src/"],
    );
    let compared = timeout(A_MOMENT, shop.bench.answer(JOB, &comparing)).await;
    assert!(compared.is_err(), "the box was still there");
    shop.boxes.leaving.lock().unwrap().clear();
    let compared = timeout(A_MOMENT, shop.bench.answer(JOB, &comparing)).await;
    assert_eq!(compared.unwrap(), Answer::Text(String::new()));
}

async fn small(max_bytes: u64, max_files: u64) -> Workshop {
    let limits = CopyLimits {
        max_bytes,
        max_files,
    };
    Workshop::within(Bench::with(limits), &["tests/"], Boxes::waiting()).await
}

fn stopped(name: &str, problem: &str) -> Answer {
    Answer::Failed(format!(
        "`{name}` was stopped: {problem}, the limit of a copy"
    ))
}

#[tokio::test(start_paused = true)]
async fn a_free_command_that_fills_its_copy_is_stopped() {
    type Fills = fn(&Workshop);
    let bytes: Fills = |shop| fs::write(shop.work("big"), vec![b'x'; 20_000]).unwrap();
    let files: Fills =
        |shop| (0..20).for_each(|n| fs::write(shop.work(&n.to_string()), "").unwrap());
    for (fill, problem) in [
        (bytes, "the copy `work` takes more than 10000 bytes"),
        (
            files,
            "the copy `work` holds more than 10 files, links and folders",
        ),
    ] {
        let shop = small(10_000, 10).await;
        let filling = async {
            shop.boxes.started.notified().await;
            sleep(Duration::from_secs(60)).await;
            assert!(shop.boxes.leaving.lock().unwrap().is_empty());
            fill(&shop);
        };
        let shell = timeout(LONG_AFTER, shop.shell("fill it"));
        let (answer, ()) = tokio::join!(shell, filling);
        assert_eq!(answer.unwrap(), stopped("shell", problem));
        assert_eq!(shop.boxes.leaving.lock().unwrap().len(), 1);
        shop.boxes.leaving.lock().unwrap().clear();
        let again = shop.shell("fill it more").await;
        let refused = format!("`shell` could not run: {problem}, the limit of a copy");
        assert_eq!(again, Answer::Failed(refused));
        assert_eq!(shop.boxes.seen.lock().unwrap().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_that_fills_what_is_thrown_away_is_stopped() {
    let shop = small(10_000, 10).await;
    let filling = async {
        shop.boxes.started.notified().await;
        let mounts = shop.boxes.seen.lock().unwrap()[0].spec.mounts.clone();
        assert_eq!(
            (mounts[1].access, &mounts[1].layer),
            (Access::ReadOnly, &None)
        );
        let changes = mounts[0].layer.clone().unwrap().changes;
        fs::write(changes.join("big"), vec![b'x'; 20_000]).unwrap();
    };
    let (answer, ()) = tokio::join!(timeout(LONG_AFTER, shop.check()), filling);
    let problem = "what it writes over the copy `work` takes more than 10000 bytes";
    assert_eq!(answer.unwrap(), stopped("tests", problem));
    assert_eq!(shop.staged().len(), 1);
    shop.boxes.leaving.lock().unwrap().clear();
    while !shop.staged().is_empty() {
        thread::sleep(Duration::from_millis(5));
    }
}

#[tokio::test]
async fn two_checks_use_the_same_copy_at_once() {
    let shop = Workshop::with(&["tests/"], Boxes::waiting()).await;
    let both = async {
        for _ in 0..500 {
            if shop.boxes.seen.lock().unwrap().len() == 2 {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(shop.boxes.seen.lock().unwrap().len(), 2);
        shop.boxes.go.notify_waiters();
    };
    let (first, second, ()) = tokio::join!(shop.check(), shop.check(), both);
    assert_eq!((first, second), (passed(), passed()));
}

#[tokio::test]
async fn a_private_original_is_not_opened_to_anyone_while_it_is_staged() {
    let shop = Workshop::protecting(&["run.sh", "tests/"]).await;
    for (path, mode) in [("run.sh", 0o640), ("tests", 0o750)] {
        let path = shop.bench.project("src").join(path);
        fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
    }
    shop.check().await;
    let modes = shop.only().modes;
    assert_eq!(modes[1], [0o640, 0o700, 0o700, 0o700]);
    assert_eq!(modes[2], [0o750, 0o700, 0o700]);
    let mode = fs::metadata(shop.bench.copy("")).unwrap();
    assert_eq!(mode.permissions().mode() & 0o777, 0o700);
}
