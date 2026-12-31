use grusmi_abi::control::{JobEvent, JobSummary};
use grusmi_abi::{
    Block, BlockCause, Confidentiality, CoreId, JobBlock, JobId, Output, Pid, TraceEvent,
};
use serde_json::json;

fn blocked(confidentiality: Confidentiality) -> JobEvent {
    JobEvent::Blocked {
        job: JobId(1),
        pid: Pid(1),
        line: None,
        block: Block {
            op: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            cause: BlockCause::Policy,
        },
        confidentiality,
        item: None,
    }
}

#[test]
fn an_event_tells_the_level_of_what_caused_it() {
    for level in [Confidentiality::Public, Confidentiality::Confidential] {
        assert_eq!(blocked(level).confidentiality(), level);
    }
}

#[test]
fn an_event_without_a_level_is_confidential() {
    let unlevelled = JobEvent::TurnStarted {
        job: JobId(1),
        core: CoreId::new("local"),
    };
    assert_eq!(unlevelled.confidentiality(), Confidentiality::Confidential);
}

#[test]
fn a_line_written_without_a_level_reads_as_confidential() {
    let denied: TraceEvent = serde_json::from_value(
        json!({ "event": "scope_denied", "pid": 1, "op": "fs.write", "target": "a" }),
    )
    .unwrap();
    assert!(matches!(
        denied,
        TraceEvent::ScopeDenied {
            confidentiality: Confidentiality::Confidential,
            ..
        }
    ));
    let asked: Output = serde_json::from_value(json!({
        "type": "ask_approval",
        "pid": 1,
        "call_id": "c",
        "operation": { "op": "fs.write" },
    }))
    .unwrap();
    assert!(matches!(
        asked,
        Output::AskApproval {
            confidentiality: Confidentiality::Confidential,
            ..
        }
    ));
}

#[test]
fn a_summary_of_an_older_version_hides_its_reason_and_its_targets() {
    let summary: JobSummary = serde_json::from_value(json!({
        "job": 1,
        "status": "failed",
        "failure": "line 4: blocked: fs.write hunter2.txt",
        "dir": "/state/jobs/1",
        "blocked": [{ "op": "fs.write", "target": "hunter2.txt", "cause": "scope" }],
    }))
    .unwrap();
    assert!(summary.confidential_failure);
    assert_eq!(
        summary.blocked,
        [JobBlock {
            block: Block {
                op: "fs.write".to_owned(),
                target: "hunter2.txt".to_owned(),
                cause: BlockCause::Scope,
            },
            confidentiality: Confidentiality::Confidential,
        }]
    );
}
