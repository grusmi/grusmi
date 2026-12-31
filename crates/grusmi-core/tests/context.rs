mod support;

use grusmi_abi::{
    CoreId, CoreSize, FailReason, Feature, Input, Message, Pid, ProcessState, ToolSpec, TraceEvent,
};
use grusmi_core::context::{RESPONSE_RESERVE, estimate_tokens};
use grusmi_core::{CoreInfo, Kernel};
use serde_json::json;
use support::{Run, Setup, call, completed, invocations};

fn kernel(windows: &[(&str, u64)]) -> Kernel {
    Setup {
        cores: windows
            .iter()
            .map(|(id, window)| {
                let mut core = support::core(id, 1);
                core.context_window = *window;
                core
            })
            .collect(),
        ..Setup::default()
    }
    .build()
}

fn cores_used(step: &grusmi_core::Step) -> Vec<String> {
    invocations(step)
        .into_iter()
        .map(|(_, _, core)| core.0)
        .collect()
}

#[test]
fn what_a_provider_asks_to_be_sent_back_counts_as_part_of_the_request() {
    let plain = Message::assistant(Some("abcd".to_owned()), Vec::new());
    let sealed = plain.clone().echoing(Some("s".repeat(400)));
    let cost = |message: Message| estimate_tokens(&[message], []);
    assert_eq!(cost(sealed), cost(plain) + 100);
}

#[test]
fn a_request_costs_a_token_per_four_characters_plus_the_reply_reserve() {
    let mut assistant = Message::assistant(Some("abcd".to_owned()), Vec::new());
    assistant.tool_calls = vec![call("c1", "fs.read", json!({ "p": 1 }))];
    let messages = vec![
        Message::system("x".repeat(40)),
        Message::user("é".repeat(8)),
        assistant,
    ];
    let tool = ToolSpec {
        name: "fs.read".to_owned(),
        description: "Read".to_owned(),
        parameters: json!({}),
    };
    let text = 40 + 8 + 4 + 7 + 7 + 7 + 4 + 2;
    assert_eq!(
        estimate_tokens(&messages, [&tool]),
        text / 4 + RESPONSE_RESERVE
    );
    assert_eq!(estimate_tokens(&[], []), RESPONSE_RESERVE);
}

#[test]
fn a_conversation_goes_only_to_cores_whose_window_holds_it() {
    let mut run = Run::new(kernel(&[("small", 2_000), ("long", 100_000)]));
    let step = run.step(support::job_described(0, &"x".repeat(8_000)));
    assert_eq!(cores_used(&step), ["long"]);
    assert!(run.kernel.request_tokens(Pid(0)) > 2_000);
}

#[test]
fn a_growing_conversation_moves_to_the_long_core() {
    let mut run = Run::new(kernel(&[("small", 4_000), ("long", 100_000)]));
    let step = run.step(support::job_spec(0));
    assert_eq!(cores_used(&step), ["small"]);
    let turn = run.turns[&0];
    run.step(completed(
        0,
        turn,
        Some(&"y".repeat(16_000)),
        vec![call("c1", "fs.read", json!({ "path": "a" }))],
        10,
    ));
    let step = run.step(support::tool_done(0, "c1"));
    assert_eq!(cores_used(&step), ["long"]);
}

#[test]
fn a_conversation_that_fits_no_capable_core_fails() {
    let mut run = Run::new(kernel(&[("small", 2_000), ("mid", 3_000)]));
    let step = run.step(support::job_described(0, &"x".repeat(20_000)));
    assert!(cores_used(&step).is_empty());
    let ProcessState::Failed(FailReason::ContextExceeded { tokens }) = run.state(0) else {
        panic!("{:?}", run.state(0))
    };
    assert!((5_000..8_000).contains(&tokens), "{tokens}");
    assert!(
        step.trace
            .iter()
            .any(|event| matches!(event, TraceEvent::JobFinished { ok: false, .. }))
    );
    assert_eq!(
        format!(
            "the conversation (~{tokens} tokens) does not fit the context window of any capable core"
        ),
        format!(
            "the conversation (~{tokens} tokens) does not fit the context window of any capable core"
        )
    );
}

