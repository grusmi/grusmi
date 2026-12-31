mod support;

use std::collections::BTreeMap;
use std::fs;
use std::num::{NonZeroU64, NonZeroUsize};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use grusmi_abi::Confidentiality;
use grusmi_abi::command::{Command, CommandOn, CommandResult, check_schema};
use grusmi_devices::{Answer, BoxRoom, CommandDriver, DeviceTable, NoBoxes, Runner};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver};
use grusmi_sandbox::{BoxError, BoxOutcome, BoxSpec, Boxes, Ending, Held, Keep, Kept};
use serde_json::{Value, json};
use tempfile::TempDir;

const IMAGE: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const KIB: usize = 1024;

struct Scripted {
    outcome: Result<BoxOutcome, BoxError>,
    has_image: Result<bool, BoxError>,
    seen: Mutex<Vec<(BoxSpec, Vec<u8>)>>,
}

impl Runner for Scripted {
    fn run<'a>(
        &'a self,
        spec: &'a BoxSpec,
        input: &'a [u8],
        _: Held,
    ) -> BoxFuture<'a, Result<BoxOutcome, BoxError>> {
        self.seen
            .lock()
            .unwrap()
            .push((spec.clone(), input.to_vec()));
        let outcome = self.outcome.clone();
        Box::pin(async move { outcome })
    }

    fn has_image<'a>(&'a self, image: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        assert_eq!(image, IMAGE);
        let has_image = self.has_image.clone();
        Box::pin(async move { has_image })
    }
}

fn scripted(outcome: Result<BoxOutcome, BoxError>) -> Arc<Scripted> {
    Arc::new(Scripted {
        outcome,
        has_image: Ok(true),
        seen: Mutex::default(),
    })
}

fn kept(bytes: impl AsRef<[u8]>) -> Kept {
    Kept {
        bytes: bytes.as_ref().to_vec(),
        cut: false,
    }
}

fn cut(bytes: impl AsRef<[u8]>) -> Kept {
    Kept {
        cut: true,
        ..kept(bytes)
    }
}

fn ended(ending: Ending, stdout: Kept, stderr: Kept) -> Result<BoxOutcome, BoxError> {
    Ok(BoxOutcome {
        ending,
        stdout,
        stderr,
    })
}

fn command(result: CommandResult) -> Command {
    Command {
        image: IMAGE.to_owned(),
        run: vec!["compare".to_owned(), "--days".to_owned(), "7".to_owned()],
        phrase: "Run compare on {data}".to_owned(),
        result,
        confidential: true,
        memory_mb: NonZeroU64::new(64).unwrap(),
        seconds: NonZeroU64::new(5).unwrap(),
        on: CommandOn::Data,
        protected: Vec::new(),
        free: false,
    }
}

fn table(result: CommandResult, runner: Arc<dyn Runner>) -> DeviceTable {
    let commands = BTreeMap::from([("compare".to_owned(), command(result))]);
    let mut table = DeviceTable::new();
    table
        .register_as(
            "run",
            Arc::new(CommandDriver::new(commands, runner)),
            Confidentiality::Confidential,
        )
        .unwrap();
    table
}

fn calling(arguments: Value) -> DeviceCall {
    DeviceCall {
        op: "run.compare".to_owned(),
        arguments,
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    }
}

async fn answer(result: CommandResult, outcome: Result<BoxOutcome, BoxError>) -> Answer {
    table(result, scripted(outcome))
        .answer(&calling(json!({ "data": "x" })))
        .await
}

fn failed(reason: &str) -> Answer {
    Answer::Failed(reason.to_owned())
}

fn checked(passed: bool, output: &str) -> Answer {
    let text = json!({ "passed": passed, "output": output }).to_string();
    check_schema().read(&text).unwrap();
    Answer::Text(text)
}

