mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::control::{
    Call, INVALID_INPUT, Installed, JobStatus, NOT_FOUND, ProgramRow, ProgramState, REJECTED,
    RpcError,
};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::schedule::{Pausing, RunState, ScheduleAdded, ScheduleRow, ScheduleRun};
use grusmi_runtime::Cores;
use grusmid::{Handle, OwnerRecord, Started, start};
use jiff::tz::{TimeZone, offset};
use serde_json::{Value, json};
use support::{
    FakeClock, crash, exit, finished, install_program, operator, options, scripted, wait_until,
    wal, with_file,
};
use tempfile::TempDir;

const HELLO: &str = "Program hello\n\nTell the operator \"hi\"\nReturn \"hi\"\n";
const HELLO_AGAIN: &str = "Program hello\n\nTell the operator \"again\"\nReturn \"again\"\n";
const HELD: &str = "Program held\n\nAsk the operator \"Go on?\", into answer\nReturn answer\n";
const CITY: &str = "Program rain\nInput city: a city\n\nTell the operator {city}\nReturn city\n";
const CITY_NUMBER: &str = "Program rain\nInput city: a city, as an integer from 1 to 9\n\nTell the operator {city}\nReturn city\n";
const CITY_AND_DAY: &str = "Program rain\nInput city: a city\nInput day: a day\n\nTell the operator {city}\nTell the operator {day}\nReturn city\n";
const CITY_GONE: &str = "Program rain\n\nTell the operator \"dry\"\nReturn \"dry\"\n";
const BROKEN: &str = "Program broken\n\nRead inbox/none.txt, into text\nReturn text\n";
const SECRET: &str = "the-secret-city";
const PUBLIC_NOTE: &str = "Program rain\nInput city (public): a city\n\nDescribe the sky of {city}, into note\nReturn note\n";
const PUBLIC_CORE: &str = "[[nodes]]\nname = \"ollama-small\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"m\"\n[nodes.core]\n";

struct Desk {
    state: TempDir,
    clock: Arc<FakeClock>,
}

impl Desk {
    fn at(now: &str) -> Desk {
        Desk::with(FakeClock::at(now))
    }

    fn with(clock: FakeClock) -> Desk {
        Desk {
            state: TempDir::new().unwrap(),
            clock: Arc::new(clock),
        }
    }

    async fn start(&self) -> Started {
        let mut options = support::with_files(&self.state, "");
        options.clock = self.clock.clone();
        start(options, Cores::new()).await.unwrap()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.state.path().join("schedules").join(name)
    }

    fn edit(&self, name: &str, change: impl FnOnce(&mut Value)) {
        let path = self.file(name);
        let mut value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        change(&mut value);
        fs::write(path, value.to_string()).unwrap();
    }

    fn jobs(&self) -> usize {
        fs::read_dir(self.state.path().join("jobs")).map_or(0, Iterator::count)
    }
}

fn adding(program: &str, every: &str) -> Call {
    Call::ScheduleAdd {
        program: program.to_owned(),
        every: every.to_owned(),
        name: None,
        zone: None,
        arguments: BTreeMap::new(),
    }
}

fn adding_city(city: &str) -> Call {
    Call::ScheduleAdd {
        program: "rain".to_owned(),
        every: "day 06:00".to_owned(),
        name: None,
        zone: None,
        arguments: BTreeMap::from([("city".to_owned(), city.to_owned())]),
    }
}

async fn ask(handle: &Handle, call: Call) -> Result<Value, RpcError> {
    handle.registry(operator(), call).await
}

async fn add(handle: &Handle, call: Call) -> ScheduleAdded {
    serde_json::from_value(ask(handle, call).await.unwrap()).unwrap()
}

async fn refused(handle: &Handle, call: Call) -> RpcError {
    ask(handle, call).await.unwrap_err()
}

async fn rows(handle: &Handle) -> Vec<ScheduleRow> {
    ask(handle, Call::Schedules).await.unwrap();
    serde_json::from_value(ask(handle, Call::Schedules).await.unwrap()).unwrap()
}

async fn row(handle: &Handle, name: &str) -> ScheduleRow {
    let rows = rows(handle).await;
    rows.into_iter().find(|row| row.name == name).unwrap()
}

