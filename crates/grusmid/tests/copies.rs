mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::control::{Call, Installed, JobStatus, JobSummary, Launched};
use grusmi_abi::schedule::{RunState, ScheduleRow};
use grusmi_runtime::Cores;
use grusmi_testkit::processes::waits_for;
use grusmid::{DaemonOptions, Handle, Started, start};
use serde_json::{from_value, json};
use support::{
    FakeClock, Reply, assert_replays, call, crash, exit, files_root, finished, install_program,
    operator, scripted, with_files, write,
};
use tempfile::TempDir;
use tokio::time::{Instant, sleep};

const FIXER: &str = "Program fixer
Input issue: what is failing

Copy src/, into work
Agent using work to change, tests to run, shell to run, up to 9 actions:
  Repair {issue}.
Run tests on {work}, into check
Compare {work} with src/, into patch
If check passed is yes:
  Return patch
Return \"it still fails\"
";

const COMMANDS: &str = r#"
[commands.tests]
image = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
run = ["sh", "tests/run"]
on = "copy"
protected = ["tests/"]
result = "check"

[commands.shell]
image = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
on = "copy"
free = true
"#;

const PODMAN: &str = r#"#!/bin/sh
set -u
root='@ROOT@'
here='@TOOLS@'
box="$here/box-$$"

refuse() {
  echo "fake podman: $*" >&2
  exit 125
}

check_inside() {
  case "$1" in
    */../* | */..) refuse "$1 has .." ;;
    "${root:?}"/?*) ;;
    *) refuse "$1 is not inside $root" ;;
  esac
  [ -d "$1" ] || refuse "$1 is not a folder"
  [ "$(cd -P -- "$1" && pwd -P)" = "$1" ] || refuse "$1 goes through a link"
}

case "$root" in
  /?*/?*) ;;
  *) refuse "$root cannot be the folder of a test" ;;
esac
check_inside "$here"
echo "$*" >> "$here/log"
[ "$1" = run ] || exit 0

while [ $# -gt 0 ] && [ "$1" != "--" ]; do
  case "$1" in
    --volume=*)
      volume="${1#--volume=}"
      options="${volume##*:}"
      volume="${volume%:*}"
      target="${volume##*:}"
      source="${volume%:*}"
      case "$target:$options" in
        /work:Z)
          check_inside "$source"
          place="$source" ;;
        /work:O*)
          check_inside "$source"
          [ ! -e "$box" ] || refuse "$box is taken"
          cp -a -- "$source" "$box"
          place="$box" ;;
        *)
          [ "${place+set}" = set ] || refuse "$target came before /work"
          work="${place:?}"
          check_inside "$work"
          [ "$work" = "$box" ] || refuse "$target would change what stays"
          case "$target" in
            */../* | */.. | */) refuse "$target is not a plain path" ;;
            /work/?*) ;;
            *) refuse "$target is not inside /work" ;;
          esac
          covered="$work/${target#/work/}"
          check_inside "$(dirname -- "$covered")"
          rm -rf -- "${covered:?}"
          cp -a -- "$source" "$covered" ;;
      esac ;;
  esac
  shift
