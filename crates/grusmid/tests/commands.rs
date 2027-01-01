mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use grusmi_abi::command::RUN_NODE;
use grusmi_abi::control::{
    BoxTrial, Call, CommandReport, CommandsReport, JobStatus, JobSummary, Launched, ProgramRow,
    ProgramState, PsResult, REJECTED, RpcError,
};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::registry::RequestKind;
use grusmi_abi::{Confidentiality, DriverClass, Isolation, JobId, NodeManifest};
use grusmi_cli::{Cli, Context, Display, Environment, execute};
use grusmi_testkit::processes::waits_for;
use grusmid::{Handle, Started, start};
use serde_json::from_value;
use support::{
    WithMail, assert_replays, crash, finished, install_program, mail_node, operator, scripted,
    with_file,
};
use tempfile::TempDir;
use tokio::time::{Instant, sleep, timeout};

const WATCH: &str = "Program watch\nInput data: the sales of the day\n\nRun compare on {data}, into changes\nReturn changes\n";

const UNCLEAN: &str = "the boxes of an earlier run could not be removed, and no box starts until the daemon starts again";

const PODMAN: &str = r#"#!/bin/sh
here="$(dirname "$0")"
echo "$*" >> "$here/log"
case "$1" in
  image) grep -q "$3" "$here/images" ;;
  container) [ ! -e "$here/refused" ] ;;
  rm)
    [ ! -e "$here/stuck" ] || { echo "the storage is locked" >&2; exit 125; }
    [ -e "$here/boxes" ] || exit 0
    while read -r pid label; do
      [ "$4" = "--filter=label=$label" ] || continue
      grep -qa "$here/podman" "/proc/$pid/cmdline" 2>/dev/null || continue
      kill -KILL "$pid"
    done < "$here/boxes"
    exit 0 ;;
  run)
    for word; do
      case "$word" in
        --label=*) echo "$$ ${word#--label=}" >> "$here/boxes" ;;
        sha256:*)
          if ! grep -q "$word" "$here/images"; then
            touch "$here/refused"
            echo "image not known" >&2
            exit 125
          fi ;;
      esac
    done
    case "$word" in
      echo) cat ;;
      true)
        [ ! -e "$here/noisy" ] || head -c 100000 /dev/zero
        [ ! -e "$here/bare" ] || exit 127 ;;
      fail) echo "no data" >&2; exit 3 ;;
      slow)
        echo "$$" >> "$here/started"
        @WAIT@
        echo finished ;;
    esac ;;
esac
"#;

struct Machine {
    state: TempDir,
    tools: TempDir,
}

impl Machine {
    fn new() -> Machine {
        let machine = Machine {
            state: TempDir::new().unwrap(),
            tools: TempDir::new().unwrap(),
        };
        let podman = machine.tool("podman");
        fs::write(&podman, PODMAN.replace("@WAIT@", &waits_for("$here", "go"))).unwrap();
        fs::set_permissions(&podman, fs::Permissions::from_mode(0o755)).unwrap();
        machine.load('a');
        machine
    }

    fn tool(&self, name: &str) -> PathBuf {
        self.tools.path().join(name)
    }

    fn load(&self, digit: char) {
        fs::write(self.tool("images"), format!("{}\n", image(digit))).unwrap();
    }

    fn log(&self) -> String {
        fs::read_to_string(self.tool("log")).unwrap_or_default()
    }

    fn started(&self) -> usize {
        let started = fs::read_to_string(self.tool("started")).unwrap_or_default();
        started.lines().count()
    }

    fn let_go(&self) {
        fs::write(self.tool("go"), "").unwrap();
    }

    fn file(&self, commands: &str) -> String {
        format!("[boxes]\npodman = {:?}\n{commands}", self.tool("podman"))
    }

    async fn start(&self, commands: &str) -> Started {
        let (cores, _) = scripted(Vec::new());
        start(with_file(&self.state, &self.file(commands)), cores)
            .await
            .unwrap()
    }
}

fn image(digit: char) -> String {
    format!("sha256:{}", digit.to_string().repeat(64))
}

fn compare(run: &str, digit: char, rest: &str) -> String {
    format!(
        "[commands.compare]\nimage = \"{}\"\nrun = [\"{run}\"]\n{rest}",
        image(digit)
    )
}

async fn launch(handle: &Handle, data: &str) -> Result<JobId, RpcError> {
    launch_named(handle, "watch", data).await
}