async fn settled_row(handle: &Handle, name: &str) -> ScheduleRow {
    for _ in 0..500 {
        let row = row(handle, name).await;
        if !row.runs.iter().any(|run| run.state.is_open()) {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the run did not end: {:?}", row(handle, name).await);
}

fn states(row: &ScheduleRow) -> Vec<RunState> {
    row.runs.iter().map(|run| run.state).collect()
}

fn reason(run: &ScheduleRun) -> &str {
    run.reason.as_deref().unwrap_or_default()
}

async fn asks(handle: &Handle) {
    wait_until(handle, |ps| {
        ps.jobs.iter().any(|row| row.question.is_some())
    })
    .await;
}

async fn answer(handle: &Handle, job: JobId) {
    asks(handle).await;
    let reply = Call::Reply {
        job,
        text: "yes".to_owned(),
        question: None,
        pid: None,
        public: true,
    };
    handle.call(reply).await.unwrap();
    let summary = finished(handle.attach(job).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
}

#[tokio::test]
async fn a_new_schedule_says_when_it_runs_and_hides_its_values() {
    let lima = TimeZone::fixed(offset(-5));
    let desk = Desk::with(FakeClock::in_zone("2026-12-29T12:00:00Z", Ok(lima)));
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, CITY).await;
    let Call::ScheduleAdd {
        program,
        every,
        arguments,
        ..
    } = adding_city(SECRET)
    else {
        unreachable!()
    };
    let call = Call::ScheduleAdd {
        program,
        every,
        name: Some("morning".to_owned()),
        zone: Some("utc".to_owned()),
        arguments,
    };
    let answer = ask(handle, call).await.unwrap();
    assert!(!answer.to_string().contains(SECRET), "{answer}");
    let added: ScheduleAdded = serde_json::from_value(answer).unwrap();
    assert!(added.notes.is_empty());
    assert_eq!(
        added.schedule,
        ScheduleRow {
            name: "morning".to_owned(),
            program: "rain".to_owned(),
            every: "day 06:00".to_owned(),
            zone: "UTC".to_owned(),
            inputs: vec!["city".to_owned()],
            paused: None,
            next_ms: Some(1_798_610_400_000),
            next: Some("2026-12-30T06:00:00+00:00".to_owned()),
            runs: Vec::new(),
        }
    );
    assert_eq!(rows(handle).await, [added.schedule]);
    let listed = ask(handle, Call::Schedules).await.unwrap();
    assert!(!listed.to_string().contains(SECRET), "{listed}");
}

#[tokio::test]
async fn an_instant_is_written_without_fractions_of_a_second() {
    let desk = Desk::at("2026-12-29T12:00:03.456Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELLO).await;
    let added = add(&daemon.handle, adding("hello", "1 minute")).await;
    assert_eq!(
        added.schedule.next.as_deref(),
        Some("2026-12-29T12:01:03+00:00")
    );
}

#[tokio::test]
async fn the_zone_of_the_machine_is_saved_by_name() {
    let desk = Desk::at("2026-12-29T12:00:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELLO).await;
    let added = add(&daemon.handle, adding("hello", "month 31 06:00")).await;
    assert_eq!(added.schedule.name, "hello");
    assert_eq!(added.schedule.zone, "UTC");
    assert_eq!(
        added.notes,
        ["it does not run in the months without a day 31"]
    );
}

#[tokio::test]
async fn a_machine_whose_zone_has_no_name_needs_one() {
    for zone in [
        Ok(TimeZone::fixed(offset(-5))),
        Ok(TimeZone::unknown()),
        Err("no /etc/localtime".to_owned()),
    ] {
        let desk = Desk::with(FakeClock::in_zone("2026-12-29T12:00:00Z", zone));
        let daemon = desk.start().await;
        install_program(&daemon.handle, HELLO).await;
        let error = refused(&daemon.handle, adding("hello", "1 hour")).await;
        assert_eq!(error.code, INVALID_INPUT);
        assert!(error.message.contains("--zone"), "{}", error.message);
    }
}

#[tokio::test]
async fn what_cannot_run_is_refused_when_it_is_created() {
    let desk = Desk::at("2026-12-29T12:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    install_program(handle, CITY_NUMBER).await;
    add(handle, adding("hello", "1 hour")).await;
    let named = |name: &str, zone: Option<&str>| Call::ScheduleAdd {
        program: "hello".to_owned(),
        every: "1 hour".to_owned(),
        name: Some(name.to_owned()),
        zone: zone.map(str::to_owned),
        arguments: BTreeMap::new(),
    };
    for (call, code, says) in [
        (adding("hello", "30 seconds"), INVALID_INPUT, "30 seconds"),
        (adding("nothing", "1 hour"), NOT_FOUND, "nothing"),
        (adding("rain", "1 hour"), INVALID_INPUT, "city"),
        (adding_city("lima"), INVALID_INPUT, "city"),
        (adding("hello", "1 hour"), INVALID_INPUT, "--name"),
        (named("../out", None), INVALID_INPUT, "../out"),
        (named("Other", None), INVALID_INPUT, "Other"),
        (
            named("other", Some("Mars/Base")),
            INVALID_INPUT,
            "Mars/Base",
        ),
    ] {
        let error = refused(handle, call).await;
        assert_eq!(error.code, code, "{}", error.message);
        assert!(error.message.contains(says), "{}", error.message);
    }
    assert_eq!(rows(handle).await.len(), 1);
}

#[tokio::test]
async fn a_program_runs_at_its_time_and_not_before() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, CITY).await;
    add(handle, adding_city(SECRET)).await;

    desk.clock.set("2026-12-29T05:59:59.999Z");
    assert!(row(handle, "rain").await.runs.is_empty());

    desk.clock.set("2026-12-29T06:00:00Z");
    let row = settled_row(handle, "rain").await;
    assert_eq!(
        row.runs,
        [ScheduleRun {
            due_ms: 1_798_524_000_000,
            due: "2026-12-29T06:00:00+00:00".to_owned(),
            state: RunState::Done,
            job: Some(JobId(1)),
            reason: None,
        }]
    );
    assert_eq!(row.next.as_deref(), Some("2026-12-30T06:00:00+00:00"));
    let summary = finished(handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.output.as_deref(), Some(SECRET));
    let owner = OwnerRecord::read(&desk.state.path().join("jobs/1")).unwrap();
    assert_eq!(owner.client, operator());
    assert!(owner.public.is_empty());
}

#[tokio::test]
async fn the_daemon_looks_at_the_clock_again_within_thirty_seconds() {
    let desk = Desk::at("2026-12-29T05:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    assert!(desk.clock.waits().is_empty());
    install_program(handle, HELLO).await;
    add(handle, adding("hello", "day 06:00")).await;
    rows(handle).await;
    desk.clock.set("2026-12-29T05:59:50Z");
    rows(handle).await;
    let waits = desk.clock.waits();
    assert_eq!(waits.iter().max(), Some(&Duration::from_secs(30)));
    assert_eq!(waits.last(), Some(&Duration::from_secs(10)));
}

#[tokio::test]
async fn a_run_is_skipped_while_the_previous_one_is_alive() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELD).await;
    add(handle, adding("held", "1 hour")).await;
    desk.clock.set("2026-12-29T11:00:00Z");
    asks(handle).await;
    let inbox = ask(handle, Call::Inbox).await.unwrap();
    let inbox: Vec<InboxItem> = serde_json::from_value(inbox).unwrap();
    assert!(matches!(
        &inbox[..],
        [InboxItem::Question { job: JobId(1), title, .. }] if title == "held"
    ));

    desk.clock.set("2026-12-29T12:00:00Z");
    let busy = row(handle, "held").await;
    assert_eq!(states(&busy), [RunState::Running, RunState::Skipped]);
    assert!(reason(&busy.runs[1]).contains("job 1"), "{busy:?}");
    assert_eq!(busy.runs[1].job, None);

    answer(handle, JobId(1)).await;
    desk.clock.set("2026-12-29T13:00:00Z");
    asks(handle).await;
    let row = row(handle, "held").await;
    assert_eq!(
        states(&row),
        [RunState::Done, RunState::Skipped, RunState::Running]
    );
    assert_eq!(row.runs[2].job, Some(JobId(2)));
}

#[tokio::test]
async fn a_run_that_stays_alive_is_not_forgotten() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELD).await;
    add(handle, adding("held", "1 minute")).await;
    for minute in 1..=30 {
        desk.clock.set(&format!("2026-12-29T10:{minute:02}:00Z"));
        rows(handle).await;
    }
    let row = row(handle, "held").await;
    assert_eq!(row.runs.len(), 20);
    assert_eq!(row.runs[0].job, Some(JobId(1)));
    assert_eq!(row.runs[0].state, RunState::Running);
    assert_eq!(desk.jobs(), 1);
}

