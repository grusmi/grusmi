mod support;

use std::num::NonZeroU32;

use grusmi_abi::{
    CoreSpec, CpuRequest, FailReason, Feature, Finish, Input, JobId, JobSpec, Message, Output, Pid,
    ProcessState, Role, TraceEvent,
};
use grusmi_core::{Budget, Step};
use serde_json::{Value, json};
use support::{
    Run, Setup, acting, call, completed, core, invocations, submitted, tool_done, tool_runs,
};

const THINKS: &str = "Program p\n\nSum it up, into summary\nReturn summary\n";
const WORKS: &str = "Program p\n\nAgent using inbox/, notes/ to change, up to 2 actions, into it:\n  Tidy the notes.\nReturn it\n";
const CUT: u64 = 8_192;
const REPLY: &str = "error: EMSGSIZE: your answer was cut at 8192 tokens and nothing in it counts, not even its calls. Answer again and make it shorter.";
const REPLY_BY_FORMAT: &str = "error: EMSGSIZE: your answer was cut at 8192 tokens and nothing in it counts. Answer again with the JSON object alone and make it shorter.";

fn of_window(id: &str, window: u64) -> CoreSpec {
    CoreSpec {
        context_window: window,
        ..core(id, 1)
    }
}

fn started(source: &str, cores: Vec<CoreSpec>) -> (Run, Step) {
    let setup = Setup {
        cores,
        budget: Budget {
            soft_tokens: 1_000_000,
            hard_tokens: 1_000_000,
        },
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    let step = run.step(submitted(0, JobSpec::new(acting(source))));
    (run, step)
}

fn request(step: &Step) -> CpuRequest {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::InvokeCpu { request, .. } => Some(request.clone()),
            _ => None,
        })
        .expect("the step got a turn")
}

fn told(step: &Step) -> Message {
    request(step).messages.pop().unwrap()
}

fn done() -> Value {
    json!({ "outcome": "done", "result": "all good" })
}

fn cut_after(run: &Run, text: Option<&str>, calls: &[(&str, Value)], usage: (u64, u64)) -> Input {
    let calls = calls
        .iter()
        .enumerate()
        .map(|(index, (name, arguments))| call(&format!("cut-{index}"), name, arguments.clone()))
        .collect();
    let mut input = completed(0, run.turns[&0], text, calls, usage.0);
    if let Input::TurnCompleted { response, .. } = &mut input {
        response.finish = Finish::Length;
        response.usage.output = usage.1;
    }
    input
}

fn cut(run: &mut Run, calls: &[(&str, Value)]) -> Step {
    let input = cut_after(run, Some("on and on"), calls, (100, CUT));
    run.step(input)
}

fn rejections(step: &Step) -> Vec<(u8, String)> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::ResultRejected {
                attempt, problem, ..
            } => Some((*attempt, problem.clone())),
            _ => None,
        })
        .collect()
}

fn failure(run: &Run) -> String {
    assert!(!run.kernel.job_end(JobId(0)).expect("the job ended").ok);
    run.kernel.job_output(JobId(0)).unwrap()
}

#[test]
fn every_turn_has_a_limit_that_never_exceeds_the_window() {
    for (window, wanted, limit) in [
        (32_768, None, 8_192),
        (128_000, None, 12_800),
        (320_000, None, 32_000),
        (1_000_000, None, 32_000),
        (4_096, None, 4_096),
        (32_768, Some(500), 500),
        (32_768, Some(20_000), 20_000),
        (32_768, Some(1_000_000), 32_768),
        (1_000_000, Some(100_000), 100_000),
    ] {
        for source in [THINKS, WORKS] {
            let spec = CoreSpec {
                max_output_tokens: wanted.and_then(NonZeroU32::new),
                ..of_window("a", window)
            };
            let (_, step) = started(source, vec![spec]);
            assert_eq!(
                request(&step).max_tokens,
                Some(limit),
                "{window} {wanted:?}"
            );
        }
    }
}