async fn launch_named(handle: &Handle, name: &str, data: &str) -> Result<JobId, RpcError> {
    let call = Call::RunProgram {
        name: name.to_owned(),
        digest: None,
        arguments: BTreeMap::from([("data".to_owned(), data.to_owned())]),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = handle.registry(operator(), call).await?;
    Ok(from_value::<Launched>(launched).unwrap().job)
}

async fn end_of(handle: &Handle, job: JobId) -> JobSummary {
    finished(handle.attach(job).await.unwrap()).await
}

async fn until(what: &str, holds: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(10);
    while !holds() {
        assert!(Instant::now() < limit, "{what}");
        sleep(Duration::from_millis(10)).await;
    }
}

async fn programs(handle: &Handle) -> Vec<ProgramRow> {
    let rows = handle.call(Call::Programs).await.unwrap();
    from_value(rows).unwrap()
}

async fn asked(handle: &Handle) -> Vec<(String, String)> {
    let items = handle.registry(operator(), Call::Inbox).await.unwrap();
    from_value::<Vec<InboxItem>>(items)
        .unwrap()
        .into_iter()
        .filter_map(|item| match item {
            InboxItem::Install {
                id,
                request: RequestKind::Program,
                digest,
                ..
            } => Some((id, digest)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_program_runs_a_command_of_the_operator_without_declaring_its_node() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "--help\nday 7").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(ended.output.as_deref(), Some("--help\nday 7"));
    let log = machine.log();
    let runs: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("run "))
        .collect();
    assert_eq!(runs.len(), 1, "{log}");
    assert!(
        runs[0].ends_with(&format!("-- {} echo", image('a'))),
        "{log}"
    );
    crash(daemon).await;
    assert_replays(&machine.state);
}

#[tokio::test]
async fn a_command_that_fails_fails_its_line_with_its_code() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("fail", 'a', "")).await;
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "x").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.status, JobStatus::Failed);
    let failure = ended.failure.unwrap();
    assert!(failure.contains("line 4"), "{failure}");
    assert!(
        failure.contains("`compare` ended with code 3: no data"),
        "{failure}"
    );
}

#[tokio::test]
async fn an_output_is_read_with_the_type_of_its_line() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    let typed = WATCH.replace(
        ", into changes",
        ", as a forecast with rain from 0 to 100 and wind (number), into changes",
    );
    install_program(&daemon.handle, &typed).await;
    let good = "{\"rain\": 70, \"wind\": 8.5}";
    let job = launch(&daemon.handle, good).await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(
        ended.value,
        Some(serde_json::json!({ "rain": 70, "wind": 8.5 }))
    );
    for bad in ["{\"rain\": 170, \"wind\": 8.5}", "it will rain", ""] {
        let job = launch(&daemon.handle, bad).await.unwrap();
        let ended = end_of(&daemon.handle, job).await;
        assert_eq!(ended.status, JobStatus::Failed, "{bad}: {ended:?}");
    }
}

#[tokio::test]
async fn a_check_decides_without_a_written_type() {
    let machine = Machine::new();
    let source = "Program watch\nInput data: x\n\nRun compare on {data}, into check\nIf check passed is yes:\n  Return \"good\"\nReturn \"bad\"\n";
    for (run, answer) in [("echo", "good"), ("fail", "bad")] {
        let machine_file = compare(run, 'a', "result = \"check\"\n");
        let daemon = machine.start(&machine_file).await;
        install_program(&daemon.handle, source).await;
        let job = launch(&daemon.handle, "x").await.unwrap();
        let ended = end_of(&daemon.handle, job).await;
        assert_eq!(ended.output.as_deref(), Some(answer), "{ended:?}");
        crash(daemon).await;
    }
}

#[tokio::test]
async fn the_daemon_answers_while_boxes_run_and_a_job_waits_for_its_place() {
    let machine = Machine::new();
    let commands = format!("at_once = 1\n{}", compare("slow", 'a', ""));
    let daemon = machine.start(&commands).await;
    install_program(&daemon.handle, WATCH).await;
    let first = launch(&daemon.handle, "1").await.unwrap();
    let second = launch(&daemon.handle, "2").await.unwrap();
    until("the first box never started", || machine.started() == 1).await;
    let answered = timeout(Duration::from_secs(2), daemon.handle.call(Call::Ps)).await;
    let ps: PsResult = from_value(answered.unwrap().unwrap()).unwrap();
    assert_eq!(ps.jobs.len(), 2);
    sleep(Duration::from_millis(200)).await;
    assert_eq!(machine.started(), 1);
    machine.let_go();
    for job in [first, second] {
        let ended = end_of(&daemon.handle, job).await;
        assert_eq!(ended.output.as_deref(), Some("finished\n"), "{ended:?}");
    }
    assert_eq!(machine.started(), 2);
}