#[tokio::test]
async fn only_the_last_twenty_runs_are_kept() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    add(handle, adding("hello", "1 minute")).await;
    for minute in 1..=22 {
        desk.clock.set(&format!("2026-12-29T10:{minute:02}:00Z"));
        settled_row(handle, "hello").await;
    }
    let row = row(handle, "hello").await;
    assert_eq!(states(&row), [RunState::Done; 20]);
    assert_eq!(row.runs[0].job, Some(JobId(3)));
    assert_eq!(row.runs[19].job, Some(JobId(22)));
}

#[tokio::test]
async fn what_passed_while_the_machine_slept_is_not_recovered() {
    let desk = Desk::at("2026-12-29T10:07:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    add(handle, adding("hello", "15 minutes")).await;
    desk.clock.set("2026-12-29T13:00:00Z");
    let row = row(handle, "hello").await;
    assert_eq!(states(&row), [RunState::Skipped]);
    assert_eq!(row.runs[0].due, "2026-12-29T10:22:00+00:00");
    assert!(
        reason(&row.runs[0]).contains("2026-12-29T13:00:00+00:00"),
        "{row:?}"
    );
    assert_eq!(row.next.as_deref(), Some("2026-12-29T13:07:00+00:00"));
    assert_eq!(desk.jobs(), 0);
}

#[tokio::test]
async fn what_passed_while_the_daemon_was_stopped_is_not_recovered() {
    let desk = Desk::at("2026-12-29T05:00:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELLO).await;
    let added = add(&daemon.handle, adding("hello", "day 06:00")).await;
    crash(daemon).await;

    let daemon = desk.start().await;
    assert_eq!(rows(&daemon.handle).await, [added.schedule]);
    crash(daemon).await;

    desk.clock.set("2026-12-29T06:00:01Z");
    let daemon = desk.start().await;
    let row = row(&daemon.handle, "hello").await;
    assert_eq!(states(&row), [RunState::Skipped]);
    assert_eq!(row.next.as_deref(), Some("2026-12-30T06:00:00+00:00"));
    assert_eq!(desk.jobs(), 0);
}

#[tokio::test]
async fn a_clock_set_back_does_not_repeat_a_run() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    add(handle, adding("hello", "day 06:00")).await;
    desk.clock.set("2026-12-29T06:00:00Z");
    settled_row(handle, "hello").await;
    for now in ["2026-12-29T05:00:00Z", "2026-12-29T06:00:00Z"] {
        desk.clock.set(now);
        assert_eq!(states(&row(handle, "hello").await), [RunState::Done]);
    }
    let name = || "hello".to_owned();
    ask(handle, Call::SchedulePause { name: name() })
        .await
        .unwrap();
    desk.clock.set("2026-12-29T05:00:00Z");
    ask(handle, Call::ScheduleResume { name: name() })
        .await
        .unwrap();
    assert_eq!(
        row(handle, "hello").await.next.as_deref(),
        Some("2026-12-30T06:00:00+00:00")
    );
}

#[tokio::test]
async fn two_schedules_of_one_program_run_at_the_same_instant() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, CITY).await;
    for (name, city) in [("north", "piura"), ("south", "tacna")] {
        let call = Call::ScheduleAdd {
            program: "rain".to_owned(),
            every: "day 06:00".to_owned(),
            name: Some(name.to_owned()),
            zone: None,
            arguments: BTreeMap::from([("city".to_owned(), city.to_owned())]),
        };
        add(handle, call).await;
    }
    desk.clock.set("2026-12-29T06:00:00Z");
    for (name, job, city) in [("north", 1, "piura"), ("south", 2, "tacna")] {
        let row = settled_row(handle, name).await;
        assert_eq!(states(&row), [RunState::Done]);
        assert_eq!(row.runs[0].job, Some(JobId(job)));
        let summary = finished(handle.attach(JobId(job)).await.unwrap()).await;
        assert_eq!(summary.output.as_deref(), Some(city));
    }
}

