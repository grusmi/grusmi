mod support;

use std::collections::BTreeMap;

use grusmi_abi::{
    BlockCause, Confidentiality, CoreId, CpuError, FailReason, Feature, Input, JobId, JobSpec, Pid,
    ProcessState, TraceEvent, TurnId,
};
use grusmi_core::context::{may_fit, reserve, room, surely_fits};
use grusmi_core::{Kernel, Step};
use grusmi_testkit::opening;
use serde_json::json;
use support::{Run, Setup, call, compile, completed, core, invocations, submitted};

const BRIEF: &str =
    "Program brief\nInput report: x\n\nSum up {report}, into summary\nReturn summary\n";
const READER: &str = "Program brief\nCan fs.read\nInput report: x\n\nSum up {report}, into summary\nReturn summary\n";
const WINDOW: u64 = 32_768;
const ROOM: u64 = 29_491;
const MEASURED_LENGTH: usize = 81_190;
const MEASURED_BY_THE_4B: u64 = 21_211;

fn kernel(windows: &[(&str, u64)]) -> Kernel {
    Setup {
        cores: windows
            .iter()
            .map(|(id, window)| {
                let mut spec = core(id, 4);
                spec.context_window = *window;
                spec
            })
            .collect(),
        budget: grusmi_core::Budget {
            soft_tokens: 1_000_000,
            hard_tokens: 1_000_000,
        },
        ..Setup::default()
    }
    .build()
}

fn brief(source: &str, length: usize) -> JobSpec {
    JobSpec {
        arguments: BTreeMap::from([("report".to_owned(), "ñ".repeat(length))]),
        ..JobSpec::new(opening(compile(source).unwrap(), &["report"]))
    }
}

fn cores_used(step: &Step) -> Vec<String> {
    invocations(step)
        .into_iter()
        .map(|(_, _, core)| core.0)
        .collect()
}

fn answered(pid: u64, turn: u64, tokens: u64) -> Input {
    let exit = call(
        "exit",
        "sys_exit",
        json!({ "outcome": "done", "result": "a" }),
    );
    completed(pid, turn, None, vec![exit], tokens)
}

fn is_too_long(run: &Run, pid: u64) -> bool {
    matches!(
        run.kernel.process_state(Pid(pid)),
        Some(ProcessState::Failed(FailReason::ContextExceeded { .. }))
    )
}

#[test]
fn only_a_quarter_of_a_token_per_character_rules_a_window_out() {
    assert!(may_fit(ROOM * 4, WINDOW));
    assert!(!may_fit(ROOM * 4 + 1, WINDOW));
    assert!(may_fit(0, 500));
    assert!(!may_fit(1, 500));
}

#[test]
fn a_third_of_a_token_per_character_surely_fits() {
    assert!(surely_fits(89_366, WINDOW));
    assert!(!surely_fits(89_367, WINDOW));
    assert!(surely_fits(0, 500));
}

#[test]
fn the_reserve_is_a_tenth_of_the_window_and_never_less_than_1024() {
    assert_eq!(reserve(2_000), 1_024);
    assert_eq!(reserve(10_240), 1_024);
    assert_eq!(reserve(WINDOW), 3_277);
    assert_eq!(room(WINDOW), 29_491);
    assert_eq!(room(500), 0);
}

#[test]
fn the_measured_documents_are_sent_or_not_as_the_model_showed() {
    for (length, is_sent) in [(MEASURED_LENGTH, true), (124_968, false), (160_815, false)] {
        let mut run = Run::new(kernel(&[("4b", WINDOW)]));
        let step = run.step(submitted(0, brief(BRIEF, length)));
        assert_eq!(!cores_used(&step).is_empty(), is_sent, "{length}");
        assert_eq!(is_too_long(&run, 0), !is_sent, "{length}");
    }
}