#[tokio::test]
async fn cancelling_a_job_removes_its_box() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("slow", 'a', "")).await;
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "1").await.unwrap();
    until("the box never started", || machine.started() == 1).await;
    daemon.handle.call(Call::Kill { job }).await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.status, JobStatus::Killed);
    let removal = "rm --force --time=0 --ignore grusmi-";
    until("the box was not removed", || {
        machine.log().contains(removal)
    })
    .await;
}

#[tokio::test]
async fn a_restart_removes_the_boxes_it_left_and_repeats_the_command_without_asking() {
    let machine = Machine::new();
    let commands = compare("slow", 'a', "");
    let daemon = machine.start(&commands).await;
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "1").await.unwrap();
    until("the box never started", || machine.started() == 1).await;
    let log = machine.log();
    let label = log
        .split_whitespace()
        .find_map(|word| word.strip_prefix("--label="))
        .unwrap()
        .to_owned();
    let client = fs::read_to_string(machine.tool("started")).unwrap();
    let client = PathBuf::from("/proc").join(client.trim());
    crash(daemon).await;
    assert!(client.exists());
    fs::remove_file(machine.tool("log")).unwrap();

    let daemon = machine.start(&commands).await;
    until("the box was not repeated", || machine.started() == 2).await;
    until("the first box is still there", || !client.exists()).await;
    let log = machine.log();
    let calls: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("run ") || line.contains("--filter="))
        .collect();
    assert_eq!(calls.len(), 2, "{log}");
    assert_eq!(
        calls[0],
        format!("rm --force --time=0 --filter=label={label}")
    );
    assert!(calls[1].contains(&format!("--label={label} ")), "{log}");
    assert!(asked(&daemon.handle).await.is_empty());
    machine.let_go();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.output.as_deref(), Some("finished\n"), "{ended:?}");
}

#[tokio::test]
async fn a_daemon_without_commands_never_calls_podman() {
    let machine = Machine::new();
    let daemon = machine.start("").await;
    crash(daemon).await;
    assert_eq!(machine.log(), "");
}

#[tokio::test]
async fn a_changed_command_asks_for_approval_again_and_shows_both_versions() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    install_program(&daemon.handle, WATCH).await;
    crash(daemon).await;

    machine.load('b');
    let changed = compare("echo", 'b', "seconds = 90\n");
    let daemon = machine.start(&changed).await;
    let refusal = "program `watch`: the command `compare` changed after the program was approved; see the change and approve it in grusmi inbox";
    assert_eq!(
        launch(&daemon.handle, "x").await.unwrap_err(),
        RpcError::new(REJECTED, refusal)
    );
    assert!(daemon.warnings.iter().any(|warning| warning == refusal));
    let rows = programs(&daemon.handle).await;
    let [before, now] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    assert_eq!(before.problem.as_deref(), Some(refusal));
    assert_eq!(now.state, ProgramState::Pending);
    let changes = now
        .review
        .as_ref()
        .unwrap()
        .changes_since(before.review.as_ref().unwrap());
    assert_eq!(
        changes,
        [
            "+ runs: run.compare as echo in the image bbbbbbbbbbbb, up to 256 MiB and 90 s",
            "- runs: run.compare as echo in the image aaaaaaaaaaaa, up to 256 MiB and 60 s",
        ]
    );
    let requests = asked(&daemon.handle).await;
    let [(id, digest)] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    let approve = Call::RequestApprove {
        id: id.clone(),
        digest: digest.clone(),
    };
    daemon.handle.registry(operator(), approve).await.unwrap();
    let job = launch(&daemon.handle, "x").await.unwrap();
    assert_eq!(end_of(&daemon.handle, job).await.status, JobStatus::Done);
}

