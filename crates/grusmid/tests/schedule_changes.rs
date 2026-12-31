mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::control::{Call, Client, Installed, JobStatus, REJECTED, RpcError};
use grusmi_abi::registry::RegistryView;
use grusmi_abi::schedule::{RunState, ScheduleRow};
use grusmi_runtime::Cores;
use grusmid::{Handle, Started, start};
use serde_json::{Value, from_value, json};
use support::{
    FakeClock, Mail, WithMail, crash, files_node, finished, install_program, mail_node, operator,
    with_file,
};
use tempfile::TempDir;

const RAIN: &str = "Program rain\nInput city: a city\n\nTell the operator {city}\nReturn city\n";
const SENDS: &str = "Program rain\nInput city: a city\nShare city with team@example.com\n\nTell the operator {city}\nSend {city} to team@example.com\nReturn city\n";
const SAVES: &str = "Program rain\nInput city: a city\n\nTell the operator {city}\nSave {city} to out/a.txt\nReturn city\n";
const HELLO: &str = "Program hello\n\nTell the operator \"hi\"\nReturn \"hi\"\n";
const CHECKER: &str = "Program checker\n\nRun check, into found\nReturn found\n";
const COMMAND: &str = "[commands.check]\nimage = \"sha256:0000000000000000000000000000000000000000000000000000000000000001\"\nrun = [\"echo\", \"v1\"]\nphrase = \"Run check\"\n\n";
const COURIER: &str =
    "Program courier\n\nRead a.txt, into text\nSend {text} to ana@example.com\nReturn \"ok\"\n";

struct Desk {
    state: TempDir,
    clock: Arc<FakeClock>,
    mail: Arc<Mail>,
}

impl Desk {
    fn at(now: &str) -> Desk {
        Desk {
            state: TempDir::new().unwrap(),
            clock: Arc::new(FakeClock::at(now)),
            mail: Arc::default(),
        }
    }

    async fn start(&self) -> Started {
        self.start_with("", "", &mail_node("confidential", &[]))
            .await
    }

    async fn start_with(&self, first: &str, files: &str, last: &str) -> Started {
        let root = support::files_root(&self.state);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "words").unwrap();
        let node = files_node(&root);
        let mut options = with_file(
            &self.state,
            &format!("{first}{}\n{files}\n{last}", node.trim_end()),
        );
        options.clock = self.clock.clone();
        start(options, WithMail(Cores::new(), self.mail.clone()))
            .await
            .unwrap()
    }
}

fn adding(program: &str, every: &str, inputs: &[(&str, &str)]) -> Call {
    let named = inputs.iter();
    Call::ScheduleAdd {
        program: program.to_owned(),
        every: every.to_owned(),
        name: None,
        zone: None,
        arguments: named
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    }
}

async fn ask(handle: &Handle, call: Call) -> Result<Value, RpcError> {
    handle.registry(operator(), call).await
}

async fn row(handle: &Handle, name: &str) -> ScheduleRow {
    ask(handle, Call::Schedules).await.unwrap();
    let rows: Vec<ScheduleRow> = from_value(ask(handle, Call::Schedules).await.unwrap()).unwrap();
    rows.into_iter().find(|row| row.name == name).unwrap()
}

async fn settled(handle: &Handle, name: &str) -> ScheduleRow {
    for _ in 0..500 {
        let row = row(handle, name).await;
        if !row.runs.iter().any(|run| run.state.is_open()) {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the run did not end: {:?}", row(handle, name).await);
}

async fn paused(handle: &Handle, name: &str) -> Option<String> {
    row(handle, name).await.paused
}

fn runs(row: &ScheduleRow) -> Vec<(&str, RunState)> {
    let runs = row.runs.iter();
    runs.map(|run| (&run.due[11..19], run.state)).collect()
}

fn resuming(name: &str) -> Call {
    let name = name.to_owned();
    Call::ScheduleResume { name }
}

#[tokio::test]
async fn a_version_that_can_do_more_pauses_its_schedule_until_an_operator_accepts_it() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, RAIN).await;
    ask(handle, adding("rain", "day 06:00", &[("city", "lima")]))
        .await
        .unwrap();
    let check = Call::ProgramCheck {
        source: SENDS.to_owned(),
        parts: BTreeMap::new(),
    };
    let checked: Installed = from_value(ask(handle, check).await.unwrap()).unwrap();
    install_program(handle, SENDS).await;
    let why = paused(handle, "rain").await.unwrap();
    assert_eq!(checked.pauses[0].reason, why);
    for gained in [
        "does: emit mail.send to team@example.com",
        "leaves: CONFIDENTIAL city to team@example.com",
        "Share city with team@example.com",
    ] {
        assert!(why.contains(gained), "{why}");
    }
    assert!(!why.contains("sys_tell") && !why.contains("lima"), "{why}");
    desk.clock.set("2026-12-29T06:00:00Z");
    assert!(row(handle, "rain").await.runs.is_empty());
    assert!(desk.mail.sent().is_empty());

    ask(handle, resuming("rain")).await.unwrap();
    crash(daemon).await;
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    assert_eq!(paused(handle, "rain").await, None);
    desk.clock.set("2026-12-30T06:00:00Z");
    assert_eq!(settled(handle, "rain").await.runs[0].state, RunState::Done);
    assert_eq!(desk.mail.sent().len(), 1);
    install_program(handle, RAIN).await;
    assert_eq!(paused(handle, "rain").await, None);
    install_program(handle, SAVES).await;
    let why = paused(handle, "rain").await.unwrap();
    assert!(why.contains("change fs.write in out/a.txt"), "{why}");
}

