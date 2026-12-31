mod support;

use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use grusmi_abi::Confidentiality;
use grusmi_devices::{Answer, FileDriver};
use grusmi_hal::DeviceCall;
use serde_json::json;
use support::jobs::{Bench, copying};
use support::scoped_call;
use support::trees::leaves;

const JOB: u64 = 7;

fn comparing(node: &str, name: &str, path: &str) -> DeviceCall {
    scoped_call(
        &format!("{node}.compare"),
        &json!({ "copy": name, "path": path }),
        &[&format!("in {path}")],
    )
}

async fn compared(bench: &Bench) -> Answer {
    bench.answer(JOB, &comparing("fs", "work", "src/")).await
}

async fn difference(bench: &Bench) -> String {
    match compared(bench).await {
        Answer::Text(text) => text,
        other => panic!("{other:?}"),
    }
}

async fn problem(bench: &Bench, call: &DeviceCall) -> String {
    match bench.answer(JOB, call).await {
        Answer::Failed(problem) => problem,
        other => panic!("{other:?}"),
    }
}

fn applied(bench: &Bench, difference: &str) -> PathBuf {
    let folder = bench.dir.path().join("applied");
    let original = bench.project("src");
    let copied = Command::new("cp")
        .arg("-a")
        .args([&original, &folder])
        .status();
    assert!(copied.unwrap().success());
    let mut git = Command::new("git")
        .args(["apply", "-"])
        .current_dir(&folder)
        .env("GIT_CEILING_DIRECTORIES", bench.dir.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = git.stdin.take().unwrap();
    input.write_all(difference.as_bytes()).unwrap();
    drop(input);
    assert!(git.wait().unwrap().success(), "{difference}");
    folder
}

async fn applies(bench: &Bench) -> String {
    let difference = difference(bench).await;
    assert!(!difference.contains("Not included: "), "{difference}");
    let folder = applied(bench, &difference);
    assert_eq!(
        leaves(&folder),
        leaves(&bench.copy("7/work")),
        "{difference}"
    );
    difference
}

fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, PermissionsExt::from_mode(bits)).unwrap();
}

#[tokio::test]
async fn an_untouched_copy_has_no_difference() {
    let bench = Bench::new();
    bench.make(JOB).await;
    assert_eq!(difference(&bench).await, "");
}

#[tokio::test]
async fn what_changed_in_a_copy_can_be_applied_to_the_folder() {
    let bench = Bench::new();
    for name in ["gone", "no end", "tool", "full"] {
        fs::write(bench.project("src").join(name), "one\ntwo\n").unwrap();
    }
    bench.make(JOB).await;
    let work = bench.copy("7/work");
    fs::write(work.join("run.sh"), "echo 2\n").unwrap();
    fs::remove_file(work.join("gone")).unwrap();
    fs::write(work.join("no end"), "one\ntwo").unwrap();
    fs::write(work.join("full"), "").unwrap();
    fs::write(work.join("empty"), "").unwrap();
    mode(&work.join("tool"), 0o755);
    for name in ["-leading", "a\nb", "a\tb", "a\"b\\", "a b "] {
        fs::write(work.join(name), format!("--- {name}\n")).unwrap();
    }
    let told = applies(&bench).await;
    assert!(told.contains("-echo 1\n+echo 2\n"), "{told}");
    assert!(told.contains("old mode 100644\nnew mode 100755\n"));
    assert_eq!(
        fs::read_to_string(bench.project("src/run.sh")).unwrap(),
        "echo 1\n"
    );
}

#[tokio::test]
async fn a_link_left_in_a_copy_is_told_and_never_followed() {
    let bench = Bench::new();
    bench.make(JOB).await;
    symlink("/etc/passwd", bench.copy("7/work/secrets")).unwrap();
    fs::remove_dir_all(bench.copy("7/work/tests")).unwrap();
    symlink("/etc", bench.copy("7/work/tests")).unwrap();
    let told = applies(&bench).await;
    assert!(
        told.contains("+/etc/passwd\n\\ No newline at end of file\n"),
        "{told}"
    );
    assert!(!told.contains("root:"), "{told}");
}

#[tokio::test]
async fn a_folder_that_changed_meanwhile_is_compared_as_it_is_now() {
    let bench = Bench::new();
    bench.make(JOB).await;
    fs::write(bench.copy("7/work/run.sh"), "echo 2\n").unwrap();
    fs::write(bench.project("src/run.sh"), "echo 3\n").unwrap();
    fs::write(bench.project("src/late"), "late\n").unwrap();
    let told = applies(&bench).await;
    assert!(told.contains("-echo 3\n+echo 2\n"), "{told}");
    assert!(told.contains("deleted file mode 100644"), "{told}");
}