#[tokio::test]
async fn a_result_that_stops_being_a_secret_changes_what_leaves() {
    let sending = "Program watch\nInput data (public): the sales of the day\nShare run with team@example.com\n\nRun compare on {data}, into changes\nSend {changes} to team@example.com\nReturn changes\n";
    let machine = Machine::new();
    let start = async |confidential: bool| {
        let command = compare("echo", 'a', &format!("confidential = {confidential}\n"));
        let file = format!(
            "{}\n{}",
            machine.file(&command),
            mail_node("confidential", &[])
        );
        let drivers = WithMail(scripted(Vec::new()).0, Arc::default());
        start(with_file(&machine.state, &file), drivers)
            .await
            .unwrap()
    };
    let daemon = start(true).await;
    install_program(&daemon.handle, sending).await;
    crash(daemon).await;
    let daemon = start(false).await;
    let rows = programs(&daemon.handle).await;
    let [before, now] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    let changes = now
        .review
        .as_ref()
        .unwrap()
        .changes_since(before.review.as_ref().unwrap());
    let leaves: Vec<&String> = changes
        .iter()
        .filter(|change| change.contains("leaves: "))
        .collect();
    assert_eq!(
        leaves,
        [
            "+ leaves: public run to team@example.com, untrusted (Share run with team@example.com)",
            "- leaves: CONFIDENTIAL run to team@example.com, untrusted (Share run with team@example.com)",
        ],
        "{changes:?}"
    );
}

#[tokio::test]
async fn a_command_that_returns_to_what_it_was_needs_no_approval() {
    let machine = Machine::new();
    let original = compare("echo", 'a', "");
    let daemon = machine.start(&original).await;
    install_program(&daemon.handle, WATCH).await;
    crash(daemon).await;
    let daemon = machine.start(&compare("echo", 'a', "seconds = 90\n")).await;
    assert_eq!(asked(&daemon.handle).await.len(), 1);
    crash(daemon).await;

    let daemon = machine.start(&original).await;
    assert_eq!(asked(&daemon.handle).await, []);
    assert_eq!(programs(&daemon.handle).await.len(), 1);
    let job = launch(&daemon.handle, "x").await.unwrap();
    assert_eq!(end_of(&daemon.handle, job).await.status, JobStatus::Done);
}

#[tokio::test]
async fn a_command_with_another_result_needs_the_program_installed_again() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    install_program(&daemon.handle, WATCH).await;
    crash(daemon).await;

    let checking = compare("echo", 'a', "result = \"check\"\n");
    let daemon = machine.start(&checking).await;
    assert_eq!(asked(&daemon.handle).await, []);
    assert_eq!(
        launch(&daemon.handle, "x").await.unwrap_err().message,
        "program `watch`: the command `compare` changed after the program was approved; install it again to approve the change"
    );
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "x").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(
        ended.value,
        Some(serde_json::json!({ "passed": true, "output": "x" }))
    );
}

#[tokio::test]
async fn a_command_with_another_phrase_needs_the_program_installed_again() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    install_program(&daemon.handle, WATCH).await;
    crash(daemon).await;
    let daemon = machine.start(&compare("echo", 'a', "seconds = 90\n")).await;
    assert_eq!(asked(&daemon.handle).await.len(), 1);
    crash(daemon).await;

    let phrase = "phrase = \"Run compare on {csv}\"\n";
    let daemon = machine.start(&compare("echo", 'a', phrase)).await;
    assert_eq!(asked(&daemon.handle).await, []);
    assert_eq!(
        launch(&daemon.handle, "x").await.unwrap_err().message,
        "program `watch`: the command `compare` changed after the program was approved; install it again to approve the change"
    );
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "x").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.output.as_deref(), Some("x"), "{ended:?}");
}

#[tokio::test]
async fn a_command_that_is_gone_stops_its_programs() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    install_program(&daemon.handle, WATCH).await;
    crash(daemon).await;

    let daemon = machine.start("").await;
    assert_eq!(asked(&daemon.handle).await, []);
    assert_eq!(
        launch(&daemon.handle, "x").await.unwrap_err().message,
        "program `watch`: the command `compare` is no longer in the configuration; install it again to approve the change"
    );
}