#[test]
fn a_short_job_does_not_shrink_what_fits_later() {
    let mut run = Run::new(kernel(&[("4b", WINDOW)]));
    run.step(submitted(0, brief(BRIEF, 500)));
    run.step(answered(0, 0, 1_200));
    assert_eq!(run.state(0), ProcessState::Done);
    let step = run.step(submitted(1, brief(BRIEF, MEASURED_LENGTH)));
    assert_eq!(cores_used(&step), ["4b"]);
    run.step(answered(1, 1, MEASURED_BY_THE_4B));
    assert_eq!(run.state(1), ProcessState::Done);
}

#[test]
fn an_answer_to_a_cut_prompt_is_discarded_even_if_it_closes() {
    let mut run = Run::new(kernel(&[("4b", WINDOW)]));
    run.step(submitted(0, brief(BRIEF, MEASURED_LENGTH)));
    let step = run.step(answered(0, 0, ROOM + 1));
    assert!(cores_used(&step).is_empty());
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} needs about 29492 tokens and the largest core allowed here takes 29491"
    );
}

#[test]
fn an_answer_that_left_the_reserve_free_or_has_no_count_is_valid() {
    for tokens in [ROOM, 0] {
        let mut run = Run::new(kernel(&[("4b", WINDOW)]));
        run.step(submitted(0, brief(BRIEF, MEASURED_LENGTH)));
        run.step(answered(0, 0, tokens));
        assert_eq!(run.state(0), ProcessState::Done, "{tokens}");
    }
}

#[test]
fn an_uncertain_value_goes_first_to_the_core_where_it_surely_fits() {
    let windows = [("narrow", WINDOW), ("wide", 200_000)];
    let mut run = Run::new(kernel(&windows));
    let step = run.step(submitted(0, brief(BRIEF, 100_000)));
    assert_eq!(cores_used(&step), ["wide"]);
}

#[test]
fn an_uncertain_value_waits_for_the_busy_core_where_it_surely_fits() {
    let mut wide = core("wide", 1);
    wide.context_window = 200_000;
    let mut narrow = core("narrow", 1);
    narrow.context_window = WINDOW;
    let setup = Setup {
        cores: vec![wide, narrow],
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    let step = run.step(submitted(0, brief(BRIEF, 100)));
    assert_eq!(cores_used(&step), ["wide"]);
    let step = run.step(submitted(1, brief(BRIEF, 100_000)));
    assert!(cores_used(&step).is_empty());
    assert_eq!(run.state(1), ProcessState::Ready);
    let step = run.step(answered(0, 0, 300));
    assert_eq!(cores_used(&step), ["wide"]);
}

#[test]
fn a_value_uncertain_everywhere_tries_the_widest_window_first() {
    let windows = [("a", 30_000), ("b", WINDOW), ("c", 31_000)];
    let mut run = Run::new(kernel(&windows));
    let step = run.step(submitted(0, brief(BRIEF, 100_000)));
    assert_eq!(cores_used(&step), ["b"]);
    let step = run.step(answered(0, 0, ROOM + 1));
    assert_eq!(cores_used(&step), ["c"]);
    let step = run.step(answered(0, 1, 28_000));
    assert_eq!(cores_used(&step), ["a"]);
    run.step(answered(0, 2, 26_000));
    assert_eq!(run.state(0), ProcessState::Done);
}

#[test]
fn an_uncertain_value_does_not_wait_for_a_core_that_is_offline() {
    let mut run = Run::new(kernel(&[("narrow", WINDOW), ("wide", 200_000)]));
    run.step(Input::CoreStatus {
        core: CoreId::new("wide"),
        online: false,
    });
    let step = run.step(submitted(0, brief(BRIEF, 100_000)));
    assert_eq!(cores_used(&step), ["narrow"]);
}

#[test]
fn a_value_that_filled_the_window_moves_to_a_wider_core() {
    let mut run = Run::new(kernel(&[("narrow", WINDOW), ("wide", 40_000)]));
    let step = run.step(submitted(0, brief(BRIEF, MEASURED_LENGTH)));
    assert_eq!(cores_used(&step), ["narrow"]);
    let sent = run.kernel.process_messages(Pid(0)).unwrap().to_vec();
    let step = run.step(answered(0, 0, 30_000));
    assert_eq!(cores_used(&step), ["wide"]);
    assert_eq!(run.kernel.process_messages(Pid(0)).unwrap(), sent);
    let step = run.step(completed(0, 1, Some("no closing"), Vec::new(), 30_000));
    assert_eq!(cores_used(&step), ["wide"]);
    run.step(answered(0, 2, 30_100));
    assert_eq!(run.state(0), ProcessState::Done);
}

#[test]
fn a_value_that_filled_every_window_says_what_the_largest_core_counted() {
    let mut run = Run::new(kernel(&[("narrow", WINDOW), ("wide", 40_000)]));
    run.step(submitted(0, brief(BRIEF, MEASURED_LENGTH)));
    run.step(answered(0, 0, 32_000));
    run.step(answered(0, 1, 36_123));
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} needs about 36123 tokens and the largest core allowed here takes 36000"
    );
}