#[tokio::test]
async fn nothing_is_launched_when_the_instant_cannot_be_saved() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    add(handle, adding("hello", "day 06:00")).await;
    let obstacle = desk.file("hello.json.new");
    fs::create_dir(&obstacle).unwrap();
    desk.clock.set("2026-12-29T06:00:00Z");
    let failed = row(handle, "hello").await;
    assert_eq!(states(&failed), [RunState::Failed]);
    assert_eq!(failed.runs[0].job, None);
    assert!(
        reason(&failed.runs[0]).contains("cannot write"),
        "{failed:?}"
    );
    assert!(failed.last_failure().is_some());
    assert_eq!(desk.jobs(), 0);

    fs::remove_dir(&obstacle).unwrap();
    desk.clock.set("2026-12-30T06:00:00Z");
    let row = settled_row(handle, "hello").await;
    assert_eq!(states(&row), [RunState::Failed, RunState::Done]);
}

#[tokio::test]
async fn a_stop_between_saving_and_launching_skips_the_run() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELLO).await;
    add(&daemon.handle, adding("hello", "day 06:00")).await;
    crash(daemon).await;
    desk.edit("hello.json", |schedule| {
        schedule["next_ms"] = json!(1_798_610_400_000_i64);
        schedule["runs"] = json!([{ "due_ms": 1_798_524_000_000_i64, "state": "starting" }]);
    });
    desk.clock.set("2026-12-29T06:00:01Z");
    let daemon = desk.start().await;
    let row = row(&daemon.handle, "hello").await;
    assert_eq!(states(&row), [RunState::Skipped]);
    assert!(reason(&row.runs[0]).contains("stopped"), "{row:?}");
    assert_eq!(desk.jobs(), 0);
}

