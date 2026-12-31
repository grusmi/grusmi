use std::fs;

use grusmi_abi::{
    CoreId, CpuResponse, Finish, Input, LOG_VERSION, LogKind, LogLine, Output, Pid, ToolCall, Ts,
    TurnId, Usage, from_jsonl, to_jsonl,
};
use grusmi_hal::NESTING_LIMIT;
use grusmi_runtime::{Clock, Journal, Wal};
use serde_json::{Value, json};
use tempfile::TempDir;

fn header() -> LogLine {
    LogLine::Header {
        version: LOG_VERSION,
        run: String::new(),
        kind: LogKind::Daemon,
        seed: 0,
        workload: "epoch_ms = 0".to_owned(),
    }
}

fn input(ts: u64) -> LogLine {
    LogLine::Input {
        ts: Ts(ts),
        input: Input::CoreStatus {
            core: CoreId::new("c1"),
            online: true,
        },
    }
}

#[test]
fn inputs_are_on_disk_when_append_returns() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("wal.jsonl");
    let wal = Wal::create(&path, &header()).unwrap();
    let mut journal = Journal::durable(wal, vec![header()]);
    journal.append(input(5), true).unwrap();
    let on_disk = from_jsonl(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(on_disk, vec![header(), input(5)]);
    assert_eq!(journal.lines(), on_disk.as_slice());
}

#[test]
fn a_torn_last_line_is_dropped_and_cut_from_the_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("wal.jsonl");
    let mut wal = Wal::create(&path, &header()).unwrap();
    wal.append(&input(5), true).unwrap();
    drop(wal);
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str(r#"{"line":"input","ts":9,"inp"#);
    fs::write(&path, text).unwrap();
    let (mut wal, lines) = Wal::open(&path).unwrap();
    assert_eq!(lines, vec![header(), input(5)]);
    wal.append(&input(7), true).unwrap();
    drop(wal);
    let (_wal, lines) = Wal::open(&path).unwrap();
    assert_eq!(lines, vec![header(), input(5), input(7)]);
}

#[test]
fn a_last_line_torn_inside_a_letter_is_dropped() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("wal.jsonl");
    drop(Wal::create(&path, &header()).unwrap());
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(&"{\"text\":\"añ".as_bytes()[..11]);
    assert!(std::str::from_utf8(&bytes).is_err());
    fs::write(&path, bytes).unwrap();
    let (mut wal, lines) = Wal::open(&path).unwrap();
    assert_eq!(lines, vec![header()]);
    wal.append(&input(7), true).unwrap();
    drop(wal);
    let (_wal, lines) = Wal::open(&path).unwrap();
    assert_eq!(lines, vec![header(), input(7)]);
}

#[test]
fn the_deepest_admitted_arguments_are_read_back() {
    let arguments = (0..NESTING_LIMIT).fold(json!(1), |inside, _| Value::from(vec![inside]));
    let call = ToolCall {
        id: "c".to_owned(),
        name: "fs.read".to_owned(),
        arguments: arguments.clone(),
    };
    let answered = Input::TurnCompleted {
        pid: Pid(0),
        turn: TurnId(0),
        response: CpuResponse {
            text: None,
            tool_calls: vec![call],
            finish: Finish::ToolCalls,
            usage: Usage::default(),
            echo: None,
        },
        resolved: Default::default(),
        unresolved: Default::default(),
    };
    let asked = Output::ResolveAction {
        pid: Pid(0),
        call_id: "c".to_owned(),
        tool: "fs.read".to_owned(),
        arguments,
    };
    let lines = vec![
        LogLine::Input {
            ts: Ts(1),
            input: answered,
        },
        LogLine::Output {
            ts: Ts(1),
            output: asked,
        },
    ];
    assert_eq!(from_jsonl(&to_jsonl(&lines)), Ok(lines));
}

#[test]
fn a_corrupt_complete_line_reports_its_number() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("wal.jsonl");
    drop(Wal::create(&path, &header()).unwrap());
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("garbage\n");
    fs::write(&path, text).unwrap();
    let error = Wal::open(&path).err().unwrap();
    assert!(error.contains("line 2"), "{error}");
}

#[test]
fn a_second_writer_is_refused() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("wal.jsonl");
    let _first = Wal::create(&path, &header()).unwrap();
    let error = Wal::open(&path).err().unwrap();
    assert!(error.contains("in use"), "{error}");
}

#[test]
fn the_clock_resumes_from_the_wall_time_since_the_epoch() {
    let mut clock = Clock::resume(1_000, 61_000, Ts(5_000));
    let now = clock.now();
    assert!(now >= Ts(60_000) && now < Ts(61_000), "{now:?}");
}

#[test]
fn a_wall_clock_that_went_back_keeps_the_last_logged_time() {
    let mut clock = Clock::resume(1_000, 500, Ts(5_000));
    let first = clock.now();
    assert!(first >= Ts(5_000) && first < Ts(6_000), "{first:?}");
    assert!(clock.now() >= first);
}

#[test]
fn a_lock_released_right_after_a_crash_is_waited_for() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("wal.jsonl");
    let first = Wal::create(&path, &header()).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(first);
    });
    assert!(Wal::open(&path).is_ok());
    release.join().unwrap();
}

#[test]
fn every_new_run_id_is_distinct() {
    let ids: std::collections::BTreeSet<String> =
        (0..64).map(|_| grusmi_runtime::new_run_id()).collect();
    assert_eq!(ids.len(), 64);
    assert!(ids.iter().all(|id| id.len() == 16));
}