#[test]
fn a_confidential_value_that_filled_the_window_does_not_say_its_size() {
    let mut run = Run::new(kernel(&[("4b", WINDOW)]));
    let lengths = [("report", MEASURED_LENGTH)];
    run.step(submitted(0, job_of(BRIEF, &lengths, &[])));
    run.step(answered(0, 0, 30_000));
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} does not fit in any core allowed here"
    );
}

#[test]
fn a_discarded_turn_is_charged() {
    let mut run = Run::new(kernel(&[("narrow", WINDOW), ("wide", 200_000)]));
    run.step(submitted(0, brief(BRIEF, MEASURED_LENGTH)));
    let step = run.step(answered(0, 0, 30_000));
    let charged: Vec<(String, u64, f64)> = step
        .trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::TurnEnded {
                core, usage, cost, ..
            } => Some((core.0.clone(), usage.unwrap().input, *cost)),
            _ => None,
        })
        .collect();
    assert_eq!(charged, [("narrow".to_owned(), 30_000, 0.03)]);
    run.step(answered(0, 1, 30_000));
    let usage = run.kernel.job_usage(JobId(0));
    assert_eq!(
        (usage.tokens, usage.turns, usage.cost_micros),
        (60_000, 2, 60_000)
    );
    assert_eq!(run.kernel.process_tokens(Pid(0)), Some(60_000));
}

