mod support;

use std::fs;
use std::os::unix::fs::symlink;
use std::sync::mpsc;
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_devices::{Answer, CopyLimits};
use grusmi_hal::DeviceCall;
use serde_json::json;
use support::jobs::Bench;
use support::{ROOMY, scoped_call};
use tokio::runtime::Builder;
use tokio::time::timeout;

const JOB: u64 = 7;
const SHORT: Duration = Duration::from_millis(100);

fn reading(path: &str) -> DeviceCall {
    scoped_call("copy.read", &json!({ "path": path }), &["in work/"])
}

fn listing(path: &str) -> DeviceCall {
    scoped_call("copy.list", &json!({ "path": path }), &["in work/"])
}

fn writing(path: &str, content: &str) -> DeviceCall {
    let arguments = json!({ "path": path, "content": content });
    scoped_call("copy.write", &arguments, &["in work/"])
}

fn text(text: &str) -> Answer {
    Answer::Text(text.to_owned())
}

fn refused(op: &str, target: &str) -> Answer {
    Answer::OutOfScope {
        op: op.to_owned(),
        target: target.to_owned(),
    }
}

async fn copied(limits: CopyLimits) -> Bench {
    let bench = Bench::with(limits);
    assert_eq!(bench.make(JOB).await, text("work"));
    bench
}

#[tokio::test]
async fn the_repositories_of_a_copy_are_out_of_reach_at_any_depth() {
    let bench = copied(ROOMY).await;
    for folder in [".git", "tests/.git"] {
        let folder = bench.copy("7/work").join(folder);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("config"), "[core]").unwrap();
    }
    symlink("tests/.git", bench.copy("7/work/alias")).unwrap();
    for path in [
        "work/.git/config",
        "work/tests/.git/config",
        "work/tests/.git/hooks/new",
        "work/alias/config",
        "work/new/.git",
        "work/new/.git/config",
    ] {
        for call in [reading(path), writing(path, "x"), listing(path)] {
            let answer = bench.answer(JOB, &call).await;
            assert_eq!(answer, refused(&call.op, path), "{path}");
        }
    }
    assert!(!bench.copy("7/work/new").exists());
    assert_eq!(
        bench.answer(JOB, &listing("work/tests/")).await,
        text("one")
    );
    assert_eq!(
        bench.answer(JOB, &listing("work/")).await,
        text("alias/\nrun.sh\nstart\ntests/")
    );
    let kept = fs::read_to_string(bench.copy("7/work/tests/.git/config")).unwrap();
    assert_eq!(kept, "[core]");
}

#[tokio::test]
async fn a_link_out_of_the_copy_says_the_same_whatever_is_there() {
    let bench = copied(ROOMY).await;
    bench.make(8).await;
    fs::create_dir(bench.copy("7/other")).unwrap();
    fs::write(bench.copy("7/other/f"), "x").unwrap();
    let link = bench.copy("7/work/link");
    let itself = bench.copy("7/work/run.sh").canonicalize().unwrap();
    for target in [
        "/etc/passwd",
        "/etc/passwd/x",
        "/nowhere/at/all",
        "/root/x",
        "/proc/1/cmdline",
        "../.work.origin",
        "../other/f",
        "../nowhere",
        "../../8/work/run.sh",
        "../../9",
        "tests/../../other/f",
        itself.to_str().unwrap(),
    ] {
        symlink(target, &link).unwrap();
        for path in ["work/link", "work/link/x"] {
            for mut call in [reading(path), writing(path, "x"), listing(path)] {
                call.scope.push("in other/".parse().unwrap());
                let answer = bench.answer(JOB, &call).await;
                assert_eq!(answer, refused(&call.op, path), "{target}");
                let table = bench.table.of_job(JobId(JOB));
                let resolved = table.resolve(&call.op, &call.arguments).await;
                let told = format!(
                    "`{}` could not resolve the path: path `{path}` leaves the root",
                    call.op
                );
                assert_eq!(resolved, Some(Err(told)), "{target}");
            }
        }
        fs::remove_file(&link).unwrap();
    }
    assert_eq!(fs::read_to_string(bench.copy("7/other/f")).unwrap(), "x");
}