#[tokio::test]
async fn a_stop_right_after_launching_finds_its_job_again() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELLO).await;
    add(&daemon.handle, adding("hello", "day 06:00")).await;
    desk.clock.set("2026-12-29T06:00:00Z");
    settled_row(&daemon.handle, "hello").await;
    crash(daemon).await;
    desk.edit("hello.json", |schedule| {
        schedule["runs"][0]["state"] = json!("starting");
        schedule["runs"][0]["job"] = Value::Null;
    });
    let daemon = desk.start().await;
    let row = row(&daemon.handle, "hello").await;
    assert_eq!(states(&row), [RunState::Done]);
    assert_eq!(row.runs[0].job, Some(JobId(1)));
    assert_eq!(desk.jobs(), 1);
}

#[tokio::test]
async fn a_stop_while_launching_never_launches_twice() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let digest = install_program(&daemon.handle, HELLO).await.digest;
    add(&daemon.handle, adding("hello", "day 06:00")).await;
    crash(daemon).await;
    let mut id = String::new();
    desk.edit("hello.json", |schedule| {
        schedule["id"].as_str().unwrap().clone_into(&mut id);
        schedule["next_ms"] = json!(1_798_610_400_000_i64);
        schedule["runs"] = json!([{ "due_ms": 1_798_524_000_000_i64, "state": "starting" }]);
    });
    let job = desk.state.path().join("jobs/1");
    fs::create_dir_all(&job).unwrap();
    OwnerRecord {
        confidential: Vec::new(),
        client: operator(),
        request_id: format!("schedule/hello/{id}/1798524000000"),
        program: "hello".to_owned(),
        digest,
        arguments: BTreeMap::new(),
        public: Vec::new(),
    }
    .write(&job)
    .unwrap();
    desk.clock.set("2026-12-29T06:00:01Z");
    let daemon = desk.start().await;
    let row = row(&daemon.handle, "hello").await;
    assert_eq!(states(&row), [RunState::Lost]);
    assert_eq!(row.runs[0].job, Some(JobId(1)));
    assert_eq!(desk.jobs(), 1);
}

#[tokio::test]
async fn a_run_goes_on_after_a_restart_and_its_end_is_recorded() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELD).await;
    add(&daemon.handle, adding("held", "1 hour")).await;
    desk.clock.set("2026-12-29T11:00:00Z");
    asks(&daemon.handle).await;
    crash(daemon).await;

    let daemon = desk.start().await;
    let handle = &daemon.handle;
    assert_eq!(states(&row(handle, "held").await), [RunState::Running]);
    answer(handle, JobId(1)).await;
    assert_eq!(states(&row(handle, "held").await), [RunState::Done]);
    crash(daemon).await;
    let daemon = desk.start().await;
    assert_eq!(states(&row(&daemon.handle, "held").await), [RunState::Done]);
}

#[tokio::test]
async fn a_run_whose_job_is_unknown_is_lost() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELLO).await;
    add(&daemon.handle, adding("hello", "1 hour")).await;
    crash(daemon).await;
    desk.edit("hello.json", |schedule| {
        schedule["runs"] =
            json!([{ "due_ms": 1_798_524_000_000_i64, "state": "running", "job": 9 }]);
    });
    let daemon = desk.start().await;
    let row = row(&daemon.handle, "hello").await;
    assert_eq!(states(&row), [RunState::Lost]);
    assert!(row.last_failure().is_some());
}

#[tokio::test]
async fn a_failed_run_and_a_killed_one_are_told_apart() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, BROKEN).await;
    install_program(handle, HELD).await;
    add(handle, adding("broken", "1 hour")).await;
    add(handle, adding("held", "1 hour")).await;
    desk.clock.set("2026-12-29T11:00:00Z");
    let broken = settled_row(handle, "broken").await;
    assert_eq!(states(&broken), [RunState::Failed]);
    assert!(broken.last_failure().is_some());
    asks(handle).await;
    let job = row(handle, "held").await.runs[0].job.unwrap();
    handle.call(Call::Kill { job }).await.unwrap();
    let held = settled_row(handle, "held").await;
    assert_eq!(states(&held), [RunState::Killed]);
    assert!(held.last_failure().is_none());
}

#[tokio::test]
async fn the_approved_version_is_the_one_that_runs() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    add(handle, adding("hello", "1 hour")).await;
    let newer = install_program(handle, HELLO_AGAIN).await;
    desk.clock.set("2026-12-29T11:00:00Z");
    settled_row(handle, "hello").await;
    let summary = finished(handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.output.as_deref(), Some("again"));
    let owner = OwnerRecord::read(&desk.state.path().join("jobs/1")).unwrap();
    assert_eq!(owner.digest, newer.digest);

    let staged = Call::ProgramInstall {
        source: HELLO.to_owned(),
        approve: None,
        parts: BTreeMap::new(),
    };
    ask(handle, staged).await.unwrap();
    desk.clock.set("2026-12-29T12:00:00Z");
    settled_row(handle, "hello").await;
    let summary = finished(handle.attach(JobId(2)).await.unwrap()).await;
    assert_eq!(summary.output.as_deref(), Some("again"));
}