#[test]
fn a_cut_answer_is_not_a_closing_and_a_shorter_one_is_asked_for() {
    let (mut run, _) = started(THINKS, vec![core("a", 1)]);
    let before = run.kernel.process_messages(Pid(0)).unwrap().to_vec();
    let step = cut(&mut run, &[("sys_exit", done())]);
    assert_eq!(
        rejections(&step),
        [(1, "the answer was cut at 8192 tokens".to_owned())]
    );
    let asked = request(&step).messages;
    assert_eq!(asked[..before.len()], before);
    assert_eq!(asked.len(), before.len() + 1);
    assert_eq!(told(&step).role, Role::User);
    assert_eq!(told(&step).text.as_deref(), Some(REPLY));
    let usage = run.kernel.job_usage(JobId(0));
    assert_eq!((usage.turns, usage.calls), (1, 0));
    run.call(0, "sys_exit", done());
    assert_eq!(run.kernel.job_output(JobId(0)).as_deref(), Some("all good"));
}

#[test]
fn a_cut_text_that_looks_like_a_closing_is_not_one() {
    let (mut run, _) = started(THINKS, vec![core("a", 1)]);
    let input = cut_after(&run, Some(&done().to_string()), &[], (100, CUT));
    let step = run.step(input);
    assert_eq!(rejections(&step).len(), 1);
    assert!(run.kernel.job_end(JobId(0)).is_none());
}

#[test]
fn a_step_whose_answers_are_always_cut_fails_with_its_line() {
    let (mut run, _) = started(THINKS, vec![core("a", 1)]);
    for _ in 0..2 {
        cut(&mut run, &[]);
        assert!(!run.state(0).is_final());
    }
    cut(&mut run, &[]);
    assert_eq!(
        run.state(0),
        ProcessState::Failed(FailReason::ResultRejected)
    );
    assert_eq!(failure(&run), "line 3: the answer was cut at 8192 tokens");
}

#[test]
fn a_cut_answer_without_a_count_names_the_limit_it_had() {
    let (mut run, _) = started(THINKS, vec![of_window("a", 32_768)]);
    let input = cut_after(&run, None, &[], (0, 0));
    let step = run.step(input);
    assert_eq!(rejections(&step)[0].1, "the answer was cut at 8192 tokens");
}

#[test]
fn a_full_window_moves_the_step_before_its_cut_answer_counts() {
    let cores = vec![of_window("narrow", 32_768), of_window("wide", 200_000)];
    let (mut run, _) = started(THINKS, cores);
    let input = cut_after(&run, Some("on"), &[], (30_000, 2_768));
    let step = run.step(input);
    assert!(rejections(&step).is_empty());
    let cores: Vec<String> = invocations(&step)
        .into_iter()
        .map(|(_, _, core)| core.0)
        .collect();
    assert_eq!(cores, ["wide"]);
}

#[test]
fn a_cut_answer_by_format_is_asked_for_in_that_format() {
    let mut spec = core("a", 1);
    spec.features.push(Feature::new("structured_output"));
    let (mut run, step) = started(THINKS, vec![spec]);
    assert!(request(&step).output.is_some());
    let step = cut(&mut run, &[]);
    assert_eq!(told(&step).text.as_deref(), Some(REPLY_BY_FORMAT));
}

#[test]
fn the_cut_calls_of_an_agent_neither_run_nor_spend_its_actions() {
    let (mut run, _) = started(WORKS, vec![core("a", 1)]);
    let write = json!({ "path": "notes/a.txt", "content": "half of" });
    let step = cut(
        &mut run,
        &[
            ("fs.read", json!({ "path": "inbox/a.txt" })),
            ("fs.write", write),
        ],
    );
    assert!(tool_runs(&step).is_empty());
    assert_eq!(told(&step).text.as_deref(), Some(REPLY));
    assert_eq!(run.kernel.job_usage(JobId(0)).calls, 0);
    for file in ["a", "b"] {
        let path = json!({ "path": format!("inbox/{file}.txt") });
        let step = run.call(0, "fs.read", path);
        let (_, call_id, _) = tool_runs(&step).remove(0);
        run.step(tool_done(0, &call_id));
    }
    cut(&mut run, &[("sys_exit", done())]);
    assert!(run.kernel.job_end(JobId(0)).is_none());
    run.call(0, "sys_exit", done());
    assert!(run.kernel.job_end(JobId(0)).unwrap().ok);
}

#[test]
fn an_agent_whose_answers_are_always_cut_fails_with_its_line() {
    let (mut run, _) = started(WORKS, vec![core("a", 1)]);
    for _ in 0..3 {
        cut(&mut run, &[("fs.read", json!({ "path": "inbox/a.txt" }))]);
    }
    assert_eq!(failure(&run), "line 3: the answer was cut at 8192 tokens");
}