#[tokio::test]
async fn data_enters_whole_by_standard_input_and_never_as_an_argument() {
    for data in ["--help", "", "a\0b", &"x".repeat(KIB * KIB), "a\nb\n"] {
        let runner = scripted(ended(Ending::Exited(0), kept("done"), kept("")));
        let answered = table(CommandResult::Output, runner.clone())
            .answer(&calling(json!({ "data": data })))
            .await;
        assert_eq!(answered, Answer::Text("done".to_owned()));
        let seen = runner.seen.lock().unwrap();
        let [(spec, input)] = seen.as_slice() else {
            panic!("one box runs");
        };
        assert_eq!(input, data.as_bytes());
        assert_eq!(
            *spec,
            BoxSpec {
                image: IMAGE.to_owned(),
                command: command(CommandResult::Output).run,
                memory_mb: NonZeroU64::new(64).unwrap(),
                time: Duration::from_secs(5),
                stdout: Keep::Whole(KIB * KIB),
                stderr: Keep::Last(8 * KIB),
                mounts: Vec::new(),
                workdir: None,
            }
        );
    }
}

#[tokio::test]
async fn a_call_without_its_data_runs_nothing() {
    for arguments in [json!({}), json!({ "data": 7 }), json!({ "_raw": "{" })] {
        let runner = scripted(ended(Ending::Exited(0), kept("done"), kept("")));
        let answered = table(CommandResult::Output, runner.clone())
            .answer(&calling(arguments))
            .await;
        assert_eq!(answered, failed("`compare` needs the text `data`"));
        assert!(runner.seen.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_command_without_a_hole_receives_nothing() {
    let runner = scripted(ended(Ending::Exited(0), kept("done"), kept("")));
    let mut alone = command(CommandResult::Output);
    alone.phrase = "Run compare".to_owned();
    let driver = CommandDriver::new([("compare".to_owned(), alone)].into(), runner.clone());
    let answered = driver.call(&calling(json!({}))).await;
    assert_eq!(answered, Ok("done".to_owned()));
    assert!(runner.seen.lock().unwrap()[0].1.is_empty());
    let refused = driver.call(&calling(json!({ "data": "x" }))).await;
    assert_eq!(
        support::reason(refused.unwrap_err()),
        "`compare` takes no data and was given `data`: install the program again"
    );
    assert_eq!(runner.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_output_is_the_whole_standard_output() {
    let outcome = ended(Ending::Exited(0), kept(" día 7 \n"), kept("a warning"));
    assert_eq!(
        answer(CommandResult::Output, outcome).await,
        Answer::Text(" día 7 \n".to_owned())
    );
}

#[tokio::test]
async fn a_command_that_fails_gives_its_code_and_its_last_errors() {
    let output = CommandResult::Output;
    let code = |stderr| ended(Ending::Exited(3), kept("partial"), stderr);
    assert_eq!(
        answer(output, code(kept("no column 7\n"))).await,
        failed("`compare` ended with code 3: no column 7")
    );
    assert_eq!(
        answer(output, code(kept(" \n"))).await,
        failed("`compare` ended with code 3")
    );
    assert_eq!(
        answer(output, code(cut(&"día".as_bytes()[2..]))).await,
        failed("`compare` ended with code 3, and this is the end of its errors: a")
    );
    assert_eq!(
        answer(output, code(kept(b"a\xffb"))).await,
        failed("`compare` ended with code 3: a\u{fffd}b")
    );
}

#[tokio::test]
async fn a_command_that_does_not_fit_its_limits_fails() {
    let output = CommandResult::Output;
    assert_eq!(
        answer(output, ended(Ending::TimedOut, kept(""), kept("working"))).await,
        failed("`compare` did not end in 5 s: working")
    );
    assert_eq!(
        answer(output, ended(Ending::TooMuchOutput, cut("x"), kept(""))).await,
        failed("`compare` wrote more than 1 MiB")
    );
    assert_eq!(
        answer(output, ended(Ending::Exited(0), kept(b"\xff"), kept(""))).await,
        failed("the output of `compare` is not UTF-8 text")
    );
}

#[tokio::test]
async fn a_check_passes_only_with_code_zero() {
    let check = CommandResult::Check;
    assert_eq!(
        answer(check, ended(Ending::Exited(0), kept("3 ok\n"), kept(""))).await,
        checked(true, "3 ok\n")
    );
    assert_eq!(
        answer(
            check,
            ended(Ending::Exited(1), kept("1 bad"), kept("trace"))
        )
        .await,
        checked(false, "1 bad\ntrace")
    );
}

#[tokio::test]
async fn no_byte_of_an_output_that_was_not_cut_is_lost() {
    let check = CommandResult::Check;
    for broken in [b"\x80abc".as_slice(), b"\xffabc"] {
        assert_eq!(
            answer(check, ended(Ending::Exited(1), kept(broken), kept(""))).await,
            checked(false, "\u{fffd}abc")
        );
        assert_eq!(
            answer(check, ended(Ending::Exited(1), kept(""), kept(broken))).await,
            checked(false, "\u{fffd}abc")
        );
        assert_eq!(
            answer(
                CommandResult::Output,
                ended(Ending::Exited(3), kept(""), kept(broken))
            )
            .await,
            failed("`compare` ended with code 3: \u{fffd}abc")
        );
    }
    let half = ended(Ending::Exited(1), cut(b"\xb3n"), kept(""));
    assert_eq!(
        answer(check, half).await,
        checked(false, "[cut: only the last 64 KiB are here]\nn")
    );
}

#[tokio::test]
async fn a_check_that_was_killed_says_so() {
    let check = CommandResult::Check;
    let memory = "[killed by signal 9: a command that goes over its 64 MiB ends like this]";
    assert_eq!(
        answer(check, ended(Ending::Exited(137), kept(""), kept(""))).await,
        checked(false, memory)
    );
    assert_eq!(
        answer(check, ended(Ending::Exited(137), kept("1 ok"), kept(""))).await,
        checked(false, &format!("1 ok\n{memory}"))
    );
    assert_eq!(
        answer(check, ended(Ending::Exited(139), kept(""), kept("trace\n"))).await,
        checked(false, "trace\n[killed by signal 11]")
    );
    for code in [1, 128, 200, 255] {
        assert_eq!(
            answer(check, ended(Ending::Exited(code), kept(""), kept(""))).await,
            checked(false, ""),
            "{code}"
        );
    }
}

#[tokio::test]
async fn an_output_that_was_killed_says_so() {
    let killed = ended(Ending::Exited(137), kept("half"), kept("trace"));
    assert_eq!(
        answer(CommandResult::Output, killed).await,
        failed(
            "`compare` ended with code 137 [killed by signal 9: a command that goes over its 64 MiB ends like this]: trace"
        )
    );
}

#[tokio::test]
async fn a_check_that_does_not_end_answers_nothing() {
    let outcome = ended(Ending::TimedOut, kept("1 ok"), kept(""));
    assert_eq!(
        answer(CommandResult::Check, outcome).await,
        failed("`compare` did not end in 5 s")
    );
}

#[tokio::test]
async fn a_check_keeps_the_end_of_what_it_said_and_says_so() {
    const NOTICE: &str = "[cut: only the last 64 KiB are here]\n";
    let check = CommandResult::Check;
    let runner = scripted(ended(
        Ending::Exited(0),
        kept("a".repeat(64 * KIB)),
        kept("b".repeat(KIB)),
    ));
    let answered = table(check, runner.clone())
        .answer(&calling(json!({ "data": "x" })))
        .await;
    let end = format!("{}\n{}", "a".repeat(63 * KIB - 1), "b".repeat(KIB));
    assert_eq!(answered, checked(true, &format!("{NOTICE}{end}")));
    let spec = runner.seen.lock().unwrap()[0].0.clone();
    assert_eq!(
        (spec.stdout, spec.stderr),
        (Keep::Last(64 * KIB), Keep::Last(64 * KIB))
    );
    assert_eq!(
        answer(check, ended(Ending::Exited(0), kept("ok"), cut("end"))).await,
        checked(true, &format!("{NOTICE}end"))
    );
}

#[tokio::test]
async fn a_box_that_does_not_start_says_why() {
    let broken = || Err(BoxError("the box did not start: no space".to_owned()));
    assert_eq!(
        answer(CommandResult::Check, broken()).await,
        failed("`compare` could not run: the box did not start: no space")
    );
    let runner = Arc::new(Scripted {
        outcome: broken(),
        has_image: Ok(false),
        seen: Mutex::default(),
    });
    assert_eq!(
        table(CommandResult::Output, runner)
            .answer(&calling(json!({ "data": "x" })))
            .await,
        failed("`compare` is not available: its image 0123456789ab is not on this machine")
    );
    assert_eq!(
        table(CommandResult::Output, Arc::new(NoBoxes))
            .answer(&calling(json!({ "data": "x" })))
            .await,
        failed("`compare` could not run: this kernel has no boxes")
    );
}

fn slow_podman(folder: &Path) -> String {
    let program = folder.join("podman");
    let log = folder.join("log");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = run ] || exit 0\necho start >> {log}\nsleep 0.2\necho end >> {log}\n",
        log = log.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    program.display().to_string()
}

fn most_at_once(log: &str) -> usize {
    let mut running = 0_usize;
    log.lines()
        .map(|line| {
            if line == "start" {
                running += 1;
            } else {
                running -= 1;
            }
            running
        })
        .max()
        .unwrap()
}

#[tokio::test]
async fn boxes_wait_for_a_place_instead_of_failing() {
    let folder = TempDir::new().unwrap();
    let boxes = Boxes::new(&slow_podman(folder.path()), "test");
    let room = BoxRoom::new(boxes, NonZeroUsize::new(2).unwrap());
    let table = Arc::new(table(CommandResult::Output, Arc::new(room)));
    let calls: Vec<_> = (0..5)
        .map(|_| {
            let table = Arc::clone(&table);
            tokio::spawn(async move { table.answer(&calling(json!({ "data": "" }))).await })
        })
        .collect();
    for call in calls {
        assert_eq!(call.await.unwrap(), Answer::Text(String::new()));
    }
    let log = fs::read_to_string(folder.path().join("log")).unwrap();
    assert_eq!(log.matches("end").count(), 5);
    assert_eq!(most_at_once(&log), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_box_keeps_its_place_until_it_ended() {
    let folder = TempDir::new().unwrap();
    let boxes = Boxes::new(&slow_podman(folder.path()), "test");
    let room = BoxRoom::new(boxes, NonZeroUsize::MIN);
    let table = Arc::new(table(CommandResult::Output, Arc::new(room)));
    let removing = "[ \"$1\" = rm ] && sleep 0.3 && echo removed >> \"$(dirname \"$0\")/log\"\n";
    let program = folder.path().join("podman");
    let script = fs::read_to_string(&program).unwrap();
    let script = script.replacen('\n', &format!("\n{removing}"), 1);
    fs::write(&program, script).unwrap();
    let call = || {
        let table = Arc::clone(&table);
        tokio::spawn(async move { table.answer(&calling(json!({ "data": "" }))).await })
    };
    let log = || fs::read_to_string(folder.path().join("log")).unwrap_or_default();
    let first = call();
    while log().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    first.abort();
    assert_eq!(call().await.unwrap(), Answer::Text(String::new()));
    let log = log();
    let removed = log.find("removed").unwrap();
    assert_eq!(log[removed..], *"removed\nstart\nend\nremoved\n", "{log}");
}

#[tokio::test]
async fn a_call_dropped_while_it_waits_leaves_its_place_to_others() {
    let folder = TempDir::new().unwrap();
    let boxes = Boxes::new(&slow_podman(folder.path()), "test");
    let room = BoxRoom::new(boxes, NonZeroUsize::MIN);
    let table = Arc::new(table(CommandResult::Output, Arc::new(room)));
    let call = || {
        let table = Arc::clone(&table);
        tokio::spawn(async move { table.answer(&calling(json!({ "data": "" }))).await })
    };
    let first = call();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let waiting = call();
    tokio::time::sleep(Duration::from_millis(20)).await;
    waiting.abort();
    let last = call();
    assert_eq!(first.await.unwrap(), Answer::Text(String::new()));
    assert_eq!(last.await.unwrap(), Answer::Text(String::new()));
    let log = fs::read_to_string(folder.path().join("log")).unwrap();
    assert_eq!(log, "start\nend\nstart\nend\n");
}