#[tokio::test]
async fn inputs_that_no_longer_fit_pause_the_schedule_without_showing_them() {
    for (source, says) in [
        (CITY_NUMBER, "`city`"),
        (CITY_AND_DAY, "`day`"),
        (CITY_GONE, "`city`"),
    ] {
        let desk = Desk::at("2026-12-29T05:59:00Z");
        let daemon = desk.start().await;
        let handle = &daemon.handle;
        install_program(handle, CITY).await;
        add(handle, adding_city(SECRET)).await;
        install_program(handle, source).await;
        let paused = row(handle, "rain").await;
        let why = paused.paused.clone().unwrap();
        assert!(why.contains(says), "{why}");
        assert!(!why.contains(SECRET), "{why}");
        assert_eq!((paused.next_ms, &paused.next), (None, &None));

        desk.clock.set("2026-12-29T06:00:00Z");
        assert!(row(handle, "rain").await.runs.is_empty());
        let resume = || Call::ScheduleResume {
            name: "rain".to_owned(),
        };
        let error = refused(handle, resume()).await;
        assert_eq!(error.code, REJECTED);
        assert!(!error.message.contains(SECRET), "{}", error.message);

        install_program(handle, CITY).await;
        assert!(row(handle, "rain").await.paused.is_some());
        ask(handle, resume()).await.unwrap();
        let row = row(handle, "rain").await;
        assert_eq!(row.paused, None);
        assert_eq!(row.next.as_deref(), Some("2026-12-30T06:00:00+00:00"));
        assert_eq!(desk.jobs(), 0);
    }
}

#[tokio::test]
async fn a_public_core_runs_a_schedule_only_with_inputs_the_program_marks_public() {
    let unmarked = PUBLIC_NOTE.replace(" (public)", "");
    for (source, ended, asked) in [
        (PUBLIC_NOTE, RunState::Done, 1),
        (unmarked.as_str(), RunState::Failed, 0),
    ] {
        let desk = Desk::at("2026-12-29T00:00:00Z");
        let (cores, script) = scripted(vec![("Describe the sky", vec![exit(0, "clear")])]);
        let mut options = with_file(&desk.state, PUBLIC_CORE);
        options.clock = desk.clock.clone();
        let daemon = start(options, cores).await.unwrap();
        let handle = &daemon.handle;
        install_program(handle, source).await;
        add(handle, adding_city(SECRET)).await;

        desk.clock.set("2026-12-29T06:00:00Z");
        let ran = settled_row(handle, "rain").await;
        assert_eq!(states(&ran), [ended], "{source}");
        assert_eq!(script.calls(), asked, "{source}");
        assert_eq!(ran.inputs, ["city"]);
        let listed = ask(handle, Call::Schedules).await.unwrap();
        assert!(!listed.to_string().contains(SECRET), "{listed}");
    }
}

const MADE_PUBLIC: &str = "`rain` now makes the saved input `city` public, and it was confidential when this schedule was saved; resuming the schedule makes that value public";

fn made_public() -> String {
    CITY.replace("city:", "city (public):")
}

fn resuming() -> Call {
    Call::ScheduleResume {
        name: "rain".to_owned(),
    }
}

#[tokio::test]
async fn an_input_that_becomes_public_pauses_its_schedule_until_an_operator_accepts_it() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, CITY).await;
    add(handle, adding_city(SECRET)).await;
    install_program(handle, &made_public()).await;
    assert_eq!(
        row(handle, "rain").await.paused.as_deref(),
        Some(MADE_PUBLIC)
    );
    desk.clock.set("2026-12-29T06:00:00Z");
    assert!(row(handle, "rain").await.runs.is_empty());
    assert_eq!(desk.jobs(), 0);

    ask(handle, resuming()).await.unwrap();
    assert_eq!(row(handle, "rain").await.paused, None);
    let newer = made_public().replace("Return", "Tell the operator \"bye\"\nReturn");
    install_program(handle, &newer).await;
    assert_eq!(row(handle, "rain").await.paused, None);
    crash(daemon).await;
    let daemon = desk.start().await;
    assert_eq!(row(&daemon.handle, "rain").await.paused, None);
    desk.clock.set("2026-12-30T06:00:00Z");
    let ran = settled_row(&daemon.handle, "rain").await;
    assert_eq!(states(&ran), [RunState::Done]);
}