#[tokio::test]
async fn a_copy_is_only_compared_with_the_folder_it_comes_from() {
    let bench = Bench::new();
    fs::create_dir(bench.project("lib")).unwrap();
    bench.make(JOB).await;
    assert_eq!(
        problem(&bench, &comparing("fs", "work", "lib/")).await,
        "cannot compare `work` with `lib/`: `work` is a copy of `src/` of `fs`, not of `lib/` of `fs`"
    );
    assert_eq!(
        problem(&bench, &comparing("fs", "other", "src/")).await,
        "cannot compare `other` with `src/`: the job has no copy called `other`"
    );
}

#[tokio::test]
async fn two_nodes_with_the_same_folder_are_told_apart() {
    let mut bench = Bench::new();
    fs::create_dir_all(bench.dir.path().join("site/src")).unwrap();
    let site = FileDriver::new(&bench.dir.path().join("site"), false)
        .unwrap()
        .with_prefix("site")
        .with_copies(bench.copies.clone());
    bench
        .table
        .register_as("site", Arc::new(site), Confidentiality::Confidential)
        .unwrap();
    bench.make(JOB).await;
    assert_eq!(
        problem(&bench, &comparing("site", "work", "src/")).await,
        "cannot compare `work` with `src/`: `work` is a copy of `src/` of `fs`, not of `src/` of `site`"
    );
}

#[tokio::test]
async fn a_copy_that_is_not_there_cannot_be_compared() {
    let bench = Bench::new();
    let none = "cannot compare `work` with `src/`: the job has no copy called `work`";
    assert_eq!(compared(&bench).await, Answer::Failed(none.to_owned()));
    bench.make(1).await;
    assert_eq!(compared(&bench).await, Answer::Failed(none.to_owned()));
    fs::create_dir_all(bench.copy("7/.work.unfinished")).unwrap();
    assert_eq!(compared(&bench).await, Answer::Failed(none.to_owned()));
    let ended = "cannot compare `work` with `src/`: the job ended";
    bench.make(JOB).await;
    bench.copies.remove(grusmi_abi::JobId(JOB)).unwrap();
    assert_eq!(compared(&bench).await, Answer::Failed(ended.to_owned()));
}

#[tokio::test]
async fn a_folder_that_became_a_link_is_not_compared() {
    let bench = Bench::new();
    bench.make(JOB).await;
    fs::remove_dir_all(bench.project("src")).unwrap();
    symlink("/etc", bench.project("src")).unwrap();
    assert!(!matches!(compared(&bench).await, Answer::Text(_)));
}

#[tokio::test]
async fn a_hard_link_that_came_to_the_folder_is_never_shown() {
    let bench = Bench::new();
    fs::write(bench.dir.path().join("secret"), "the secret\n").unwrap();
    bench.make(JOB).await;
    fs::hard_link(
        bench.dir.path().join("secret"),
        bench.project("src/tests/late"),
    )
    .unwrap();
    assert_eq!(
        problem(&bench, &comparing("fs", "work", "src/")).await,
        "cannot compare `work` with `src/`: `tests/late` is a hard link, whose other names may be outside the folder, so it cannot be compared"
    );
}

#[tokio::test]
async fn a_difference_over_the_limit_fails_the_line() {
    let bench = Bench::new();
    bench.make(JOB).await;
    fs::write(bench.copy("7/work/run.sh"), "a long line\n".repeat(100_000)).unwrap();
    assert_eq!(
        problem(&bench, &comparing("fs", "work", "src/")).await,
        "cannot compare `work` with `src/`: the difference is over 1048576 bytes, the limit of a comparison"
    );
}

#[tokio::test]
async fn copying_again_forgets_the_old_folder() {
    let bench = Bench::new();
    fs::create_dir(bench.project("lib")).unwrap();
    bench.make(JOB).await;
    let lib = scoped_call(
        "fs.copy",
        &json!({ "path": "lib/", "into": "work" }),
        &["in lib/"],
    );
    assert_ne!(lib.arguments, copying("src/").arguments);
    bench.answer(JOB, &lib).await;
    let answer = bench.answer(JOB, &comparing("fs", "work", "lib/")).await;
    assert_eq!(answer, Answer::Text(String::new()));
    assert!(matches!(compared(&bench).await, Answer::Failed(_)));
}
