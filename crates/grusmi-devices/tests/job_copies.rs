mod support;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_devices::{Answer, Copies, CopyLimits};
use rustix::fs::{CWD, FileType, Mode, mknodat};
use serde_json::json;
use support::jobs::{Bench, copying, listed};
use support::{ROOMY, scoped_call};

fn done() -> Answer {
    Answer::Text("work".to_owned())
}

#[tokio::test]
async fn a_job_gets_its_own_copy_of_a_folder() {
    let bench = Bench::new();
    assert_eq!(bench.make(7).await, done());
    assert_eq!(
        fs::read_to_string(bench.copy("7/work/run.sh")).unwrap(),
        "echo 1\n"
    );
    let mode = fs::metadata(bench.copy("7/work/run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(
        fs::read_link(bench.copy("7/work/start")).unwrap(),
        Path::new("run.sh")
    );
    assert_eq!(listed(&bench.copy("7/work/tests")), ["one"]);
    for private in ["", "7"] {
        let mode = fs::metadata(bench.copy(private))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "{private}");
    }
}

#[tokio::test]
async fn two_jobs_never_share_a_copy() {
    let bench = Bench::new();
    let (first, second) = tokio::join!(bench.make(1), bench.make(2));
    assert_eq!((first, second), (done(), done()));
    fs::write(bench.copy("1/work/run.sh"), "changed\n").unwrap();
    assert_eq!(
        fs::read_to_string(bench.copy("2/work/run.sh")).unwrap(),
        "echo 1\n"
    );
    assert_eq!(
        fs::read_to_string(bench.project("src/run.sh")).unwrap(),
        "echo 1\n"
    );
}

#[tokio::test]
async fn only_the_folder_of_the_line_is_copied() {
    let bench = Bench::new();
    fs::create_dir(bench.project("other")).unwrap();
    symlink("../other", bench.project("src/away")).unwrap();
    symlink(bench.dir.path(), bench.project("outside")).unwrap();
    for (path, target) in [
        ("other/", "other"),
        ("src/away", "other"),
        ("../project/src", "../project/src"),
        ("outside", "outside"),
    ] {
        assert_eq!(
            bench.answer(7, &copying(path)).await,
            Answer::OutOfScope {
                op: "fs.copy".to_owned(),
                target: target.to_owned()
            },
            "{path}"
        );
    }
    assert_eq!(
        bench.answer(7, &copying("src/run.sh")).await,
        Answer::Failed("`src/run.sh` is not a directory".to_owned())
    );
    assert_eq!(bench.left(), [""; 0]);
}

#[tokio::test]
async fn a_copy_belongs_to_a_job_and_has_a_plain_name() {
    let bench = Bench::new();
    assert_eq!(
        bench.table.answer(&copying("src/")).await,
        Answer::Failed("only a job can have a copy of a folder".to_owned())
    );
    for name in ["../8/work", ".work", "a/b", ""] {
        let call = scoped_call(
            "fs.copy",
            &json!({ "path": "src/", "into": name }),
            &["in src/"],
        );
        let Answer::Failed(problem) = bench.answer(7, &call).await else {
            panic!("{name}")
        };
        assert!(problem.contains("a copy cannot be called"), "{problem}");
    }
}

#[tokio::test]
async fn what_cannot_be_copied_is_named_and_leaves_nothing() {
    let bench = Bench::new();
    fs::hard_link(bench.project("src/run.sh"), bench.project("src/tests/twin")).unwrap();
    let problem = bench.problem().await;
    assert!(problem.starts_with("cannot copy `src/`: "), "{problem}");
    assert!(problem.contains("`run.sh`"), "{problem}");
    fs::remove_file(bench.project("src/tests/twin")).unwrap();
    mknodat(
        CWD,
        bench.project("src/tests/pipe"),
        FileType::Fifo,
        Mode::RUSR,
        0,
    )
    .unwrap();
    let problem = bench.problem().await;
    assert!(
        problem.contains("`tests/pipe`") && problem.contains("pipe"),
        "{problem}"
    );
    assert_eq!(listed(&bench.copy("7")), [""; 0]);
}

#[tokio::test]
async fn the_operator_limits_a_copy() {
    let few = Bench::with(CopyLimits {
        max_files: 2,
        ..ROOMY
    });
    let problem = few.problem().await;
    assert!(problem.contains('2'), "{problem}");
    let small = Bench::with(CopyLimits {
        max_bytes: 3,
        ..ROOMY
    });
    let problem = small.problem().await;
    assert!(problem.contains("3 bytes"), "{problem}");
    assert_eq!(listed(&small.copy("7")), [""; 0]);
}