#[tokio::test]
async fn a_schedule_paused_for_another_cause_is_not_resumed_without_saying_it() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, CITY).await;
    add(handle, adding_city(SECRET)).await;
    let name = "rain".to_owned();
    ask(handle, Call::SchedulePause { name }).await.unwrap();
    install_program(handle, &made_public()).await;

    let error = refused(handle, resuming()).await;
    assert_eq!(error.code, REJECTED);
    assert_eq!(
        error.message,
        format!("schedule `rain` is still paused: {MADE_PUBLIC}. To accept it, resume it again")
    );
    assert_eq!(
        row(handle, "rain").await.paused.as_deref(),
        Some(MADE_PUBLIC)
    );
    ask(handle, resuming()).await.unwrap();
    assert_eq!(row(handle, "rain").await.paused, None);
}

#[tokio::test]
async fn an_input_that_was_public_when_it_was_saved_pauses_nothing() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    for source in [made_public(), CITY.to_owned(), made_public()] {
        install_program(handle, &source).await;
        if rows(handle).await.is_empty() {
            add(handle, adding_city("Lima")).await;
        }
        assert_eq!(row(handle, "rain").await.paused, None, "{source}");
    }
}

#[tokio::test]
async fn a_schedule_saved_without_saying_what_was_public_is_paused_once() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, &made_public()).await;
    add(&daemon.handle, adding_city("Lima")).await;
    crash(daemon).await;
    desk.edit("rain.json", |saved| {
        saved.as_object_mut().unwrap().remove("public");
    });
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    let paused = row(handle, "rain").await.paused;
    assert_eq!(paused.as_deref(), Some(MADE_PUBLIC));
    ask(handle, resuming()).await.unwrap();
    assert_eq!(row(handle, "rain").await.paused, None);
}

#[tokio::test]
async fn a_revoked_or_removed_program_pauses_its_schedules() {
    for revokes in [true, false] {
        let desk = Desk::at("2026-12-29T05:59:00Z");
        let daemon = desk.start().await;
        let handle = &daemon.handle;
        let digest = install_program(handle, HELLO).await.digest;
        install_program(handle, HELD).await;
        add(handle, adding("hello", "day 06:00")).await;
        add(handle, adding("held", "day 07:00")).await;
        let (call, says) = if revokes {
            (Call::Revoke { digest }, "revoked")
        } else {
            let name = "hello".to_owned();
            (Call::ProgramRemove { name }, "not installed")
        };
        ask(handle, call).await.unwrap();
        let why = row(handle, "hello").await.paused.unwrap();
        assert!(why.contains(says), "{why}");
        assert_eq!(row(handle, "held").await.paused, None);
        desk.clock.set("2026-12-29T06:00:00Z");
        assert!(row(handle, "hello").await.runs.is_empty());
        crash(daemon).await;
        let daemon = desk.start().await;
        assert_eq!(row(&daemon.handle, "hello").await.paused, Some(why));
    }
}

#[tokio::test]
async fn a_program_that_changed_while_the_daemon_was_stopped_pauses_its_schedule() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELLO).await;
    add(&daemon.handle, adding("hello", "day 06:00")).await;
    crash(daemon).await;
    fs::remove_file(desk.state.path().join("programs/hello.json")).unwrap();
    let daemon = desk.start().await;
    assert!(row(&daemon.handle, "hello").await.paused.is_some());
}

#[tokio::test]
async fn an_operator_pauses_resumes_and_removes_a_schedule() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, HELLO).await;
    add(handle, adding("hello", "1 hour")).await;
    let name = || "hello".to_owned();
    ask(handle, Call::SchedulePause { name: name() })
        .await
        .unwrap();
    assert!(row(handle, "hello").await.paused.is_some());
    desk.clock.set("2026-12-29T12:30:00Z");
    assert!(row(handle, "hello").await.runs.is_empty());
    ask(handle, Call::ScheduleResume { name: name() })
        .await
        .unwrap();
    let resumed = row(handle, "hello").await;
    assert_eq!(resumed.paused, None);
    assert_eq!(resumed.next.as_deref(), Some("2026-12-29T13:00:00+00:00"));
    assert!(resumed.runs.is_empty());

    ask(handle, Call::ScheduleRemove { name: name() })
        .await
        .unwrap();
    assert!(rows(handle).await.is_empty());
    assert!(!desk.file("hello.json").exists());
    desk.clock.set("2026-12-29T13:00:00Z");
    rows(handle).await;
    assert_eq!(desk.jobs(), 0);
    for call in [
        Call::SchedulePause { name: name() },
        Call::ScheduleResume { name: name() },
        Call::ScheduleRemove { name: name() },
    ] {
        assert_eq!(refused(handle, call).await.code, NOT_FOUND);
    }
}