async fn tested(folder: &Path) -> String {
    let path = folder.to_str().unwrap();
    let cli = Cli::try_parse_from(["grusmi", "test", path]).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: Environment::default(),
        answers: None,
        socket: PathBuf::new(),
        json: false,
        terminal: false,
        display: Display::default(),
        input: &mut std::io::empty(),
    };
    let ended = execute(cli.command, context, &mut out, &mut std::io::sink()).await;
    assert_eq!(ended, Ok(1));
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn an_action_nobody_offers_fails_the_same_in_a_test_and_in_an_install() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    let folder = TempDir::new().unwrap();
    let cases = "[commands.compare]\n\n[[case]]\nname = \"compares\"\ninputs = { data = \"1\" }\n[[case.command]]\nname = \"compare\"\noutput = \"1\"\n";
    fs::write(folder.path().join("watch.test.toml"), cases).unwrap();
    let written = [
        (
            "Run comapre on {data}",
            "line 4: Run is an action here and must be written as: Run compare on <data>. To ask a model instead, start with another word.",
        ),
        (
            "Send {data} to a@b.c",
            "line 4: Send is an action and no node here offers it. To ask a model instead, start with another word.",
        ),
    ];
    for (line, problem) in written {
        let source = WATCH.replace("Run compare on {data}", line);
        fs::write(folder.path().join("watch.grus"), &source).unwrap();
        let out = tested(folder.path()).await;
        assert!(out.contains(problem), "{out}");
        let call = Call::ProgramInstall {
            source,
            approve: None,
            parts: BTreeMap::new(),
        };
        let refused = daemon.handle.registry(operator(), call).await.unwrap_err();
        assert_eq!(refused, RpcError::new(REJECTED, problem));
    }
}

#[tokio::test]
async fn a_missing_image_leaves_only_its_command_out() {
    let machine = Machine::new();
    let other = compare("echo", 'c', "").replace("compare", "other");
    let commands = format!("{}{other}", compare("echo", 'a', ""));
    let daemon = machine.start(&commands).await;
    let report = daemon.handle.call(Call::Commands).await.unwrap();
    let state = |name: &str, digit: char, has_image: bool| CommandReport {
        name: name.to_owned(),
        image: digit.to_string().repeat(12),
        has_image,
    };
    assert_eq!(
        from_value::<CommandsReport>(report).unwrap(),
        CommandsReport {
            commands: vec![state("compare", 'a', true), state("other", 'c', false)],
            boxes: Some(BoxTrial::Works),
        }
    );
    install_program(&daemon.handle, WATCH).await;
    let source = WATCH
        .replace("Program watch", "Program another")
        .replace("Run compare", "Run other");
    install_program(&daemon.handle, &source).await;
    let job = launch(&daemon.handle, "x").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.output.as_deref(), Some("x"), "{ended:?}");
    let job = launch_named(&daemon.handle, "another", "x").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.status, JobStatus::Failed);
    let failure = ended.failure.unwrap();
    assert!(
        failure.contains("`other` is not available: its image cccccccccccc is not on this machine"),
        "{failure}"
    );
}

#[tokio::test]
async fn doctor_asks_the_daemon_about_its_commands() {
    let machine = Machine::new();
    let (cores, _) = scripted(Vec::new());
    let socket = machine.state.path().join("k.sock");
    let commands = compare("echo", 'c', "");
    let options = with_file(&machine.state, &machine.file(&commands));
    let _service = grusmid::launch(options, &socket, cores).await.unwrap();
    let cli = Cli::try_parse_from(["grusmi", "--json", "doctor"]).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: Environment {
            runtime_dir: Some(machine.state.path().join("run")),
            home: Some(machine.state.path().to_path_buf()),
            daemon: None,
            ..Environment::default()
        },
        answers: None,
        socket: socket.clone(),
        json: true,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut std::io::empty(),
    };
    let code = execute(cli.command, context, &mut out, &mut std::io::sink()).await;
    assert_eq!(code.unwrap(), 1);
    let report: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let checks = report["checks"].as_array().unwrap();
    let of_the_command = checks
        .iter()
        .find(|check| check["name"] == "command compare")
        .unwrap();
    assert_eq!(
        of_the_command["detail"],
        "not available: its image cccccccccccc is not on this machine"
    );
}

async fn trial(daemon: &Started) -> Option<BoxTrial> {
    let report = daemon.handle.call(Call::Commands).await.unwrap();
    from_value::<CommandsReport>(report).unwrap().boxes
}

#[tokio::test]
async fn doctor_waits_for_a_place_and_runs_nothing_of_the_operator() {
    let machine = Machine::new();
    let commands = format!("at_once = 1\n{}", compare("slow", 'a', ""));
    let daemon = machine.start(&commands).await;
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "1").await.unwrap();
    until("the box never started", || machine.started() == 1).await;
    assert_eq!(trial(&daemon).await, Some(BoxTrial::Busy));
    machine.let_go();
    end_of(&daemon.handle, job).await;
    assert_eq!(trial(&daemon).await, Some(BoxTrial::Works));
    assert_eq!(machine.started(), 1);
    let log = machine.log();
    let runs: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("run "))
        .collect();
    assert_eq!(runs.len(), 2, "{log}");
    assert!(
        runs[1].ends_with(&format!("-- {} true", image('a'))),
        "{log}"
    );
}