#[tokio::test]
async fn copying_again_starts_from_the_folder() {
    let bench = Bench::new();
    bench.make(7).await;
    fs::write(bench.copy("7/work/made"), "by an earlier run").unwrap();
    fs::write(bench.project("src/run.sh"), "echo 2\n").unwrap();
    assert_eq!(bench.make(7).await, done());
    assert!(!bench.copy("7/work/made").exists());
    assert_eq!(
        fs::read_to_string(bench.copy("7/work/run.sh")).unwrap(),
        "echo 2\n"
    );
}

#[tokio::test]
async fn a_copy_left_halfway_starts_from_the_folder() {
    let bench = Bench::new();
    fs::create_dir_all(bench.copy("7/.work.unfinished/tests")).unwrap();
    fs::write(bench.copy("7/.work.unfinished/half"), "x").unwrap();
    assert_eq!(bench.make(7).await, done());
    assert!(!bench.copy("7/work/half").exists());
    assert!(!bench.copy("7/.work.unfinished").exists());
}

#[tokio::test]
async fn a_job_that_ended_has_no_copies() {
    let bench = Bench::new();
    bench.make(7).await;
    bench.make(8).await;
    fs::set_permissions(bench.copy("7/work/tests"), PermissionsExt::from_mode(0o000)).unwrap();
    bench.copies.remove(JobId(7)).unwrap();
    assert_eq!(bench.left(), ["8"]);
    assert_eq!(bench.problem().await, "cannot copy `src/`: the job ended");
    bench.copies.remove(JobId(7)).unwrap();
    bench.copies.remove(JobId(99)).unwrap();
    assert_eq!(bench.left(), ["8"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_ends_while_it_copies_leaves_nothing() {
    let bench = Bench::new();
    for folder in 0..40 {
        fs::create_dir(bench.project(&format!("src/{folder}"))).unwrap();
        for file in 0..50 {
            fs::write(bench.project(&format!("src/{folder}/{file}")), "x").unwrap();
        }
    }
    for job in 0..12 {
        let copies = bench.copies.clone();
        let remover = thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(job));
            copies.remove(JobId(job)).unwrap();
        });
        bench.make(job).await;
        remover.join().unwrap();
        assert_eq!(bench.left(), [""; 0], "job {job}");
    }
}

#[tokio::test]
async fn only_the_copies_of_live_jobs_are_kept() {
    let bench = Bench::new();
    for job in [1, 2, 3] {
        bench.make(job).await;
    }
    fs::create_dir_all(bench.copy(".9.unfinished/work")).unwrap();
    let live = BTreeSet::from([JobId(2)]);
    let abandoned = bench.copies.abandoned(&live);
    bench.make(4).await;
    bench.copies.remove_abandoned(&abandoned).unwrap();
    assert_eq!(bench.left(), ["2", "4"]);
    let nothing = Copies::new(&bench.copy("missing"), ROOMY);
    assert_eq!(nothing.abandoned(&live), [""; 0]);
    assert!(!bench.copy("missing").exists());
}

#[tokio::test]
async fn a_job_without_copies_has_nothing_to_remove() {
    let bench = Bench::new();
    bench.make(7).await;
    assert!(bench.copies.end(JobId(7)));
    assert!(!bench.copies.end(JobId(8)));
}

#[tokio::test]
async fn copying_again_waits_for_who_reads_the_copy() {
    let bench = Bench::new();
    bench.make(7).await;
    for file in 0..2_000 {
        fs::write(bench.copy(&format!("7/work/{file}")), "x").unwrap();
    }
    let comparing = scoped_call(
        "fs.compare",
        &json!({ "copy": "work", "path": "src/" }),
        &["in src/"],
    );
    let (compared, copied) = tokio::join!(bench.answer(7, &comparing), bench.make(7));
    let Answer::Text(difference) = compared else {
        panic!("{compared:?}");
    };
    assert_eq!(difference.matches("new file mode").count(), 2_000);
    assert_eq!(copied, done());
}

#[tokio::test]
async fn a_removal_in_the_background_is_awaited_and_says_what_failed() {
    let bench = Bench::new();
    bench.make(7).await;
    bench.make(8).await;
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = |told: &Arc<Mutex<Vec<String>>>| {
        let told = Arc::clone(told);
        move |problem| told.lock().unwrap().push(problem)
    };
    bench.copies.remove_later(JobId(7), tell(&told));
    assert!(bench.copies.settled(Duration::from_secs(10)).await);
    assert_eq!(bench.left(), ["8"]);
    assert_eq!(*told.lock().unwrap(), [""; 0]);
    fs::remove_dir_all(bench.copy("8")).unwrap();
    fs::write(bench.copy("8"), "").unwrap();
    bench.copies.remove_later(JobId(8), tell(&told));
    assert!(bench.copies.settled(Duration::from_secs(10)).await);
    assert_eq!(
        *told.lock().unwrap(),
        ["cannot remove the copy `8`: it is not a folder"]
    );
}