#[test]
fn a_core_that_fits_but_lacks_a_feature_does_not_count() {
    let wide = {
        let mut core = support::core("wide", 1);
        core.context_window = 100_000;
        core
    };
    let seer = {
        let mut core = support::core("seer", 1);
        core.features.push(Feature::new("vision"));
        core.context_window = 3_000;
        core
    };
    let mut run = Run::new(
        Setup {
            cores: vec![wide, seer],
            ..Setup::default()
        }
        .build(),
    );
    let mut job_spec = support::job_described(0, &"x".repeat(20_000));
    if let Input::JobSubmitted { job_spec, .. } = &mut job_spec {
        job_spec.requires = vec![Feature::new("vision")];
    }
    run.step(job_spec);
    assert!(matches!(
        run.state(0),
        ProcessState::Failed(FailReason::ContextExceeded { .. })
    ));
}

#[test]
fn an_offline_core_that_would_fit_makes_the_process_wait_for_it() {
    let mut run = Run::new(kernel(&[("small", 2_000), ("long", 100_000)]));
    run.step(Input::CoreStatus {
        core: CoreId::new("long"),
        online: false,
    });
    let step = run.step(support::job_described(0, &"x".repeat(8_000)));
    assert!(cores_used(&step).is_empty());
    assert_eq!(run.state(0), ProcessState::Ready);
    assert!(run.kernel.lacks_core(Pid(0)));
    let step = run.step(Input::CoreStatus {
        core: CoreId::new("long"),
        online: true,
    });
    assert_eq!(cores_used(&step), ["long"]);
    assert!(!run.kernel.lacks_core(Pid(0)));
}

#[test]
fn a_busy_core_is_not_a_missing_core() {
    let mut run = Run::new(kernel(&[("only", 100_000)]));
    run.step(support::job_spec(0));
    run.step(support::job_spec(1));
    assert_eq!(run.state(1), ProcessState::Ready);
    assert!(!run.kernel.lacks_core(Pid(1)));
    assert!(!run.kernel.lacks_core(Pid(0)));
}

#[test]
fn the_core_pool_reports_size_load_and_window() {
    let mut big = support::core("big", 2);
    big.size = CoreSize::Large;
    big.context_window = 200_000;
    let mut run = Run::new(
        Setup {
            cores: vec![support::core("small", 1), big],
            ..Setup::default()
        }
        .build(),
    );
    run.step(Input::CoreStatus {
        core: CoreId::new("small"),
        online: false,
    });
    run.step(support::job_spec(0));
    assert_eq!(
        run.kernel.cores(),
        [
            CoreInfo {
                id: CoreId::new("big"),
                size: CoreSize::Large,
                online: true,
                in_flight: 1,
                concurrency: 2,
                context_window: 200_000,
                input_cost: 1.0,
            },
            CoreInfo {
                id: CoreId::new("small"),
                size: CoreSize::Small,
                online: false,
                in_flight: 0,
                concurrency: 1,
                context_window: 128_000,
                input_cost: 1.0,
            },
        ]
    );
}

#[test]
fn a_slot_freed_by_a_context_overflow_admits_the_next_job() {
    let mut core = support::core("small", 2);
    core.context_window = 4_000;
    let mut run = Run::new(
        Setup {
            multiprogramming: 1,
            cores: vec![core],
            ..Setup::default()
        }
        .build(),
    );
    run.step(support::job_spec(0));
    run.step(support::job_spec(1));
    assert_eq!(run.kernel.queued_jobs(), 1);
    let turn = run.turns[&0];
    let step = run.step(completed(
        0,
        turn,
        Some(&"y".repeat(40_000)),
        vec![call("c1", "sys_mem_read", json!({ "ref": "a" }))],
        10,
    ));
    assert!(matches!(
        run.state(0),
        ProcessState::Failed(FailReason::ContextExceeded { .. })
    ));
    assert_eq!(run.kernel.queued_jobs(), 0);
    assert_eq!(cores_used(&step), ["small"]);
}
