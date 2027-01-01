use std::collections::BTreeMap;

use grusmi_abi::{
    BlockReason, CoreId, CpuError, CpuResponse, EXE_FORMAT, Executable, ExternalEvent, FailReason,
    Finish, Input, JobId, JobSpec, LogLine, Pid, ProcessState, RunPhase, Schema, TimerId,
    TraceEvent, Ts, TurnId, Usage, from_jsonl, to_jsonl,
};
use serde_json::json;

fn round_trip(input: &Input) -> Input {
    serde_json::from_str(&serde_json::to_string(input).unwrap()).unwrap()
}

fn inputs() -> Vec<Input> {
    vec![
        Input::JobSubmitted {
            job: JobId(1),
            job_spec: Box::new(JobSpec::new(Executable {
                format: EXE_FORMAT,
                name: "fix".to_owned(),
                goal: None,
                can: Vec::new(),
                shares: Vec::new(),
                commands: BTreeMap::new(),
                operations: BTreeMap::new(),
                inputs: Vec::new(),
                body: Vec::new(),
                output: Schema::Text,
                line_table: grusmi_abi::LineTable::default(),
            })),
        },
        Input::TurnCompleted {
            pid: Pid(1),
            turn: TurnId(2),
            resolved: Default::default(),
            unresolved: Default::default(),
            response: CpuResponse {
                text: Some("ok".to_owned()),
                tool_calls: Vec::new(),
                finish: Finish::Stop,
                usage: Usage::default(),
                echo: None,
            },
        },
        Input::TurnFailed {
            pid: Pid(1),
            turn: TurnId(2),
            error: CpuError::Unavailable,
        },
        Input::ToolCompleted {
            pid: Pid(1),
            call_id: "c".to_owned(),
            output: "out".to_owned(),
            failed: false,
        },
        Input::External {
            pid: Pid(1),
            event: ExternalEvent::OperatorReply {
                text: "yes".to_owned(),
                confidentiality: grusmi_abi::Confidentiality::Public,
            },
        },
        Input::TimerFired { timer: TimerId(3) },
        Input::CoreStatus {
            core: CoreId::new("c1"),
            online: false,
        },
        Input::KillJob { job: JobId(1) },
        Input::ServerStarted {
            job: JobId(1),
            node: "stock".to_owned(),
        },
    ]
}

#[test]
fn every_input_round_trips() {
    for input in &inputs() {
        assert_eq!(&round_trip(input), input);
    }
}

#[test]
fn a_recorded_turn_keeps_where_its_paths_lead() {
    let input = Input::TurnCompleted {
        pid: Pid(1),
        turn: TurnId(2),
        resolved: [(0, "docs/a.txt".to_owned()), (12, "b.txt".to_owned())].into(),
        unresolved: [(3, "it leaves the root".to_owned())].into(),
        response: CpuResponse {
            text: None,
            tool_calls: Vec::new(),
            finish: Finish::ToolCalls,
            usage: Usage::default(),
            echo: None,
        },
    };
    let line = LogLine::Input {
        ts: Ts(1),
        input: input.clone(),
    };
    let text = to_jsonl(std::slice::from_ref(&line));
    assert!(
        text.contains(r#""resolved":{"0":"docs/a.txt","12":"b.txt"}"#),
        "{text}"
    );
    assert_eq!(from_jsonl(&text), Ok(vec![line]));
    let broken = text.replace("\"12\"", "\"twelve\"");
    assert!(from_jsonl(&broken).is_err());
}

#[test]
fn every_input_names_its_type_tag() {
    for input in &inputs() {
        let value = serde_json::to_value(input).unwrap();
        assert_eq!(value["type"], json!(input.kind()));
    }
}

#[test]
fn inputs_are_tagged_by_type() {
    let value = serde_json::to_value(Input::TimerFired { timer: TimerId(3) }).unwrap();
    assert_eq!(value, json!({ "type": "timer_fired", "timer": 3 }));
}

#[test]
fn only_done_and_failed_are_final() {
    assert!(ProcessState::Done.is_final());
    assert!(ProcessState::Failed(FailReason::Permanent).is_final());
    assert!(!ProcessState::Suspended(BlockReason::Operator).is_final());
    assert!(!ProcessState::Running(RunPhase::Resolving).is_final());
}

#[test]
fn trace_events_round_trip() {
    let event = TraceEvent::StateChanged {
        pid: Pid(4),
        from: ProcessState::Ready,
        to: ProcessState::Running(RunPhase::Calling {
            core: CoreId::new("c1"),
        }),
    };
    let text = serde_json::to_string(&event).unwrap();
    assert_eq!(serde_json::from_str::<TraceEvent>(&text).unwrap(), event);
}

#[test]
fn kills_and_cancellations_use_snake_case_tags() {
    assert_eq!(
        serde_json::to_value(Input::KillJob { job: JobId(3) }).unwrap(),
        json!({ "type": "kill_job", "job": 3 })
    );
    assert_eq!(
        serde_json::to_value(TraceEvent::JobCancelled { job: JobId(3) }).unwrap(),
        json!({ "event": "job_cancelled", "job": 3 })
    );
    assert_eq!(
        serde_json::to_value(ProcessState::Failed(FailReason::Killed)).unwrap(),
        json!({ "failed": "killed" })
    );
}

#[test]
fn a_context_overflow_is_a_final_failure() {
    let state = ProcessState::Failed(FailReason::ContextExceeded { tokens: 40_000 });
    assert!(state.is_final());
    let text = serde_json::to_string(&state).unwrap();
    assert_eq!(serde_json::from_str::<ProcessState>(&text).unwrap(), state);
    assert_eq!(
        serde_json::to_value(FailReason::ContextExceeded { tokens: 40_000 }).unwrap(),
        json!({ "context_exceeded": { "tokens": 40_000 } })
    );
}

#[test]
fn the_excerpt_is_one_line_of_at_most_forty_characters() {
    assert_eq!(grusmi_abi::excerpt("Hello,\nAna\r\nbye"), "Hello, Ana bye");
    let exact = "a".repeat(40);
    assert_eq!(grusmi_abi::excerpt(&exact), exact);
    let long = "ñ".repeat(41);
    let cut = grusmi_abi::excerpt(&long);
    assert_eq!(cut.chars().count(), 40);
    assert!(cut.starts_with(&"ñ".repeat(39)));
    assert!(cut.ends_with('…'));
}

#[test]
fn the_excerpt_turns_control_characters_into_spaces() {
    assert_eq!(grusmi_abi::excerpt("a\x1b[2A\tb\x07c\r\nd"), "a [2A b c d");
}

#[test]
fn a_completed_call_without_the_mark_did_not_fail() {
    let text = r#"{"type":"tool_completed","pid":1,"call_id":"c","output":"x"}"#;
    let read: Input = serde_json::from_str(text).unwrap();
    assert!(matches!(read, Input::ToolCompleted { failed: false, .. }));
    assert_eq!(serde_json::to_string(&read).unwrap(), text);
}

#[test]
fn a_resolved_action_round_trips() {
    for (resolved, unresolved) in [(None, None), (Some("a"), None), (None, Some("why"))] {
        let input = Input::ActionResolved {
            pid: Pid(1),
            call_id: "action".to_owned(),
            resolved: resolved.map(str::to_owned),
            unresolved: unresolved.map(str::to_owned),
        };
        assert_eq!(input.kind(), "action_resolved");
        let text = serde_json::to_string(&input).unwrap();
        assert_eq!(serde_json::from_str::<Input>(&text).unwrap(), input);
    }
}