#[tokio::test]
async fn a_version_that_returns_what_was_dropped_needs_no_new_consent() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, SAVES).await;
    ask(handle, adding("rain", "day 06:00", &[("city", "lima")]))
        .await
        .unwrap();
    for source in [RAIN, SAVES] {
        install_program(handle, source).await;
        assert_eq!(paused(handle, "rain").await, None, "{source}");
    }
}

#[tokio::test]
async fn the_schedule_of_who_is_no_longer_an_operator_is_paused() {
    let uid = operator().uid;
    let other = uid + 1;
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let both = format!("[operators]\nuids = [{uid}, {other}]\n\n");
    let mail = mail_node("confidential", &[]);
    let daemon = desk.start_with(&both, "", &mail).await;
    install_program(&daemon.handle, HELLO).await;
    let client = Client {
        uid: other,
        exe: None,
    };
    let added = daemon
        .handle
        .registry(client.clone(), adding("hello", "1 hour", &[]))
        .await;
    added.unwrap();
    desk.clock.set("2026-12-29T11:00:00Z");
    assert_eq!(
        settled(&daemon.handle, "hello").await.runs[0].state,
        RunState::Done
    );
    crash(daemon).await;

    let daemon = desk
        .start_with(&format!("[operators]\nuids = [{uid}]\n\n"), "", &mail)
        .await;
    let handle = &daemon.handle;
    let why = paused(handle, "hello").await.unwrap();
    assert!(why.contains(&format!("uid {other}")), "{why}");
    desk.clock.set("2026-12-29T12:00:00Z");
    assert_eq!(row(handle, "hello").await.runs.len(), 1);
    let refused = ask(handle, resuming("hello")).await.unwrap_err();
    assert_eq!(refused.code, REJECTED);
    assert!(refused.message.contains("no longer an operator"));
    let job = row(handle, "hello").await.runs[0].job.unwrap();
    let standing = handle.status(client, job).await.unwrap();
    assert_eq!(standing.status, Some(JobStatus::Done));
}

async fn until_paused(handle: &Handle, name: &str) -> String {
    for _ in 0..500 {
        if let Some(why) = paused(handle, name).await {
            return why;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the schedule goes on: {:?}", row(handle, name).await);
}

async fn digest_of(handle: &Handle, node: &str) -> String {
    let view = ask(handle, Call::Registry).await.unwrap();
    let view: RegistryView = from_value(view).unwrap();
    let mut nodes = view.nodes.into_iter();
    let entry = nodes.find(|entry| entry.manifest.name == node).unwrap();
    entry.approved_digest.unwrap()
}

#[tokio::test]
async fn a_node_that_goes_away_pauses_the_schedules_that_need_it() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let mail = mail_node("confidential", &[]);
    let daemon = desk
        .start_with(COMMAND, "confidential = \"false\"", &mail)
        .await;
    let handle = &daemon.handle;
    install_program(handle, CHECKER).await;
    install_program(handle, COURIER).await;
    install_program(handle, HELLO).await;
    for program in ["checker", "courier", "hello"] {
        ask(handle, adding(program, "day 06:00", &[]))
            .await
            .unwrap();
    }
    let digest = digest_of(handle, "run").await;
    ask(handle, Call::Revoke { digest }).await.unwrap();
    until_paused(handle, "checker").await;
    assert_eq!(paused(handle, "courier").await, None);
    let digest = digest_of(handle, "mail").await;
    ask(handle, Call::Revoke { digest }).await.unwrap();
    let why = until_paused(handle, "courier").await;
    assert_eq!(why, "`courier` uses `mail.send` and no node offers it");
    assert_eq!(paused(handle, "hello").await, None);
    let refused = ask(handle, adding("courier", "1 hour", &[])).await;
    assert_eq!(refused.unwrap_err().message, why);
}

#[tokio::test]
async fn a_node_that_becomes_confidential_pauses_the_schedule_that_would_leak() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let mail = mail_node("confidential", &[]);
    let daemon = desk.start_with("", "confidential = \"false\"", &mail).await;
    install_program(&daemon.handle, COURIER).await;
    ask(&daemon.handle, adding("courier", "day 06:00", &[]))
        .await
        .unwrap();
    crash(daemon).await;
    let daemon = desk.start_with("", "confidential = \"true\"", &mail).await;
    let handle = &daemon.handle;
    let why = paused(handle, "courier").await.unwrap();
    assert!(why.contains("ana@example.com; add: Share"), "{why}");
    desk.clock.set("2026-12-29T06:00:00Z");
    assert!(row(handle, "courier").await.runs.is_empty());
}