#[tokio::test]
async fn a_link_that_stays_in_the_copy_is_followed() {
    let bench = copied(ROOMY).await;
    symlink("../run.sh", bench.copy("7/work/tests/up")).unwrap();
    symlink("tests", bench.copy("7/work/checks")).unwrap();
    for path in ["work/start", "work/tests/up", "work/checks/up"] {
        let answer = bench.answer(JOB, &reading(path)).await;
        assert_eq!(answer, text("echo 1\n"), "{path}");
    }
    symlink("loop", bench.copy("7/work/loop")).unwrap();
    let Answer::Failed(problem) = bench.answer(JOB, &reading("work/loop")).await else {
        panic!("a loop was read");
    };
    assert!(problem.contains("`work/loop`"), "{problem}");
}

#[tokio::test]
async fn what_is_written_counts_for_the_limits_of_a_copy() {
    let bench = copied(CopyLimits {
        max_bytes: 20,
        max_files: 6,
    })
    .await;
    let too_long = "cannot write `work/a`: the copy would hold more than 20 bytes, its limit";
    let too_many = "cannot write `work/b/c`: the copy would hold more than 6 files, links and folders, its limit";
    for (path, content, expected) in [
        ("work/a", "0123456789ab", Err(too_long)),
        ("work/a", "0123456789a", Ok(11)),
        ("work/a", "0123456789a", Ok(11)),
        ("work/run.sh", "", Ok(0)),
        ("work/a", "0123456789abcdefgh", Ok(18)),
        ("work/b/c", "", Err(too_many)),
        ("work/b", "", Ok(0)),
    ] {
        let answer = bench.answer(JOB, &writing(path, content)).await;
        let expected = match expected {
            Ok(bytes) => text(&format!("wrote {bytes} bytes to {path}")),
            Err(problem) => Answer::Failed(problem.to_owned()),
        };
        assert_eq!(answer, expected, "{path}");
    }
}

#[tokio::test]
async fn a_folder_with_more_files_than_a_copy_can_hold_is_not_listed() {
    let bench = copied(CopyLimits {
        max_files: 5,
        ..ROOMY
    })
    .await;
    for file in 0..5 {
        fs::write(bench.copy(&format!("7/work/tests/{file}")), "").unwrap();
    }
    assert_eq!(
        bench.answer(JOB, &listing("work/tests/")).await,
        Answer::Failed(
            "cannot list `work/tests/`: it holds more than 5 files, links and folders, the limit of a copy"
                .to_owned()
        )
    );
}

#[tokio::test]
async fn a_job_that_ended_or_has_no_copy_reads_nothing() {
    let bench = copied(ROOMY).await;
    let none = "`copy.read` needs a copy of a folder, and there is none";
    assert_eq!(
        bench.answer(8, &reading("work/run.sh")).await,
        Answer::Failed(none.to_owned())
    );
    fs::create_dir(bench.copy("8")).unwrap();
    assert_eq!(
        bench.answer(8, &writing("work/a", "x")).await,
        Answer::Failed("cannot write `work/a`: the job has no copy called `work`".to_owned())
    );
    assert!(!bench.copy("8/work").exists());
    bench.copies.remove(JobId(JOB)).unwrap();
    for call in [
        reading("work/run.sh"),
        listing("work/"),
        writing("work/a", "x"),
    ] {
        let answer = bench.answer(JOB, &call).await;
        assert_eq!(answer, Answer::Failed("the job ended".to_owned()));
    }
}

#[test]
fn working_on_the_files_of_a_copy_never_holds_the_thread_of_the_others() {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let bench = copied(ROOMY).await;
        let (go, wait) = mpsc::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || wait.recv());
        let calls = [
            reading("work/run.sh"),
            listing("work/tests/"),
            writing("work/run.sh", "x"),
        ];
        for call in &calls {
            let answered = timeout(SHORT, bench.answer(JOB, call)).await;
            assert!(answered.is_err(), "{}: {answered:?}", call.op);
        }
        go.send(()).unwrap();
        busy.await.unwrap().unwrap();
        for call in &calls {
            assert!(matches!(bench.answer(JOB, call).await, Answer::Text(_)));
        }
    });
}
