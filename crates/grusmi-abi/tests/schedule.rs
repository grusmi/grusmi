use std::collections::BTreeMap;

use grusmi_abi::JobId;
use grusmi_abi::control::{Call, Request};
use grusmi_abi::schedule::{RunState, ScheduleRow, ScheduleRun};
use serde_json::json;

fn run(state: RunState) -> ScheduleRun {
    ScheduleRun {
        due_ms: 1_000,
        due: "2026-12-29T06:00:00-05:00".to_owned(),
        state,
        job: Some(JobId(1)),
        reason: None,
    }
}

fn row(states: &[RunState]) -> ScheduleRow {
    ScheduleRow {
        name: "rain".to_owned(),
        runs: states.iter().copied().map(run).collect(),
        ..ScheduleRow::default()
    }
}

#[test]
fn every_schedule_call_travels_with_the_identity_of_the_operator() {
    let name = "rain".to_owned();
    let calls = [
        Call::ScheduleAdd {
            program: "rain-alert".to_owned(),
            every: "day 06:00".to_owned(),
            name: Some(name.clone()),
            zone: Some("America/Lima".to_owned()),
            arguments: BTreeMap::from([("city".to_owned(), "lima".to_owned())]),
        },
        Call::Schedules,
        Call::SchedulePause { name: name.clone() },
        Call::ScheduleResume { name: name.clone() },
        Call::ScheduleRemove { name },
    ];
    for call in calls {
        assert!(call.needs_identity(), "{call:?}");
        let request = Request { id: 7, call };
        assert_eq!(Request::parse(&request.to_line()), Ok(request));
    }
}

#[test]
fn only_what_and_when_are_needed_to_add_a_schedule() {
    let line = r#"{"jsonrpc":"2.0","id":1,"method":"schedule_add","params":{"program":"p","every":"1 hour"}}"#;
    assert_eq!(
        Request::parse(line).unwrap().call,
        Call::ScheduleAdd {
            program: "p".to_owned(),
            every: "1 hour".to_owned(),
            name: None,
            zone: None,
            arguments: BTreeMap::new(),
        }
    );
}

#[test]
fn the_last_failure_is_the_one_of_the_last_run_that_was_not_skipped() {
    let failed = |states: &[RunState]| row(states).last_failure().is_some();
    assert!(!failed(&[]));
    assert!(failed(&[RunState::Failed]));
    assert!(failed(&[RunState::Done, RunState::Lost]));
    assert!(failed(&[RunState::Failed, RunState::Skipped]));
    assert!(!failed(&[RunState::Failed, RunState::Done]));
    assert!(!failed(&[RunState::Failed, RunState::Running]));
    assert!(!failed(&[RunState::Killed]));
    assert!(!failed(&[RunState::Skipped]));
}

#[test]
fn the_state_of_a_run_is_written_as_it_is_shown() {
    for state in [
        RunState::Starting,
        RunState::Running,
        RunState::Done,
        RunState::Failed,
        RunState::Killed,
        RunState::Lost,
        RunState::Skipped,
    ] {
        assert_eq!(json!(state), json!(state.label()));
    }
}