#[tokio::test]
async fn a_box_that_is_cut_does_not_count_as_one_that_works() {
    let machine = Machine::new();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    fs::write(machine.tool("noisy"), "").unwrap();
    assert_eq!(
        trial(&daemon).await,
        Some(BoxTrial::Fails(
            "a box that should say nothing wrote too much".to_owned()
        ))
    );
}

#[tokio::test]
async fn no_command_runs_after_a_cleaning_that_failed() {
    let machine = Machine::new();
    fs::write(machine.tool("stuck"), "").unwrap();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    let problem = &format!("{UNCLEAN}: podman rm failed: the storage is locked");
    assert!(daemon.warnings.contains(problem), "{:?}", daemon.warnings);
    assert_eq!(trial(&daemon).await, Some(BoxTrial::Fails(problem.clone())));
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "x").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.status, JobStatus::Failed);
    let failure = ended.failure.unwrap();
    assert!(failure.contains(problem.as_str()), "{failure}");
    assert!(!machine.log().contains("run "), "{}", machine.log());
    crash(daemon).await;

    fs::remove_file(machine.tool("stuck")).unwrap();
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    let job = launch(&daemon.handle, "x").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.output.as_deref(), Some("x"), "{ended:?}");
}

#[tokio::test]
async fn a_daemon_without_podman_starts_and_says_what_does_not_run() {
    let machine = Machine::new();
    fs::remove_file(machine.tool("podman")).unwrap();
    let missing = format!("`{}` not found", machine.tool("podman").display());
    let daemon = machine.start(&compare("echo", 'a', "")).await;
    assert!(
        daemon.warnings.contains(&format!("{UNCLEAN}: {missing}")),
        "{:?}",
        daemon.warnings
    );
    let report = daemon.handle.call(Call::Commands).await.unwrap();
    assert_eq!(
        from_value::<CommandsReport>(report).unwrap(),
        CommandsReport {
            commands: Vec::new(),
            boxes: Some(BoxTrial::Fails(format!("{UNCLEAN}: {missing}"))),
        }
    );
    install_program(&daemon.handle, WATCH).await;
    let job = launch(&daemon.handle, "x").await.unwrap();
    let ended = end_of(&daemon.handle, job).await;
    assert_eq!(ended.status, JobStatus::Failed);
    assert!(ended.failure.unwrap().contains(&missing));
}

#[tokio::test]
async fn nobody_adds_the_node_of_the_commands_from_outside() {
    let machine = Machine::new();
    let daemon = machine.start("").await;
    let manifest = NodeManifest {
        name: RUN_NODE.to_owned(),
        driver: RUN_NODE.to_owned(),
        class: DriverClass::Device,
        max_confidentiality: Confidentiality::Confidential,
        settings: BTreeMap::new(),
        secrets: Vec::new(),
        network: Vec::new(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: None,
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    };
    let add = Call::NodeAdd {
        manifest: Box::new(manifest),
        approve: None,
    };
    assert_eq!(
        daemon.handle.registry(operator(), add).await.unwrap_err(),
        RpcError::new(
            REJECTED,
            "node `run`: that name belongs to the commands of the operator, written in [commands.<name>]"
        )
    );
}

#[tokio::test]
async fn a_loop_never_runs_more_boxes_than_its_own_limit() {
    let machine = Machine::new();
    let commands = format!("at_once = 8\n{}", compare("slow", 'a', ""));
    let daemon = machine.start(&commands).await;
    let source = "Program watch\nInput data: a list of text\n\nFor each note in {data}, up to 2 at once, collecting out into all:\n  Run compare on {note}, into out\nReturn all\n";
    install_program(&daemon.handle, source).await;
    let job = launch(&daemon.handle, r#"["1","2","3","4"]"#)
        .await
        .unwrap();
    until("the first boxes never started", || machine.started() == 2).await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(machine.started(), 2);
    machine.let_go();
    let ended = end_of(&daemon.handle, job).await;
    let all = r#"["finished\n","finished\n","finished\n","finished\n"]"#;
    assert_eq!(ended.output.as_deref(), Some(all), "{ended:?}");
    assert_eq!(machine.started(), 4);
}