#[test]
fn a_discarded_turn_that_spends_the_budget_ends_the_job() {
    let mut narrow = core("narrow", 1);
    narrow.context_window = WINDOW;
    let setup = Setup {
        cores: vec![narrow, core("wide", 1)],
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    run.step(submitted(0, brief(BRIEF, MEASURED_LENGTH)));
    let step = run.step(answered(0, 0, 30_000));
    assert!(cores_used(&step).is_empty());
    assert_eq!(
        run.state(0),
        ProcessState::Failed(FailReason::BudgetExceeded)
    );
}

#[test]
fn the_same_inputs_discard_the_same_turns() {
    let inputs = [
        submitted(0, brief(BRIEF, 500)),
        answered(0, 0, 1_200),
        submitted(1, brief(BRIEF, MEASURED_LENGTH)),
        answered(1, 1, 30_000),
        refused(1, 2),
    ];
    let outputs = || {
        let mut run = Run::new(kernel(&[("a", WINDOW), ("b", 40_000), ("c", 200_000)]));
        inputs
            .iter()
            .map(|input| run.step(input.clone()))
            .collect::<Vec<Step>>()
    };
    let first = outputs();
    assert_eq!(cores_used(&first[3]), ["b"]);
    assert_eq!(cores_used(&first[4]), ["c"]);
    assert_eq!(first, outputs());
}

#[test]
fn a_step_with_tools_keeps_the_estimate_of_its_pages() {
    let mut run = Run::new(kernel(&[("a", 16_000), ("b", 200_000)]));
    let step = run.step(submitted(0, brief(READER, 50_000)));
    assert_eq!(cores_used(&step), ["a"]);
    run.step(answered(0, 0, 50_000));
    assert_eq!(run.state(0), ProcessState::Done);
    let step = run.step(submitted(1, brief(READER, 50_000)));
    assert_eq!(cores_used(&step), ["a"]);
}

#[test]
fn a_prompt_waits_for_the_only_core_where_it_fits() {
    let mut run = Run::new(kernel(&[("a", 16_000), ("b", 200_000)]));
    let status = |online| Input::CoreStatus {
        core: CoreId::new("b"),
        online,
    };
    run.step(status(false));
    let step = run.step(submitted(0, brief(BRIEF, 60_000)));
    assert!(cores_used(&step).is_empty());
    assert_eq!(run.state(0), ProcessState::Ready);
    assert!(run.kernel.lacks_core(Pid(0)));
    assert_eq!(
        run.kernel
            .stranded(grusmi_abi::Ts(run.now), |core| core.0 == "a"),
        [Pid(0)]
    );
    assert!(run.kernel.job_end(JobId(0)).is_none());
    let step = run.step(status(true));
    assert_eq!(cores_used(&step), ["b"]);
}

const TWO: &str = "Program brief\nInput new: x\nInput old: x\n\nCompare {old} with {new}, into summary\nReturn summary\n";
const BRANCHES: &str = "Program brief\nInput report: x\nInput note: x\n\nIn parallel:\n  Sum up {note}, into short\n  Sum up {report}, into long\n  Name {note}, into name\nJoin {short}, {long} and {name}, into all\nReturn all\n";

fn job_of(source: &str, arguments: &[(&str, usize)], public: &[&str]) -> JobSpec {
    JobSpec {
        arguments: arguments
            .iter()
            .map(|(name, length)| ((*name).to_owned(), "ñ".repeat(*length)))
            .collect(),
        ..JobSpec::new(opening(compile(source).unwrap(), public))
    }
}

fn failure(run: &Run, job: u64) -> String {
    assert!(!run.kernel.job_end(JobId(job)).expect("the job ended").ok);
    run.kernel.job_output(JobId(job)).unwrap()
}

fn refused(pid: u64, turn: u64) -> Input {
    Input::TurnFailed {
        pid: Pid(pid),
        turn: TurnId(turn),
        error: CpuError::PromptTooLong {
            reason: "http 400: too many tokens".to_owned(),
        },
    }
}

#[test]
fn a_value_that_fits_nowhere_fails_before_any_call_and_says_why() {
    let mut run = Run::new(kernel(&[("small", 8_192), ("large", WINDOW)]));
    let step = run.step(submitted(0, brief(BRIEF, 124_968)));
    assert!(step.outputs.is_empty(), "{:?}", step.outputs);
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} needs about 42000 tokens and the largest core allowed here takes 29491"
    );
}

#[test]
fn every_variable_of_the_line_is_named() {
    let mut run = Run::new(kernel(&[("a", WINDOW)]));
    let lengths = [("new", 60_000), ("old", 64_968)];
    run.step(submitted(0, job_of(TWO, &lengths, &["new", "old"])));
    assert_eq!(
        failure(&run, 0),
        "line 5: {old} and {new} need about 42000 tokens and the largest core allowed here takes 29491"
    );
}

#[test]
fn a_confidential_value_does_not_say_its_size() {
    for public in [vec![], vec!["old"]] {
        let mut run = Run::new(kernel(&[("a", WINDOW)]));
        let lengths = [("new", 124_968), ("old", 10)];
        let step = run.step(submitted(0, job_of(TWO, &lengths, &public)));
        assert!(step.outputs.is_empty());
        assert_eq!(
            failure(&run, 0),
            "line 5: {old} and {new} do not fit in any core allowed here"
        );
    }
    let mut run = Run::new(kernel(&[("a", WINDOW)]));
    run.step(submitted(0, job_of(BRIEF, &[("report", 124_968)], &[])));
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} does not fit in any core allowed here"
    );
}