#[tokio::test]
async fn a_schedule_that_cannot_be_read_is_shown_and_can_be_removed() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = desk.start().await;
    install_program(&daemon.handle, HELLO).await;
    add(&daemon.handle, adding("hello", "1 hour")).await;
    crash(daemon).await;
    fs::write(desk.file("hello.json"), "{").unwrap();
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    assert!(daemon.warnings.iter().any(|it| it.contains("hello.json")));
    assert!(row(handle, "hello").await.paused.is_some());
    let error = refused(handle, adding("hello", "1 hour")).await;
    assert_eq!(error.code, INVALID_INPUT);
    let name = "hello".to_owned();
    ask(handle, Call::ScheduleRemove { name }).await.unwrap();
    add(handle, adding("hello", "1 hour")).await;
}

#[tokio::test]
async fn a_daemon_without_schedules_never_waits_for_the_clock() {
    let desk = Desk::at("2026-12-29T10:00:00Z");
    let daemon = start(
        grusmid::DaemonOptions {
            clock: desk.clock.clone(),
            ..options(desk.state.path())
        },
        Cores::new(),
    )
    .await
    .unwrap();
    rows(&daemon.handle).await;
    assert!(desk.clock.waits().is_empty());
    crash(daemon).await;
    assert!(!wal(&desk.state).is_empty());
}

async fn installing(handle: &Handle, source: &str, approve: Option<String>) -> Installed {
    let source = source.to_owned();
    let call = Call::ProgramInstall {
        source,
        approve,
        parts: BTreeMap::new(),
    };
    serde_json::from_value(ask(handle, call).await.unwrap()).unwrap()
}

async fn checking(handle: &Handle, source: &str) -> Installed {
    let source = source.to_owned();
    serde_json::from_value(
        ask(
            handle,
            Call::ProgramCheck {
                source,
                parts: BTreeMap::new(),
            },
        )
        .await
        .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn an_update_says_which_schedules_it_will_pause_before_it_is_approved() {
    let made_public = made_public();
    for source in [
        made_public.as_str(),
        CITY_NUMBER,
        CITY_AND_DAY,
        CITY_GONE,
        PUBLIC_NOTE,
    ] {
        let desk = Desk::at("2026-12-29T05:59:00Z");
        let daemon = desk.start().await;
        let handle = &daemon.handle;
        install_program(handle, CITY).await;
        install_program(handle, HELLO).await;
        add(handle, adding_city(SECRET)).await;
        add(handle, adding("hello", "day 06:00")).await;

        let checked = checking(handle, source).await;
        let staged = installing(handle, source, None).await;
        let listed: Vec<ProgramRow> =
            serde_json::from_value(handle.call(Call::Programs).await.unwrap()).unwrap();
        let waiting: Vec<InboxItem> =
            serde_json::from_value(ask(handle, Call::Inbox).await.unwrap()).unwrap();
        assert_eq!(row(handle, "rain").await.paused, None, "{source}");
        let done = installing(handle, source, Some(staged.digest)).await;

        let reason = row(handle, "rain").await.paused.unwrap();
        assert!(!reason.contains(SECRET), "{reason}");
        let expected = [Pausing {
            schedule: "rain".to_owned(),
            reason,
        }];
        assert_eq!(checked.pauses, expected, "{source}");
        assert_eq!(staged.pauses, expected, "{source}");
        assert_eq!(done.pauses, expected, "{source}");
        for program in listed {
            let waits = program.state == ProgramState::Pending;
            assert_eq!(!program.pauses.is_empty(), waits, "{program:?}");
        }
        let InboxItem::Install { pauses, .. } = &waiting[0] else {
            panic!("{waiting:?}");
        };
        assert_eq!(*pauses, expected, "{source}");
        assert_eq!(row(handle, "hello").await.paused, None);
        assert!(checking(handle, source).await.pauses.is_empty(), "{source}");
    }
}

#[tokio::test]
async fn an_update_does_not_announce_schedules_that_it_does_not_pause() {
    let desk = Desk::at("2026-12-29T05:59:00Z");
    let daemon = desk.start().await;
    let handle = &daemon.handle;
    install_program(handle, CITY).await;
    add(handle, adding_city(SECRET)).await;
    let newer = CITY.replace("Return", "Tell the operator \"bye\"\nReturn");
    assert!(checking(handle, &newer).await.pauses.is_empty());
    assert_eq!(checking(handle, CITY_GONE).await.pauses.len(), 1);
    let name = "rain".to_owned();
    ask(handle, Call::SchedulePause { name }).await.unwrap();
    assert!(checking(handle, CITY_GONE).await.pauses.is_empty());
}