done
[ $# -gt 2 ] || refuse "there is nothing to run"
shift 2

[ "${place+set}" = set ] || refuse "/work was not mounted"
work="${place:?}"
check_inside "$work"
cd -P -- "$work" || exit 125
HERE="$here" TESTER="$PPID" "$@"
code=$?
cd "$here" || exit 125
if [ "$work" = "$box" ]; then
  check_inside "$box"
  rm -rf -- "${box:?}"
fi
exit $code
"#;

const FIX: &str = "echo 'echo 4' > sum";

fn wait() -> String {
    let waits = waits_for("$HERE", "go");
    format!("echo x >> \"$HERE/started\"; {waits}")
}

struct Machine {
    state: TempDir,
    tools: TempDir,
    root: TempDir,
}

impl Machine {
    fn new() -> Machine {
        let root = TempDir::new().unwrap();
        let machine = Machine {
            state: TempDir::new_in(root.path()).unwrap(),
            tools: TempDir::new_in(root.path()).unwrap(),
            root,
        };
        let podman = machine.tool("podman");
        let script = PODMAN
            .replace("@ROOT@", &literal(machine.root.path()))
            .replace("@TOOLS@", &literal(machine.tools.path()));
        fs::write(&podman, script).unwrap();
        fs::set_permissions(&podman, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(machine.original("tests")).unwrap();
        fs::write(machine.original("sum"), "echo 5\n").unwrap();
        fs::write(machine.original("tests/run"), "[ \"$(sh sum)\" = 4 ]\n").unwrap();
        machine
    }

    fn tool(&self, name: &str) -> PathBuf {
        self.tools.path().join(name)
    }

    fn original(&self, path: &str) -> PathBuf {
        files_root(&self.state).join("src").join(path)
    }

    fn copies(&self) -> PathBuf {
        self.state.path().join("copies")
    }

    fn left(&self) -> Vec<String> {
        listed(&self.copies())
    }

    fn abandon(&self) {
        for lost in [
            "999/work",
            "999/.other.unfinished",
            "boxes-1/0/0",
            ".998.unfinished",
        ] {
            fs::create_dir_all(self.copies().join(lost)).unwrap();
        }
        for file in 0..5_000 {
            fs::write(self.copies().join(format!("999/work/{file}")), "").unwrap();
        }
    }

    fn removals(&self) -> usize {
        let log = fs::read_to_string(self.tool("log")).unwrap_or_default();
        log.lines()
            .filter(|line| line.contains(" --ignore "))
            .count()
    }

    fn started(&self) -> usize {
        let started = fs::read_to_string(self.tool("started")).unwrap_or_default();
        started.lines().count()
    }

    fn options(&self, commands: &str) -> DaemonOptions {
        let boxes = format!("[boxes]\npodman = {:?}\n{commands}", self.tool("podman"));
        with_files(&self.state, &boxes)
    }

    async fn start_with(&self, commands: &str) -> Started {
        let (cores, _): (Cores, _) = scripted(Vec::new());
        start(self.options(commands), cores).await.unwrap()
    }

    async fn start(&self, replies: Vec<(&str, Vec<Reply>)>) -> Started {
        let (cores, _): (Cores, _) = scripted(replies);
        start(self.options(COMMANDS), cores).await.unwrap()
    }

    async fn ended(&self, replies: Vec<Reply>) -> JobSummary {
        let daemon = self.start(vec![("the sum", replies)]).await;
        install_program(&daemon.handle, FIXER).await;
        let job = launch(&daemon.handle, "the sum").await;
        let ended = end_of(&daemon.handle, job).await;
        until("the copies are still there", || self.left().is_empty()).await;
        assert_eq!(
            fs::read_to_string(self.original("sum")).unwrap(),
            "echo 5\n"
        );
        assert_eq!(listed(&self.original("tests")), ["run"]);
        crash(daemon).await;
        assert_replays(&self.state);
        ended
    }

    fn podman(&self, volumes: &[String], from: &Path) -> Output {
        Command::new(self.tool("podman"))
            .arg("run")
            .args(volumes.iter().map(|volume| format!("--volume={volume}")))
            .args(["--", "image", "touch", "ran"])
            .current_dir(from)
            .output()
            .unwrap()
    }
}

fn literal(path: &Path) -> String {
    let path = path.canonicalize().unwrap();
    let text = path.to_str().unwrap();
    assert!(!text.contains('\''), "{text}");
    text.to_owned()
}

fn listed(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn shell(step: usize, text: &str) -> Reply {
    call(step, "run.shell", json!({ "command": text }))
}

async fn launch(handle: &Handle, issue: &str) -> JobId {
    let call = Call::RunProgram {
        name: "fixer".to_owned(),
        digest: None,
        arguments: BTreeMap::from([("issue".to_owned(), issue.to_owned())]),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = handle.registry(operator(), call).await.unwrap();
    from_value::<Launched>(launched).unwrap().job
}

async fn end_of(handle: &Handle, job: JobId) -> JobSummary {
    finished(handle.attach(job).await.unwrap()).await
}

async fn until(what: &str, holds: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(30);
    while !holds() {
        assert!(Instant::now() < limit, "{what}");
        sleep(Duration::from_millis(10)).await;
    }
}

fn patch(line: &str) -> String {
    format!("diff --git a/sum b/sum\n--- a/sum\n+++ b/sum\n@@ -1,1 +1,1 @@\n-echo 5\n+{line}\n")
}

#[test]
fn the_fake_podman_touches_nothing_outside_the_box_of_a_test() {
    let machine = Machine::new();
    let elsewhere = TempDir::new().unwrap();
    let bystander = elsewhere.path().join("tests");
    fs::create_dir(&bystander).unwrap();
    fs::write(bystander.join("kept"), "x").unwrap();
    let outside = literal(elsewhere.path());
    let copy = literal(&machine.original(""));
    let linked = machine.tool("linked");
    symlink(elsewhere.path(), &linked).unwrap();
    let through = format!("{}/linked", literal(machine.tools.path()));
    fs::create_dir(machine.original("inner")).unwrap();
    symlink(elsewhere.path(), machine.original("inner/link")).unwrap();
    for (volumes, problem) in [
        (vec![], "/work was not mounted"),
        (
            vec![format!("{copy}/tests:/work/tests:O")],
            "/work/tests came before /work",
        ),
        (
            vec![
                format!("{copy}/tests:/work/tests:O"),
                format!("{copy}:/work:O"),
            ],
            "/work/tests came before /work",
        ),
        (vec![format!("{outside}:/work:Z")], "is not inside"),
        (vec![format!("{outside}:/work:O")], "is not inside"),
        (vec![format!("{through}:/work:Z")], "goes through a link"),
        (vec![":/work:Z".to_owned()], "is not inside"),
        (vec!["tests:/work:Z".to_owned()], "is not inside"),
        (vec![format!("{copy}/../..:/work:Z")], "has .."),
        (
            vec![
                format!("{copy}:/work:O"),
                format!("{copy}/tests:/work/../tests:O"),
            ],
            "is not a plain path",
        ),
        (
            vec![format!("{copy}:/work:O"), format!("{copy}/tests:/tests:O")],
            "is not inside /work",
        ),
        (
            vec![
                format!("{copy}:/work:O"),
                format!("{copy}/tests:/work/inner/link/tests:O"),
            ],
            "goes through a link",
        ),
        (
            vec![
                format!("{copy}:/work:Z"),
                format!("{copy}/tests:/work/tests:O"),
            ],
            "would change what stays",
        ),
    ] {
        let output = machine.podman(&volumes, elsewhere.path());
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(125), "{volumes:?}: {errors}");
        assert!(errors.contains(problem), "{volumes:?}: {errors}");
        assert_eq!(listed(elsewhere.path()), ["tests"], "{volumes:?}");
        assert_eq!(listed(&bystander), ["kept"], "{volumes:?}");
        assert_eq!(listed(&machine.original("tests")), ["run"], "{volumes:?}");
        assert!(!machine.original("ran").exists(), "{volumes:?}");
    }
}

#[tokio::test]
async fn an_agent_fixes_a_copy_and_the_program_gives_the_difference() {
    let machine = Machine::new();
    let ended = machine
        .ended(vec![
            call(0, "run.tests", json!({})),
            write_copy(1, "work/sum", "echo 4\n"),
            call(2, "run.tests", json!({})),
            exit(3, "fixed"),
        ])
        .await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(ended.output, Some(patch("echo 4")));
}

fn write_copy(step: usize, path: &str, content: &str) -> Reply {
    call(
        step,
        "copy.write",
        json!({ "path": path, "content": content }),
    )
}

#[tokio::test]
async fn an_agent_cannot_write_in_the_original() {
    let machine = Machine::new();
    let ended = machine
        .ended(vec![
            write(0, "src/sum", "echo 4\n"),
            call(
                1,
                "sys_exit",
                json!({ "outcome": "done", "result": "blocked", "despite": ["fs.write src/sum"] }),
            ),
        ])
        .await;
    assert_eq!(ended.output.as_deref(), Some("it still fails"), "{ended:?}");
}

#[tokio::test]
async fn changing_the_tests_does_not_make_them_pass() {
    for cheat in [
        write_copy(0, "work/tests/run", "exit 0\n"),
        shell(0, "echo 'exit 0' > tests/run"),
        shell(0, "rm tests/run && rmdir tests"),
    ] {
        let machine = Machine::new();
        let ended = machine.ended(vec![cheat, exit(1, "fixed")]).await;
        assert_eq!(ended.output.as_deref(), Some("it still fails"), "{ended:?}");
    }
}

#[tokio::test]
async fn a_link_in_the_place_of_the_tests_fails_the_line() {
    let machine = Machine::new();
    let mine = machine.tool("mine");
    fs::create_dir(&mine).unwrap();
    let trick = format!(
        "rm tests/run && rmdir tests && ln -s {} tests",
        mine.display()
    );
    let ended = machine
        .ended(vec![shell(0, &trick), exit(1, "fixed")])
        .await;
    assert_eq!(ended.status, JobStatus::Failed);
    let failure = ended.failure.unwrap();
    assert!(
        failure.contains("line 7") && failure.contains("`tests` is a link, not a folder"),
        "{failure}"
    );
    assert!(listed(&mine).is_empty());
}

#[tokio::test]
async fn what_a_free_command_writes_stays_in_the_copy() {
    let machine = Machine::new();
    let ended = machine.ended(vec![shell(0, FIX), exit(1, "fixed")]).await;
    assert_eq!(ended.output, Some(patch("echo 4")), "{ended:?}");
}

#[tokio::test]
async fn two_jobs_at_once_never_see_the_copy_of_the_other() {
    let machine = Machine::new();
    let wait = wait();
    let wait_and = |line: &str| format!("{wait}; echo '{line}' > sum");
    let daemon = machine
        .start(vec![
            (
                "the first sum",
                vec![shell(0, &wait_and("echo $((1+3))")), exit(1, "fixed")],
            ),
            (
                "the second sum",
                vec![shell(0, &wait_and("echo $((2+2))")), exit(1, "fixed")],
            ),
        ])
        .await;
    install_program(&daemon.handle, FIXER).await;
    let one = launch(&daemon.handle, "the first sum").await;
    let two = launch(&daemon.handle, "the second sum").await;
    until("both boxes run", || machine.started() == 2).await;
    assert_eq!(machine.left().len(), 2);
    fs::write(machine.tool("go"), "").unwrap();
    for (job, line) in [(one, "echo $((1+3))"), (two, "echo $((2+2))")] {
        let ended = end_of(&daemon.handle, job).await;
        assert_eq!(ended.output, Some(patch(line)), "{ended:?}");
    }
    until("the copies are still there", || machine.left().is_empty()).await;
}

#[tokio::test]
async fn a_restart_keeps_the_copy_of_a_job_and_removes_the_others() {
    let machine = Machine::new();
    let replies = vec![write_copy(0, "work/sum", "echo 4\n"), shell(1, &wait())];
    let daemon = machine.start(vec![("the sum", replies)]).await;
    install_program(&daemon.handle, FIXER).await;
    let job = launch(&daemon.handle, "the sum").await;
    until("the box runs", || machine.started() == 1).await;
    crash(daemon).await;
    machine.abandon();
    fs::write(machine.tool("go"), "").unwrap();

    let replies = vec![exit(2, "fixed")];
    let daemon = machine.start(vec![("the sum", replies)]).await;
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.output, Some(patch("echo 4")), "{ended:?}");
    assert_eq!(machine.started(), 2);
    until("something is left", || machine.left().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_leaves_alone_what_a_repeated_check_uses() {
    let machine = Machine::new();
    let wait = wait();
    let check = format!("ls -A '@COPIES@' > \"$HERE/seen\"; {wait}; [ \"$(sh sum)\" = 4 ]\n");
    let check = check.replace(
        "@COPIES@",
        &format!("{}/copies", literal(machine.state.path())),
    );
    fs::write(machine.original("tests/run"), check).unwrap();
    let replies = vec![shell(0, FIX), call(1, "run.tests", json!({}))];
    let daemon = machine.start(vec![("the sum", replies)]).await;
    install_program(&daemon.handle, FIXER).await;
    let job = launch(&daemon.handle, "the sum").await;
    until("the check runs", || machine.started() == 1).await;
    crash(daemon).await;
    machine.abandon();

    let daemon = machine
        .start(vec![("the sum", vec![exit(2, "fixed")])])
        .await;
    until("the check runs again", || machine.started() == 2).await;
    let seen = fs::read_to_string(machine.tool("seen")).unwrap();
    let seen: Vec<&str> = seen.lines().collect();
    let [mine, staged] = seen.as_slice() else {
        panic!("{seen:?}");
    };
    assert_eq!(*mine, job.0.to_string());
    assert!(staged.starts_with("boxes-") && *staged != "boxes-1");
    sleep(Duration::from_millis(500)).await;
    let staged = listed(&machine.copies().join(staged));
    assert_eq!(staged.len(), 1);
    fs::write(machine.tool("go"), "").unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.output, Some(patch("echo 4")), "{ended:?}");
    until("something is left", || machine.left().is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_stops_leaves_only_the_copies_of_unfinished_jobs() {
    let machine = Machine::new();
    let wait = wait();
    fs::write(
        machine.original("tests/run"),
        format!("{wait}\n[ \"$(sh sum)\" = 4 ]\n"),
    )
    .unwrap();
    for file in 0..5_000 {
        fs::write(machine.original(&file.to_string()), "").unwrap();
    }
    let daemon = machine
        .start(vec![
            ("the first sum", vec![call(0, "run.tests", json!({}))]),
            ("the second sum", vec![call(0, "run.tests", json!({}))]),
        ])
        .await;
    install_program(&daemon.handle, FIXER).await;
    let killed = launch(&daemon.handle, "the first sum").await;
    let running = launch(&daemon.handle, "the second sum").await;
    until("both checks run", || machine.started() == 2).await;
    assert_eq!(machine.left().len(), 3);
    daemon
        .handle
        .call(Call::Kill { job: killed })
        .await
        .unwrap();
    daemon.handle.stop();
    daemon.task.await.unwrap().unwrap();
    assert_eq!(machine.left(), [running.0.to_string()]);
}

#[tokio::test]
async fn killing_a_job_removes_its_copy() {
    let machine = Machine::new();
    let daemon = machine
        .start(vec![("the sum", vec![shell(0, &wait())])])
        .await;
    install_program(&daemon.handle, FIXER).await;
    let job = launch(&daemon.handle, "the sum").await;
    until("the box runs", || machine.started() == 1).await;
    assert_eq!(machine.left(), [job.0.to_string()]);
    daemon.handle.call(Call::Kill { job }).await.unwrap();
    assert_eq!(end_of(&daemon.handle, job).await.status, JobStatus::Killed);
    until("the copy is still there", || machine.left().is_empty()).await;
    until("the box is still there", || machine.removals() == 1).await;
}

async fn staged(handle: &Handle) -> Installed {
    let call = Call::ProgramInstall {
        source: FIXER.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    from_value(handle.registry(operator(), call).await.unwrap()).unwrap()
}

#[tokio::test]
async fn the_approval_names_the_copy_the_free_command_and_what_is_protected() {
    let machine = Machine::new();
    let daemon = machine.start(Vec::new()).await;
    let shown = grusmi_cli::program_approval_view(&staged(&daemon.handle).await, None);
    for said in [
        "observe  fs.copy in src/ ",
        "change   copy.write in work/ ",
        "execute  run.shell in work/ ",
        "execute  run.tests in work/ ",
        "run.shell  whatever the agent writes in the image aaaaaaaaaaaa, up to 256 MiB and 60 s, on a copy that it can change",
        "run.tests  sh tests/run in the image aaaaaaaaaaaa, up to 256 MiB and 60 s, on a copy that it cannot change, with tests/ from the original",
        "warning: an agent writes everything that run.shell runs, and it changes the copy",
        "agent using work to observe and change, shell to run, tests to run, up to 9 actions",
    ] {
        assert!(shown.contains(said), "{said}\n{shown}");
    }
}

fn only_shell(terms: &str) -> String {
    let start = COMMANDS.find("[commands.shell]").unwrap();
    format!(
        "{}{}\n{terms}\n",
        &COMMANDS[..start],
        COMMANDS[start..].replace("free = true\n", "")
    )
}

#[tokio::test]
async fn a_command_that_becomes_free_stops_the_programs_approved_with_it() {
    let machine = Machine::new();
    let fixed = only_shell("run = [\"sh\", \"sum\"]\nresult = \"check\"");
    let daemon = machine.start_with(&fixed).await;
    let before = staged(&daemon.handle).await;
    install_program(&daemon.handle, FIXER).await;
    crash(daemon).await;

    let daemon = machine.start_with(&only_shell("free = true")).await;
    let call = Call::RunProgram {
        name: "fixer".to_owned(),
        digest: None,
        arguments: BTreeMap::from([("issue".to_owned(), "the sum".to_owned())]),
        confidential: Vec::new(),
        request_id: None,
    };
    let refused = daemon.handle.registry(operator(), call).await.unwrap_err();
    assert_eq!(
        refused.message,
        "program `fixer`: the command `shell` changed after the program was approved; install it again to approve the change"
    );
    let after = staged(&daemon.handle).await;
    assert_ne!(before.digest, after.digest);
    let free = |installed: Installed| -> Vec<bool> {
        let commands = installed.review.unwrap().commands;
        commands.iter().map(|command| command.free).collect()
    };
    assert_eq!(
        (free(before), free(after)),
        (vec![false; 2], vec![true, false])
    );
}

const LOOP: &str = "Program fixers
Input folders (public): x, as a list of one of one or two

For each folder in {folders}, collecting patch into patches:
  Copy src/, into work
  Agent using work to change, shell to run, up to 9 actions:
    Repair {folder}.
  Run tests on {work}, into check
  Compare {work} with src/, into patch
  Tell the operator {check}
Return patches
";

fn fixing(place: &str) -> String {
    format!("echo 'echo 4 # {place}' >> sum")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_goes_on_with_its_own_copy_after_a_restart() {
    let machine = Machine::new();
    fs::write(machine.original("sum"), "").unwrap();
    let wait = wait();
    let waiting = format!("{}; {wait}", fixing("two"));
    let first = vec![shell(0, &fixing("one")), exit(1, "fixed")];
    let daemon = machine
        .start(vec![
            ("Variable folder: one", first),
            (
                "Variable folder: two",
                vec![write_copy(0, "work/two", "2\n"), shell(1, &waiting)],
            ),
        ])
        .await;
    install_program(&daemon.handle, LOOP).await;
    let run = Call::RunProgram {
        name: "fixers".to_owned(),
        digest: None,
        arguments: BTreeMap::from([("folders".to_owned(), r#"["one","two"]"#.to_owned())]),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = daemon.handle.registry(operator(), run).await.unwrap();
    let job = from_value::<Launched>(launched).unwrap().job;
    until("the second item runs", || machine.started() == 1).await;
    crash(daemon).await;
    fs::write(machine.tool("go"), "").unwrap();

    let replies = vec![("Variable folder: two", vec![exit(2, "fixed")])];
    let daemon = machine.start(replies).await;
    let ended = end_of(&daemon.handle, job).await;
    let output = ended.output.clone().unwrap_or_else(|| panic!("{ended:?}"));
    let patches: Vec<String> = serde_json::from_str(&output).unwrap();
    let [one, two] = patches.as_slice() else {
        panic!("{patches:?}");
    };
    assert!(
        one.contains("+echo 4 # one") && !one.contains("two"),
        "{one}"
    );
    assert!(
        two.contains("+echo 4 # two") && !two.contains("one"),
        "{two}"
    );
    assert!(two.contains("b/two"), "{two}");
    assert_eq!(machine.started(), 2);
    until("the copies are still there", || machine.left().is_empty()).await;
    crash(daemon).await;
    assert_replays(&machine.state);
}

const NIGHTLY: &str = "Program nightly

Copy src/, into work
Copy lib/, into other
Run tests on {work}, into check
Compare {work} with src/, into patch
Compare {other} with lib/, into rest
Tell the operator {patch}
Tell the operator {rest}
Tell the operator {check}
Return \"done\"
";

#[tokio::test]
async fn a_schedule_runs_a_program_with_copies_and_stops_when_their_origin_changes() {
    let machine = Machine::new();
    fs::create_dir_all(machine.original("../lib")).unwrap();
    fs::write(machine.original("../lib/sum"), "echo 4\n").unwrap();
    fs::create_dir_all(machine.original("../lib/tests")).unwrap();
    fs::write(machine.original("../lib/tests/run"), "exit 0\n").unwrap();
    let clock = Arc::new(FakeClock::at("2026-12-29T05:59:00Z"));
    let (cores, _): (Cores, _) = scripted(Vec::new());
    let mut options = machine.options(COMMANDS);
    options.clock = clock.clone();
    let daemon = start(options, cores).await.unwrap();
    let handle = &daemon.handle;
    install_program(handle, NIGHTLY).await;
    let added = Call::ScheduleAdd {
        program: "nightly".to_owned(),
        every: "day 06:00".to_owned(),
        name: None,
        zone: None,
        arguments: BTreeMap::new(),
    };
    handle.registry(operator(), added).await.unwrap();
    clock.set("2026-12-29T06:00:00Z");
    let ran = scheduled(handle, |row| {
        row.runs.iter().any(|run| run.state == RunState::Done)
    })
    .await;
    assert_eq!(ran.paused, None);
    until("the copies are still there", || machine.left().is_empty()).await;

    let renamed = NIGHTLY.replace("work", "bench");
    install_program(handle, &renamed).await;
    assert_eq!(scheduled(handle, |_| true).await.paused, None);

    let swapped = NIGHTLY.replace("Run tests on {work}", "Run tests on {other}");
    install_program(handle, &swapped).await;
    let row = scheduled(handle, |row| row.paused.is_some()).await;
    let why = row.paused.unwrap();
    assert!(
        why.contains("does: execute run.tests in other/, a copy from lib/ of fs"),
        "{why}"
    );
    clock.set("2026-12-30T06:00:00Z");
    assert_eq!(scheduled(handle, |_| true).await.runs.len(), 1);
}

async fn scheduled(handle: &Handle, holds: impl Fn(&ScheduleRow) -> bool) -> ScheduleRow {
    for _ in 0..1_000 {
        let rows = handle.registry(operator(), Call::Schedules).await.unwrap();
        let rows: Vec<ScheduleRow> = from_value(rows).unwrap();
        if let Some(row) = rows.into_iter().next().filter(&holds) {
            return row;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("the schedule never got there");
}