#[tokio::test]
async fn a_node_with_another_account_pauses_the_schedules_that_use_it_until_they_are_resumed() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, SENDS).await;
    ask(handle, adding("rain", "day 06:00", &[("city", "lima")]))
        .await
        .unwrap();
    let other = format!(
        "{}from = \"home@example.com\"\n",
        mail_node("confidential", &[])
    );
    let node = support::parse_file(&other).nodes.remove(0);
    let approve = Some(node.digest());
    let manifest = Box::new(node);
    ask(handle, Call::NodeAdd { manifest, approve })
        .await
        .unwrap();

    let why = until_paused(handle, "rain").await;
    assert!(
        why.contains("from was not set and is home@example.com"),
        "{why}"
    );

    install_program(handle, SENDS).await;
    let told = ask(handle, resuming("rain")).await.unwrap_err().message;
    assert!(
        told.contains("mail (mail, from home@example.com)"),
        "{told}"
    );
    ask(handle, resuming("rain")).await.unwrap();
    desk.clock.set("2026-12-29T06:00:00Z");
    assert_eq!(settled(handle, "rain").await.runs[0].state, RunState::Done);
}

#[tokio::test]
async fn a_run_sixty_seconds_late_does_not_lose_the_next_one() {
    let desk = Desk::at("2026-12-29T09:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    ask(handle, adding("hello", "1 minute", &[])).await.unwrap();
    desk.clock.set("2026-12-29T10:01:00Z");
    settled(handle, "hello").await;
    let row = settled(handle, "hello").await;
    assert_eq!(runs(&row)[0], ("10:00:00", RunState::Done));
    assert_eq!(runs(&row)[1].0, "10:01:00");
    assert_eq!(row.next.as_deref(), Some("2026-12-29T10:02:00+00:00"));
    desk.clock.set("2026-12-29T10:03:30Z");
    settled(handle, "hello").await;
    let row = settled(handle, "hello").await;
    assert_eq!(
        runs(&row)[2..],
        [
            ("10:02:00", RunState::Skipped),
            ("10:03:00", RunState::Done)
        ]
    );
}

#[tokio::test]
async fn a_schedule_created_again_never_takes_the_job_of_the_one_before() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    ask(handle, adding("hello", "1 hour", &[])).await.unwrap();
    desk.clock.set("2026-12-29T11:00:00Z");
    let ran = settled(handle, "hello").await;
    assert_eq!(runs(&ran), [("11:00:00", RunState::Done)]);
    let name = "hello".to_owned();
    ask(handle, Call::ScheduleRemove { name }).await.unwrap();
    desk.clock.set("2026-12-29T10:00:00Z");
    ask(handle, adding("hello", "1 hour", &[])).await.unwrap();
    crash(daemon).await;

    let path = desk.state.path().join("schedules/hello.json");
    let mut saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    saved["runs"] = json!([{ "due_ms": ran.runs[0].due_ms, "state": "starting" }]);
    fs::write(path, saved.to_string()).unwrap();
    let daemon = desk.start().await;
    let run = row(&daemon.handle, "hello").await.runs.remove(0);
    assert_eq!((run.state, run.job), (RunState::Skipped, None));
}

#[tokio::test]
async fn an_interval_follows_a_clock_set_back_and_repeats_no_instant() {
    let desk = Desk::at("2026-12-29T07:55:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    ask(handle, adding("hello", "5 minutes", &[]))
        .await
        .unwrap();
    for now in ["2026-12-29T08:00:00Z", "2026-12-29T08:05:00Z"] {
        desk.clock.set(now);
        settled(handle, "hello").await;
    }
    desk.clock.set("2026-12-29T08:04:30Z");
    let next = row(handle, "hello").await.next;
    assert_eq!(next.as_deref(), Some("2026-12-29T08:10:00+00:00"));
    desk.clock.set("2026-12-29T08:00:00Z");
    let next = row(handle, "hello").await.next;
    assert_eq!(next.as_deref(), Some("2026-12-29T08:05:01+00:00"));
    desk.clock.set("2026-12-29T08:05:01Z");
    let ran = settled(handle, "hello").await;
    assert_eq!(runs(&ran)[2], ("08:05:01", RunState::Done));
    let jobs: Vec<_> = ran.runs.iter().map(|run| run.job).collect();
    assert_eq!(jobs.len(), 3);
    assert!(jobs[0] < jobs[1] && jobs[1] < jobs[2], "{jobs:?}");
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn the_folders_of_schedules_and_jobs_belong_only_to_the_daemon() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    for folder in ["schedules", "jobs"] {
        let folder = desk.state.path().join(folder);
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    ask(handle, adding("hello", "1 hour", &[])).await.unwrap();
    desk.clock.set("2026-12-29T11:00:00Z");
    let job = settled(handle, "hello").await.runs[0].job.unwrap();
    finished(handle.attach(job).await.unwrap()).await;
    for folder in ["schedules", "jobs", "jobs/1"] {
        assert_eq!(mode(&desk.state.path().join(folder)), 0o700, "{folder}");
    }
}