#[test]
fn a_step_without_variables_names_itself() {
    let source = format!(
        "Program brief\n\nSum up {}, into summary\nReturn summary\n",
        "x".repeat(20_000)
    );
    let mut run = Run::new(kernel(&[("a", 4_096)]));
    run.step(submitted(0, JobSpec::new(compile(&source).unwrap())));
    assert_eq!(
        failure(&run, 0),
        "line 3: this step needs about 7000 tokens and the largest core allowed here takes 3072"
    );
}

#[test]
fn a_need_barely_over_the_room_is_not_rounded_below_it() {
    let mut run = Run::new(kernel(&[("a", 2_100)]));
    run.step(submitted(0, brief(BRIEF, 3_400)));
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} needs about 1492 tokens and the largest core allowed here takes 1076"
    );
}

#[test]
fn a_core_that_may_not_see_the_value_does_not_count_as_allowed() {
    let mut wide = core("wide", 1);
    wide.context_window = 200_000;
    wide.max_confidentiality = Confidentiality::Public;
    let mut narrow = core("narrow", 1);
    narrow.context_window = WINDOW;
    let build = || {
        Setup {
            cores: vec![narrow.clone(), wide.clone()],
            ..Setup::default()
        }
        .build()
    };
    let mut run = Run::new(build());
    let step = run.step(submitted(0, brief(BRIEF, 124_968)));
    assert_eq!(cores_used(&step), ["wide"]);
    let mut run = Run::new(build());
    let step = run.step(submitted(0, job_of(BRIEF, &[("report", 124_968)], &[])));
    assert!(step.outputs.is_empty());
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} does not fit in any core allowed here"
    );
}

#[test]
fn a_core_that_refuses_a_prompt_by_its_size_does_not_get_it_again() {
    for source in [BRIEF, READER] {
        let mut run = Run::new(kernel(&[("a", 16_000), ("b", 200_000)]));
        let step = run.step(submitted(0, brief(source, 20_000)));
        assert_eq!(cores_used(&step), ["a"]);
        let step = run.step(refused(0, 0));
        assert_eq!(cores_used(&step), ["b"]);
        assert!(run.kernel.core_online(&CoreId::new("a")).unwrap());
        let step = run.step(refused(0, 1));
        assert!(cores_used(&step).is_empty());
        assert!(is_too_long(&run, 0));
    }
}

#[test]
fn a_prompt_refused_everywhere_fails_and_says_why() {
    let mut run = Run::new(kernel(&[("a", WINDOW)]));
    run.step(submitted(0, brief(BRIEF, MEASURED_LENGTH)));
    let step = run.step(refused(0, 0));
    assert!(cores_used(&step).is_empty());
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} needs more than 32768 tokens and the largest core allowed here takes 29491"
    );
}

#[test]
fn a_core_that_takes_less_than_it_says_never_gets_the_same_prompt_twice() {
    let mut run = Run::new(kernel(&[("a", 100_000)]));
    run.step(submitted(0, brief(BRIEF, 40_000)));
    let step = run.step(refused(0, 0));
    assert!(cores_used(&step).is_empty());
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} needs more than 100000 tokens and the largest core allowed here takes 90000"
    );
}

#[test]
fn a_branch_that_does_not_fit_lets_the_others_finish() {
    let mut run = Run::new(kernel(&[("a", WINDOW)]));
    let lengths = [("report", 124_968), ("note", 100)];
    let step = run.step(submitted(
        0,
        job_of(BRANCHES, &lengths, &["report", "note"]),
    ));
    assert_eq!(cores_used(&step), ["a", "a"]);
    assert!(is_too_long(&run, 1));
    assert!(run.kernel.job_end(JobId(0)).is_none());
    run.step(answered(0, 0, 100));
    assert!(run.kernel.job_end(JobId(0)).is_none());
    let step = run.step(answered(2, 1, 100));
    let ended: Vec<(u32, bool)> = step
        .trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::InstructionEnded { line, ok, .. } => Some((*line, *ok)),
            _ => None,
        })
        .collect();
    assert_eq!(ended, [(6, true), (7, false), (8, true)]);
    assert_eq!(
        failure(&run, 0),
        "line 7: {report} needs about 42000 tokens and the largest core allowed here takes 29491"
    );
}

