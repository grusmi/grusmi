use grusmi_abi::control::{JobStatus, JobSummary, ProcessRow, PsResult};
use grusmi_abi::{
    BlockReason, CloneMode, JobId, PROGRAM_SYSCALLS, Pid, SYS_CLONE, SYS_EXIT, SYS_WAIT,
    TraceEvent, syscall_specs,
};
use serde_json::json;

#[test]
fn process_trace_events_round_trip() {
    let events = vec![
        TraceEvent::Cloned {
            parent: Pid(1),
            child: Pid(2),
            mode: CloneMode::Fork,
        },
        TraceEvent::Reaped {
            parent: Pid(1),
            child: Pid(2),
        },
        TraceEvent::Reparented { child: Pid(2) },
        TraceEvent::WaitDeadlock {
            pid: Pid(1),
            wait: "sys_wait".to_owned(),
        },
    ];
    for event in &events {
        let text = serde_json::to_string(event).unwrap();
        assert_eq!(&serde_json::from_str::<TraceEvent>(&text).unwrap(), event);
    }
    assert_eq!(
        serde_json::to_value(CloneMode::Fork).unwrap(),
        json!("fork")
    );
    assert_eq!(
        serde_json::to_value(BlockReason::Child).unwrap(),
        json!("child")
    );
}

#[test]
fn process_syscalls_are_published_with_their_parameters() {
    let specs = syscall_specs();
    let find = |name: &str| specs.iter().find(|spec| spec.name == name).unwrap();
    assert_eq!(
        find(SYS_CLONE).parameters["properties"]["mode"]["enum"],
        json!(["thread", "fork"])
    );
    assert_eq!(find(SYS_CLONE).parameters["required"], json!(["mode"]));
    assert!(find(SYS_WAIT).parameters["properties"]["merge"].is_null());
    assert!(find(SYS_CLONE).parameters["properties"]["new_sandbox"].is_null());
}

#[test]
fn ps_lists_processes_and_a_summary_needs_few_fields() {
    let row = ProcessRow {
        pid: Pid(2),
        ppid: Some(Pid(1)),
        job: JobId(0),
        kind: "process".to_owned(),
        state: "zombie".to_owned(),
        tokens: 40,
        program: Some("reviewer".to_owned()),
    };
    let result = PsResult {
        processes: vec![row.clone()],
        ..PsResult::default()
    };
    let text = serde_json::to_string(&result).unwrap();
    assert_eq!(serde_json::from_str::<PsResult>(&text).unwrap(), result);
    let old: PsResult = serde_json::from_value(json!({ "jobs": [] })).unwrap();
    assert!(old.processes.is_empty());
    let summary: JobSummary = serde_json::from_value(json!({
        "job": 0, "status": "done", "failure": null, "dir": "/r"
    }))
    .unwrap();
    assert_eq!(summary.status, JobStatus::Done);
}

#[test]
fn every_kernel_call_is_exit_or_can_be_declared() {
    let mut offered: Vec<String> = syscall_specs().into_iter().map(|spec| spec.name).collect();
    offered.sort();
    let mut expected: Vec<String> = PROGRAM_SYSCALLS
        .iter()
        .chain([&SYS_EXIT])
        .map(|name| (*name).to_owned())
        .collect();
    expected.sort();
    assert_eq!(offered, expected);
}
