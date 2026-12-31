use std::collections::BTreeMap;

use grusmi_abi::{
    EXE_FORMAT, Executable, Input, JobId, JobSpec, LogKind, LogLine, Ts, from_jsonl, to_jsonl,
};

#[test]
fn headers_without_a_kind_are_workload_logs() {
    let text = r#"{"line":"header","version":1,"seed":3,"workload":"seed = 3"}"#;
    let parsed = from_jsonl(text).unwrap();
    assert_eq!(
        parsed,
        vec![LogLine::Header {
            version: 1,
            run: String::new(),
            kind: LogKind::Workload,
            seed: 3,
            workload: "seed = 3".to_owned()
        }]
    );
}

#[test]
fn daemon_logs_round_trip() {
    let log = vec![
        LogLine::Header {
            version: 1,
            run: String::new(),
            kind: LogKind::Daemon,
            seed: 0,
            workload: "[job]".to_owned(),
        },
        LogLine::Input {
            ts: Ts(5),
            input: Input::JobSubmitted {
                job: JobId(0),
                job_spec: Box::new(JobSpec {
                    system_prompt: "agent".to_owned(),
                    ..JobSpec::new(Executable {
                        format: EXE_FORMAT,
                        name: "fix".to_owned(),
                        goal: None,
                        can: Vec::new(),
                        shares: Vec::new(),
                        commands: BTreeMap::new(),
                        operations: BTreeMap::new(),
                        inputs: Vec::new(),
                        body: Vec::new(),
                        output: grusmi_abi::Schema::Text,
                        line_table: grusmi_abi::LineTable::default(),
                    })
                }),
            },
        },
    ];
    let text = to_jsonl(&log);
    assert!(text.contains(r#""kind":"daemon""#), "{text}");
    assert_eq!(from_jsonl(&text).unwrap(), log);
}

#[test]
fn corrupted_lines_report_their_number() {
    let error = from_jsonl("\n{ nope").unwrap_err();
    assert!(error.starts_with("line 2:"), "{error}");
}

#[test]
fn daemon_logs_keep_their_kind() {
    let header = LogLine::Header {
        version: 1,
        run: String::new(),
        kind: LogKind::Daemon,
        seed: 0,
        workload: "epoch_ms = 1".to_owned(),
    };
    let text = to_jsonl(std::slice::from_ref(&header));
    assert!(text.contains(r#""kind":"daemon""#), "{text}");
    assert_eq!(from_jsonl(&text).unwrap(), vec![header]);
}

fn request(text: &str) -> grusmi_abi::CpuRequest {
    grusmi_abi::CpuRequest {
        messages: vec![grusmi_abi::Message::user(text)],
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    }
}

fn invoke(text: &str) -> grusmi_abi::Output {
    grusmi_abi::Output::InvokeCpu {
        pid: grusmi_abi::Pid(2),
        turn: grusmi_abi::TurnId(7),
        core: grusmi_abi::CoreId::new("c1"),
        request: request(text),
    }
}

#[test]
fn request_digests_are_stable_and_follow_the_content() {
    assert_eq!(request("fix it").digest(), request("fix it").digest());
    assert_ne!(request("fix it").digest(), request("fix it!").digest());
    assert_eq!(request("").digest(), request("").digest());
}

#[test]
fn model_invocations_are_recorded_by_digest() {
    let line = LogLine::recorded(Ts(9), invoke("fix it"));
    assert_eq!(
        line,
        LogLine::Invoked {
            ts: Ts(9),
            pid: grusmi_abi::Pid(2),
            turn: grusmi_abi::TurnId(7),
            core: grusmi_abi::CoreId::new("c1"),
            digest: request("fix it").digest(),
        }
    );
    assert_eq!(line.ts(), Some(Ts(9)));
    let text = to_jsonl(std::slice::from_ref(&line));
    assert!(!text.contains("fix it"), "{text}");
    assert_eq!(from_jsonl(&text).unwrap(), vec![line]);
    let timer = grusmi_abi::Output::CancelTimer {
        timer: grusmi_abi::TimerId(1),
    };
    assert_eq!(
        LogLine::recorded(Ts(9), timer.clone()),
        LogLine::Output {
            ts: Ts(9),
            output: timer
        }
    );
}

#[test]
fn old_full_invocations_normalize_to_their_digest() {
    let old = LogLine::Output {
        ts: Ts(4),
        output: invoke("fix it"),
    };
    assert_eq!(old.normalized(), LogLine::recorded(Ts(4), invoke("fix it")));
    let trace = LogLine::Header {
        version: 1,
        run: String::new(),
        kind: LogKind::Daemon,
        seed: 0,
        workload: String::new(),
    };
    assert_eq!(trace.normalized(), trace);
    assert_eq!(trace.ts(), None);
}