#[test]
fn a_core_that_lacks_what_the_job_requires_does_not_count_as_allowed() {
    let mut wide = core("wide", 1);
    wide.context_window = 200_000;
    let mut seer = core("seer", 1);
    seer.context_window = WINDOW;
    seer.features.push(Feature::new("vision"));
    let setup = Setup {
        cores: vec![seer, wide],
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    run.step(submitted(
        0,
        JobSpec {
            requires: vec![Feature::new("vision")],
            ..brief(BRIEF, 124_968)
        },
    ));
    assert_eq!(
        failure(&run, 0),
        "line 4: {report} needs about 42000 tokens and the largest core allowed here takes 29491"
    );
}

#[test]
fn a_secret_that_no_core_with_the_required_feature_takes_is_a_leak_and_not_a_size() {
    let mut open_eyes = core("open_eyes", 1);
    open_eyes.max_confidentiality = Confidentiality::Public;
    open_eyes.features.push(Feature::new("vision"));
    let setup = Setup {
        cores: vec![open_eyes, core("private", 1)],
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    let step = run.step(submitted(
        0,
        JobSpec {
            requires: vec![Feature::new("vision")],
            ..job_of(BRIEF, &[("report", 4)], &[])
        },
    ));
    assert!(step.outputs.is_empty(), "{:?}", step.outputs);
    assert_eq!(
        run.state(0),
        ProcessState::Failed(FailReason::NoPermittedCore)
    );
    assert!(step.trace.iter().any(|event| matches!(
        event,
        TraceEvent::LeakBlocked { tool, .. } if tool == "generate"
    )));
    let causes: Vec<BlockCause> = run
        .kernel
        .job_blocks(JobId(0))
        .into_iter()
        .map(|block| block.cause)
        .collect();
    assert_eq!(causes, [BlockCause::Leak]);
}

#[test]
fn a_repair_leaves_the_core_where_the_conversation_stopped_fitting() {
    let mut run = Run::new(kernel(&[("narrow", WINDOW), ("wide", 200_000)]));
    let step = run.step(submitted(0, brief(BRIEF, 88_000)));
    assert_eq!(cores_used(&step), ["narrow"]);
    let prose = "x".repeat(1_500);
    let step = run.step(completed(0, 0, Some(&prose), Vec::new(), 20_000));
    assert_eq!(cores_used(&step), ["wide"]);
}

#[test]
fn a_repair_that_still_fits_stays_in_its_core() {
    let mut run = Run::new(kernel(&[("narrow", WINDOW), ("wide", 200_000)]));
    run.step(submitted(0, brief(BRIEF, 500)));
    let step = run.step(completed(0, 0, Some("prose"), Vec::new(), 500));
    assert_eq!(cores_used(&step), ["narrow"]);
}

#[test]
fn a_discarded_turn_does_not_count_the_calls_that_never_ran() {
    let mut run = Run::new(kernel(&[("narrow", WINDOW), ("wide", 200_000)]));
    run.step(submitted(0, brief(BRIEF, MEASURED_LENGTH)));
    run.step(answered(0, 0, 30_000));
    let usage = run.kernel.job_usage(JobId(0));
    assert_eq!((usage.turns, usage.calls), (1, 0));
    run.step(answered(0, 1, 30_000));
    let usage = run.kernel.job_usage(JobId(0));
    assert_eq!((usage.turns, usage.calls), (2, 1));
}
