#[path = "support/nodes.rs"]
mod nodes;
#[path = "../../grusmi-driver-mcp/tests/support/office.rs"]
mod office;
#[path = "../../grusmi-driver-mcp/tests/support/server.rs"]
mod server;
#[path = "support/signing.rs"]
mod signing;
mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use grusmi_abi::control::{Call, JobStatus};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::schedule::{RunState, ScheduleAdded, ScheduleRow};
use office::say;
use serde_json::{Value, json};
use signing::{ANSWER, Bench, GUIDE, ask};
use support::install_program;

const ENDED: &str = "your session shop ended: sign in again with grusmi session start shop";

async fn scheduled(bench: &Bench, program: &str, every: &str) {
    let call = Call::ScheduleAdd {
        program: program.to_owned(),
        every: every.to_owned(),
        name: None,
        zone: None,
        arguments: BTreeMap::new(),
    };
    let _: ScheduleAdded = ask(bench.handle(), call).await.unwrap();
}

async fn row(bench: &Bench, name: &str) -> ScheduleRow {
    let rows: Vec<ScheduleRow> = ask(bench.handle(), Call::Schedules).await.unwrap();
    rows.into_iter().find(|row| row.name == name).unwrap()
}

async fn until_runs(bench: &Bench, name: &str, count: usize) -> ScheduleRow {
    for _ in 0..500 {
        let row = row(bench, name).await;
        if row.runs.len() >= count && !row.runs.iter().any(|run| run.state.is_open()) {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{:?}", row(bench, name).await);
}

async fn until_renewals(bench: &Bench, count: usize) {
    for _ in 0..500 {
        if bench.office.renewals().len() >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{:?}", bench.office.renewals());
}

async fn notices(bench: &Bench) -> Vec<InboxItem> {
    ask(bench.handle(), Call::Inbox).await.unwrap()
}

#[tokio::test]
async fn a_night_with_an_ended_session_fails_before_it_starts_and_is_told_once() {
    let bench = Bench::ready().await;
    for source in [GUIDE, ANSWER] {
        install_program(bench.handle(), source).await;
    }
    scheduled(&bench, "guide", "day 03:00").await;
    scheduled(&bench, "answer", "day 03:10").await;
    bench.office.revoke();
    bench.clock.set("2027-01-02T03:00:01Z");
    let guide = until_runs(&bench, "guide", 1).await;
    assert_eq!(guide.runs[0].state, RunState::Failed);
    bench.clock.set("2027-01-02T03:10:01Z");
    let answer = until_runs(&bench, "answer", 1).await;
    assert_eq!(answer.runs[0].state, RunState::Failed);
    assert_eq!(answer.runs[0].reason.as_deref(), Some(ENDED));
    assert_eq!(answer.runs[0].job, None);
    assert_eq!(answer.paused, None);
    assert!(bench.server.calls().is_empty());
    let notices = notices(&bench).await;
    let [
        InboxItem::Session {
            id, name, nodes, ..
        },
    ] = notices.as_slice()
    else {
        panic!("{notices:?}");
    };
    assert_eq!((id.as_str(), name.as_str()), ("session-shop", "shop"));
    assert_eq!(nodes, &["tracker"]);
    bench.sign_in().await;
    assert!(self::notices(&bench).await.is_empty());
    bench.clock.set("2027-01-03T03:10:01Z");
    let answer = until_runs(&bench, "answer", 2).await;
    assert_eq!(answer.runs[1].state, RunState::Done, "{answer:?}");
    bench.close().await;
}

#[tokio::test]
async fn the_sessions_of_the_schedules_are_tried_once_a_day() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), GUIDE).await;
    scheduled(&bench, "guide", "monday 03:00").await;
    bench.clock.set("2027-01-02T11:59:00Z");
    ask::<Value>(bench.handle(), Call::Sessions).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(bench.office.renewals().is_empty());
    bench
        .office
        .change(|script| script.tokens.push_back(say(503, &json!({}))));
    bench.clock.set("2027-01-02T12:00:30Z");
    until_renewals(&bench, 1).await;
    bench.clock.set("2027-01-02T12:30:00Z");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(bench.office.renewals().len(), 1);
    bench.clock.set("2027-01-02T13:01:00Z");
    until_renewals(&bench, 2).await;
    bench.office.revoke();
    bench.clock.set("2027-01-03T14:00:00Z");
    until_renewals(&bench, 3).await;
    for _ in 0..200 {
        if !notices(&bench).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(notices(&bench).await.len(), 1);
    assert!(row(&bench, "guide").await.runs.is_empty());
    bench.close().await;
}

#[tokio::test]
async fn a_session_that_no_schedule_uses_is_left_alone() {
    let bench = Bench::ready().await;
    install_program(bench.handle(), GUIDE).await;
    bench.clock.set("2027-01-05T12:00:00Z");
    ask::<Value>(bench.handle(), Call::Sessions).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(bench.office.renewals().is_empty());
    let ended = bench.ended("guide").await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(bench.office.renewals().len(), 1);
    bench.close().await;
}
