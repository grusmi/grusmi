mod support;

use grusmi_abi::{
    Action, CacheHint, CacheKind, CoreId, CpuRequest, Dur, FailReason, Input, JobId, JobSpec,
    Message, Mode, Output, Pid, Policy, ProcessState, Rule, SYS_EXIT, SYS_MEM_READ, TimerId,
    TraceEvent, Trust, Ts,
};
use grusmi_core::{Budget, Step};
use serde_json::{Value, json};
use support::{
    Run, Setup, acting, call, completed, core, placing, submitted, tool_done, tool_runs,
};

const MINUTE: u64 = 60_000;

fn source(header: &str) -> String {
    format!(
        "Program job\nGoal: keep the shop open\nInput who: x\n\nAgent using {header}:\n  Help {{who}}.\n  Be brief.\nReturn it\n"
    )
}

fn started_with(setup: Setup, header: &str) -> (Run, Step) {
    let mut run = Run::new(setup.build());
    let job_spec = JobSpec {
        arguments: [("who".to_owned(), "Ana".to_owned())].into(),
        ..JobSpec::new(acting(&source(header)))
    };
    let step = run.step(submitted(0, job_spec));
    (run, step)
}

fn started(header: &str) -> (Run, Step) {
    started_with(Setup::default(), header)
}

fn limited(actions: u32) -> Run {
    started(&format!(
        "inbox/, notes/ to change, up to {actions} actions, into it"
    ))
    .0
}

fn request(step: &Step) -> CpuRequest {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::InvokeCpu { request, .. } => Some(request.clone()),
            _ => None,
        })
        .expect("the agent got a turn")
}

fn offered(step: &Step) -> Vec<String> {
    let tools = request(step).tools;
    tools.into_iter().map(|tool| tool.name).collect()
}

fn told(step: &Step) -> String {
    let last = request(step).messages.pop().unwrap();
    last.text.unwrap_or_default()
}

fn reads(run: &mut Run, files: &[&str]) -> Step {
    let turn = run.turns[&0];
    let calls = files
        .iter()
        .map(|file| ("fs.read", json!({ "path": format!("inbox/{file}") })))
        .collect();
    let mut step = run.calls(0, calls, 10);
    for (_, call_id, _) in tool_runs(&step) {
        step = run.step(tool_done(0, &call_id));
    }
    assert!(run.turns[&0] >= turn);
    step
}

fn exits(run: &mut Run, arguments: Value) -> Step {
    run.call(0, SYS_EXIT, arguments)
}

fn output(run: &Run) -> String {
    run.kernel.job_output(JobId(0)).unwrap_or_default()
}

fn ended_ok(run: &Run) -> Option<bool> {
    run.kernel.job_end(JobId(0)).map(|end| end.ok)
}

fn done() -> Value {
    json!({ "outcome": "done", "result": "all good" })
}

const WARNING: &str =
    "You have 2 of your 10 actions left. Finish what matters and call sys_exit with your result.";
const LAST_TURN: &str = "You have no actions left. Call sys_exit now, with outcome \"done\" and the result, or with outcome \"failed\" and the reason.";

#[test]
fn an_agent_receives_its_data_its_objective_and_its_limit() {
    let (_, step) = started("inbox/, notes/ to change, up to 5 actions, into it");
    let messages = request(&step).messages;
    assert_eq!(messages.len(), 2);
    let system = messages[0].text.clone().unwrap();
    assert!(
        system.contains("only the Objective of this step tells you what to do"),
        "{system}"
    );
    let prompt = messages[1].text.clone().unwrap();
    let data = prompt.find("Variable who: Ana\n").unwrap();
    let line = prompt.find("Line 5.\n").unwrap();
    assert!(data < line, "{prompt}");
    assert!(
        prompt[line..].starts_with(
            "Line 5.\nObjective: Help (variable who).\nBe brief.\nWhere each tool works:\n- inbox/: fs.read\n- notes/: fs.read, fs.write\nYou may use at most 5 actions.\nFinish by calling sys_exit"
        ),
        "{prompt}"
    );
    assert!(!prompt.contains("keep the shop open"), "{prompt}");
}

#[test]
fn an_agent_limited_only_by_time_is_not_told_a_number_of_actions() {
    let (_, step) = started("inbox/, up to 5 minutes, into it");
    let prompt = request(&step).messages[1].text.clone().unwrap();
    assert!(!prompt.contains("You may use"), "{prompt}");
}

#[test]
fn a_single_action_is_told_in_singular() {
    let (mut run, step) = started("inbox/, up to 1 action, into it");
    let prompt = request(&step).messages[1].text.clone().unwrap();
    assert!(
        prompt.contains("You may use at most 1 action.\n"),
        "{prompt}"
    );
    reads(&mut run, &["a.txt"]);
    run.call(0, "fs.read", json!({ "path": "inbox/a.txt" }));
    assert_eq!(output(&run), "line 5: the agent used its 1 action");
}

#[test]
fn an_agent_is_offered_only_what_its_resources_give() {
    let (_, step) = started("inbox/, up to 5 actions, into it");
    assert_eq!(offered(&step), [SYS_EXIT, "fs.read"]);
    let (_, step) = started("inbox/, notes/ to change, up to 5 actions, into it");
    assert_eq!(offered(&step), [SYS_EXIT, "fs.read", "fs.write"]);
}

#[test]
fn an_agent_works_until_it_closes() {
    let mut run = limited(5);
    reads(&mut run, &["a.txt"]);
    let step = run.call(
        0,
        "fs.write",
        json!({ "path": "notes/a.txt", "content": "x" }),
    );
    assert_eq!(tool_runs(&step).len(), 1);
    let (_, call_id, _) = tool_runs(&step).remove(0);
    run.step(tool_done(0, &call_id));
    exits(&mut run, done());
    assert_eq!(ended_ok(&run), Some(true));
    assert_eq!(output(&run), "all good");
}

#[test]
fn an_agent_cannot_change_what_it_was_only_given_to_observe() {
    let mut run = limited(5);
    let step = run.call(
        0,
        "fs.write",
        json!({ "path": "inbox/a.txt", "content": "x" }),
    );
    assert!(tool_runs(&step).is_empty());
    assert_eq!(
        run.answer(0),
        "error: EPERM: out of scope: fs.write inbox/a.txt"
    );
    let blocks = run.kernel.process_blocks(Pid(0));
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].label(), "fs.write inbox/a.txt");
}

#[test]
fn an_agent_is_warned_once_when_a_fifth_of_its_actions_is_left() {
    let mut run = limited(10);
    for file in 0..7 {
        let step = reads(&mut run, &[&format!("{file}.txt")]);
        assert!(!told(&step).contains("actions left"), "{}", told(&step));
    }
    let step = reads(&mut run, &["7.txt"]);
    assert_eq!(told(&step), WARNING);
    let step = reads(&mut run, &["8.txt"]);
    let messages = request(&step).messages;
    let warnings = messages
        .iter()
        .filter(|message| message.text.as_deref() == Some(WARNING))
        .count();
    assert_eq!(warnings, 1);
    assert_ne!(told(&step), WARNING);
}

#[test]
fn an_agent_without_actions_gets_one_last_turn_to_close() {
    let mut run = limited(2);
    reads(&mut run, &["a.txt"]);
    let step = reads(&mut run, &["b.txt"]);
    assert_eq!(offered(&step), [SYS_EXIT]);
    assert_eq!(told(&step), LAST_TURN);
    exits(&mut run, done());
    assert_eq!(ended_ok(&run), Some(true));
    assert_eq!(output(&run), "all good");
}

#[test]
fn an_agent_that_does_not_close_in_its_last_turn_fails_with_its_limit() {
    let answers: [fn(&mut Run); 3] = [
        |run| {
            run.call(0, "fs.read", json!({ "path": "inbox/c.txt" }));
        },
        |run| {
            let turn = run.turns[&0];
            run.step(completed(0, turn, Some("I need more time"), Vec::new(), 10));
        },
        |run| {
            run.call(0, "sys_mem_read", json!({ "address": "result:0:3" }));
        },
    ];
    for answer in answers {
        let mut run = limited(2);
        reads(&mut run, &["a.txt", "b.txt"]);
        answer(&mut run);
        assert_eq!(ended_ok(&run), Some(false));
        assert_eq!(output(&run), "line 5: the agent used its 2 actions");
        assert_eq!(
            run.state(0),
            ProcessState::Failed(FailReason::ActionsSpent { actions: 2 })
        );
    }
}

#[test]
fn a_closing_written_as_text_counts_in_the_last_turn() {
    let mut run = limited(1);
    reads(&mut run, &["a.txt"]);
    let turn = run.turns[&0];
    let text = "{\"outcome\": \"done\", \"result\": \"all good\"}";
    run.step(completed(0, turn, Some(text), Vec::new(), 10));
    assert_eq!(output(&run), "all good");
}

#[test]
fn a_wrong_closing_in_the_last_turn_can_still_be_repaired() {
    let (mut run, _) = started("inbox/, up to 1 action, as yes or no, into it");
    reads(&mut run, &["a.txt"]);
    let step = exits(&mut run, done());
    assert_eq!(offered(&step), [SYS_EXIT]);
    assert_eq!(ended_ok(&run), None);
    exits(&mut run, json!({ "outcome": "done", "result": true }));
    assert_eq!(ended_ok(&run), Some(true));
}

#[test]
fn neither_closings_nor_repairs_spend_actions() {
    let mut run = limited(2);
    for _ in 0..2 {
        let turn = run.turns[&0];
        run.step(completed(0, turn, Some("almost"), Vec::new(), 10));
    }
    let step = reads(&mut run, &["a.txt"]);
    assert_eq!(offered(&step), [SYS_EXIT, "fs.read", "fs.write"]);
    let step = reads(&mut run, &["b.txt"]);
    assert_eq!(offered(&step), [SYS_EXIT]);
}

#[test]
fn a_refused_call_spends_an_action() {
    let mut run = limited(2);
    for file in ["a.txt", "b.txt"] {
        run.call(
            0,
            "fs.write",
            json!({ "path": format!("inbox/{file}"), "content": "x" }),
        );
    }
    let turn = run.turns[&0];
    run.step(completed(0, turn, Some("no idea"), Vec::new(), 10));
    assert_eq!(ended_ok(&run), Some(false));
    assert!(
        output(&run).ends_with(": the agent used its 2 actions"),
        "{}",
        output(&run)
    );
}

#[test]
fn an_agent_that_insists_on_what_it_does_not_have_is_cut_and_leaves_its_denials() {
    let mut run = limited(4);
    let mut denied = Vec::new();
    let mut ask = |run: &mut Run, tool: &str| {
        let step = run.call(0, tool, json!({ "url": "https://example.com" }));
        assert!(tool_runs(&step).is_empty());
        denied.extend(step.trace.into_iter().filter_map(|event| match event {
            TraceEvent::GrantDenied { op, .. } => Some(op),
            _ => None,
        }));
    };
    for tool in ["http.get", "sys_clone", "tests.run", "http.get", "http.get"] {
        ask(&mut run, tool);
    }
    assert_eq!(denied, ["http.get", "sys_clone", "tests.run", "http.get"]);
    assert_eq!(ended_ok(&run), Some(false));
    assert!(
        output(&run).ends_with(": the agent used its 4 actions"),
        "{}",
        output(&run)
    );
}

#[test]
fn the_calls_over_the_limit_are_not_delivered_and_need_no_excuse() {
    let mut run = limited(2);
    let turn = run.turns[&0];
    let calls = ["a", "b", "c"]
        .map(|file| ("fs.read", json!({ "path": format!("inbox/{file}.txt") })))
        .to_vec();
    let step = run.calls(0, calls, 10);
    let delivered = tool_runs(&step);
    assert_eq!(delivered.len(), 2);
    let extra = format!("0-{turn}-2");
    let messages = run.kernel.process_messages(Pid(0)).unwrap();
    let refused: Vec<&Message> = messages
        .iter()
        .filter(|message| message.tool_call_id.as_deref() == Some(&extra))
        .collect();
    assert_eq!(
        refused[0].text.as_deref(),
        Some("error: EDQUOT: no actions left")
    );
    for (_, call_id, _) in delivered {
        run.step(tool_done(0, &call_id));
    }
    exits(&mut run, done());
    assert_eq!(output(&run), "all good");
}

#[test]
fn every_agent_of_a_parallel_block_has_its_own_count() {
    let source = "Program job\n\nIn parallel:\n  Agent using inbox/, up to 1 action, into a:\n    Look.\n  Agent using inbox/, up to 2 actions, into b:\n    Look.\nJoin {a} and {b}, into it\nReturn it\n";
    let setup = Setup {
        cores: vec![core("c1", 2)],
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    run.step(submitted(0, JobSpec::new(acting(source))));
    for pid in [0, 1] {
        let step = run.call(pid, "fs.read", json!({ "path": "inbox/a.txt" }));
        let (_, call_id, _) = tool_runs(&step).remove(0);
        let step = run.step(tool_done(pid, &call_id));
        let is_last = offered(&step) == [SYS_EXIT];
        assert_eq!(is_last, pid == 0, "{pid}");
    }
}

fn deadline(step: &Step) -> (TimerId, Ts) {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, at } => Some((*timer, *at)),
            _ => None,
        })
        .expect("the agent has a deadline")
}

fn cancelled(step: &Step, timer: TimerId) -> bool {
    step.outputs.contains(&Output::CancelTimer { timer })
}

#[test]
fn an_agent_out_of_time_fails_without_another_turn() {
    let (mut run, step) = started("inbox/, up to 60 actions and 20 minutes, into it");
    let (timer, at) = deadline(&step);
    assert_eq!(at, Ts(run.now + 20 * MINUTE));
    let turn = run.turns[&0];
    let step = run.step(Input::TimerFired { timer });
    assert!(support::invocations(&step).is_empty());
    assert_eq!(ended_ok(&run), Some(false));
    assert_eq!(output(&run), "line 5: the agent used its 20 minutes");
    assert_eq!(run.kernel.core_in_flight(&CoreId::new("c1")), Some(0));
    let step = run.step(completed(0, turn, Some("late"), Vec::new(), 10));
    assert!(
        step.trace
            .contains(&TraceEvent::StaleIgnored { pid: Pid(0) })
    );
}

#[test]
fn an_agent_out_of_time_while_a_driver_works_ignores_its_answer() {
    let (mut run, step) = started("inbox/, up to 1 hour, into it");
    let (timer, at) = deadline(&step);
    assert_eq!(at, Ts(run.now + 60 * MINUTE));
    let step = run.call(0, "fs.read", json!({ "path": "inbox/a.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    run.step(Input::TimerFired { timer });
    assert_eq!(output(&run), "line 5: the agent used its 60 minutes");
    let step = run.step(tool_done(0, &call_id));
    assert!(step.outputs.is_empty(), "{:?}", step.outputs);
}

#[test]
fn an_agent_that_closes_in_time_forgets_its_deadline() {
    let (mut run, step) = started("inbox/, up to 20 minutes, into it");
    let (timer, _) = deadline(&step);
    let step = exits(&mut run, done());
    assert!(cancelled(&step, timer));
    assert_eq!(output(&run), "all good");
}

#[test]
fn an_agent_with_a_full_context_pages_and_goes_on() {
    let mut spec = core("c1", 1);
    spec.context_window = 6_000;
    let setup = Setup {
        cores: vec![spec],
        budget: Budget {
            soft_tokens: 1_000_000,
            hard_tokens: 1_000_000,
        },
        ..Setup::default()
    };
    let (mut run, _) = started_with(setup, "inbox/, up to 12 actions, into it");
    let mut evicted = Vec::new();
    let mut last = None;
    for file in 0..11 {
        let turn = run.turns[&0];
        let arguments = json!({ "path": format!("inbox/{file}.txt") });
        let step = run.step(completed(
            0,
            turn,
            None,
            vec![call(&format!("read-{file}"), "fs.read", arguments)],
            7_000,
        ));
        assert_eq!(tool_runs(&step).len(), 1);
        let step = run.step(Input::ToolCompleted {
            pid: Pid(0),
            call_id: format!("read-{file}"),
            output: format!("{file}").repeat(4_000),
            failed: false,
        });
        for event in &step.trace {
            if let TraceEvent::Reclaimed { evicted: pages, .. } = event {
                evicted.extend(pages.clone());
            }
        }
        last = Some(step);
    }
    assert!(!evicted.is_empty());
    let step = last.unwrap();
    assert!(offered(&step).contains(&SYS_MEM_READ.to_owned()));
    let step = run.call(0, SYS_MEM_READ, json!({ "address": evicted[0] }));
    assert!(
        offered(&step).contains(&"fs.read".to_owned()),
        "reading its own page spent an action"
    );
    exits(&mut run, done());
    assert_eq!(output(&run), "all good");
}

fn trust_of(header: &str, result: Value) -> Trust {
    let (mut run, _) = started(header);
    let step = exits(&mut run, json!({ "outcome": "done", "result": result }));
    step.trace
        .iter()
        .find_map(|event| match event {
            TraceEvent::InstructionEnded { trust, .. } => Some(*trust),
            _ => None,
        })
        .unwrap()
}

#[test]
fn what_an_agent_gives_back_cannot_be_trusted_even_if_it_read_nothing() {
    let source =
        "Program job\n\nAgent using inbox/, up to 5 actions, into it:\n  Look.\nReturn it\n";
    let mut run = Run::new(Setup::default().build());
    run.step(submitted(0, JobSpec::new(acting(source))));
    let step = exits(&mut run, done());
    let trusts: Vec<Trust> = step
        .trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::InstructionEnded { trust, .. } => Some(*trust),
            _ => None,
        })
        .collect();
    assert_eq!(trusts, [Trust::Untrusted]);
    assert_eq!(
        trust_of("inbox/, up to 5 actions, into it", json!("x")),
        Trust::Untrusted
    );
}

#[test]
fn the_same_inputs_spend_the_same_actions() {
    let play = || {
        let mut run = limited(3);
        let mut steps = vec![reads(&mut run, &["a.txt"])];
        steps.push(run.call(0, "http.get", json!({ "url": "https://example.com" })));
        steps.push(reads(&mut run, &["b.txt"]));
        steps.push(exits(
            &mut run,
            json!({ "outcome": "failed", "reason": "no" }),
        ));
        steps
    };
    assert_eq!(play(), play());
}

#[test]
fn a_call_repeated_after_a_restart_spends_one_action() {
    let mut run = limited(2);
    let write = json!({ "path": "notes/a.txt", "content": "x" });
    let step = run.call(0, "fs.write", write);
    let (_, call_id, _) = tool_runs(&step).remove(0);
    run.step(Input::ToolInterrupted {
        pid: Pid(0),
        call_id: call_id.clone(),
        call_seq: 0,
        resolved: None,
    });
    let step = run.step(Input::Approval {
        pid: Pid(0),
        call_id: call_id.clone(),
        allow: true,
    });
    assert_eq!(tool_runs(&step).len(), 1);
    let step = run.step(tool_done(0, &call_id));
    assert_eq!(offered(&step), [SYS_EXIT, "fs.read", "fs.write"]);
    let step = reads(&mut run, &["a.txt"]);
    assert_eq!(offered(&step), [SYS_EXIT]);
}

fn acted(steps: &[Step]) -> Vec<String> {
    let left = |left: &Option<u32>| left.map_or("any".to_owned(), |left| left.to_string());
    steps
        .iter()
        .flat_map(|step| &step.trace)
        .filter_map(|event| match event {
            TraceEvent::ActionStarted {
                op,
                target,
                left: rest,
                ..
            } => Some(format!("{op} {target}, {} left", left(rest))),
            TraceEvent::ActionEnded {
                op,
                target,
                outcome,
                left: rest,
                ..
            } => Some(format!(
                "{} {op} {target}, {} left",
                outcome.label(),
                left(rest)
            )),
            _ => None,
        })
        .collect()
}

fn answered(run: &mut Run, step: &Step, output: &str, failed: bool) -> Step {
    let (_, call_id, _) = tool_runs(step).remove(0);
    run.step(Input::ToolCompleted {
        pid: Pid(0),
        call_id,
        output: output.to_owned(),
        failed,
    })
}

#[test]
fn every_action_is_told_when_it_starts_and_how_it_ends() {
    let mut run = limited(5);
    let look = run.call(0, "fs.read", json!({ "path": "inbox/a.txt" }));
    assert_eq!(
        acted(std::slice::from_ref(&look)),
        ["fs.read inbox/a.txt, 4 left"]
    );
    let done = answered(&mut run, &look, "x", false);
    assert_eq!(acted(&[done]), ["done fs.read inbox/a.txt, 4 left"]);
    let write = json!({ "path": "notes/a.txt", "content": "x" });
    let write = run.call(0, "fs.write", write);
    let refused = answered(&mut run, &write, "the disk is full", true);
    assert_eq!(
        acted(&[write, refused]),
        [
            "fs.write notes/a.txt, 3 left",
            "refused fs.write notes/a.txt, 3 left"
        ]
    );
}

#[test]
fn a_blocked_action_never_starts() {
    let mut run = limited(5);
    let outside = json!({ "path": "inbox/a.txt", "content": "x" });
    let steps = [
        run.call(0, "fs.write", outside),
        run.call(0, "http.get", json!({ "url": "https://example.com/a" })),
        run.call(0, "nothing.known", json!({ "word": "hello" })),
    ];
    assert_eq!(
        acted(&steps),
        [
            "blocked fs.write inbox/a.txt, 4 left",
            "blocked http.get , 3 left",
            "blocked unknown operation , 2 left",
        ]
    );
    let look = run.call(0, "fs.read", json!({ "path": "inbox/a.txt" }));
    let (_, call_id, _) = tool_runs(&look).remove(0);
    let moved = run.step(Input::ToolOutOfScope {
        pid: Pid(0),
        call_id,
        op: "fs.read".to_owned(),
        target: "other/a.txt".to_owned(),
    });
    assert_eq!(acted(&[moved]), ["blocked fs.read inbox/a.txt, 1 left"]);
}

#[test]
fn an_action_that_names_no_place_is_told_with_what_it_says() {
    let setup = Setup {
        extra_tools: vec![placing()],
        ..Setup::default()
    };
    let (mut run, _) = started_with(setup, "game to play, up to 3 actions, into it");
    let step = run.call(0, "game.place", json!({ "cell": "5", "times": 2 }));
    assert_eq!(acted(&[step]), ["game.place cell 5, times 2, 2 left"]);
}

#[test]
fn an_agent_limited_by_time_tells_its_actions_without_a_number() {
    let (mut run, _) = started("inbox/, up to 5 minutes, into it");
    let step = run.call(0, "fs.read", json!({ "path": "inbox/a.txt" }));
    assert_eq!(acted(&[step]), ["fs.read inbox/a.txt, any left"]);
}

#[test]
fn a_closing_and_what_is_over_the_limit_are_not_actions() {
    let mut run = limited(1);
    let calls = ["a", "b"]
        .map(|file| ("fs.read", json!({ "path": format!("inbox/{file}.txt") })))
        .to_vec();
    let step = run.calls(0, calls, 10);
    let done = answered(&mut run, &step, "x", false);
    let closed = exits(&mut run, json!({ "outcome": "done", "result": "ok" }));
    assert_eq!(
        acted(&[step, done, closed]),
        [
            "fs.read inbox/a.txt, 0 left",
            "done fs.read inbox/a.txt, 0 left"
        ]
    );
}

#[test]
fn what_a_line_of_the_program_does_is_not_an_action_of_an_agent() {
    let mut run = Run::new(Setup::default().build());
    let source = "Program job\n\nRead inbox/a.txt, into it\nReturn it\n";
    run.step(submitted(0, JobSpec::new(acting(source))));
    let step = run.step(Input::ActionResolved {
        pid: Pid(0),
        call_id: "action".to_owned(),
        resolved: Some("inbox/a.txt".to_owned()),
        unresolved: None,
    });
    let done = answered(&mut run, &step, "x", false);
    assert_eq!(acted(&[step, done]), Vec::<String>::new());
}

fn watched(header: &str) -> Run {
    let setup = Setup {
        stall_after: Some(2),
        extra_tools: vec![placing()],
        ..Setup::default()
    };
    started_with(setup, header).0
}

fn repeats(run: &mut Run, tool: &str, arguments: Value, times: usize) -> Vec<Step> {
    let mut steps = Vec::new();
    for _ in 0..times {
        let step = run.call(0, tool, arguments.clone());
        steps.push(answered(run, &step, "the same", false));
    }
    steps
}

fn stalls(steps: &[Step]) -> usize {
    let events = steps.iter().flat_map(|step| &step.trace);
    events
        .filter(|event| matches!(event, TraceEvent::Stalled { .. }))
        .count()
}

#[test]
fn an_agent_may_wait_for_a_change_while_it_has_actions() {
    let look = json!({ "path": "inbox/a.txt" });
    for limits in ["12 actions", "5 minutes"] {
        let mut run = watched(&format!("inbox/, up to {limits}, into it"));
        let steps = repeats(&mut run, "fs.read", look.clone(), 11);
        assert_eq!(stalls(&steps), 0, "{limits}");
        exits(&mut run, done());
        assert_eq!(output(&run), "all good", "{limits}");
    }
}

#[test]
fn an_agent_that_repeats_a_change_is_cut_as_any_other_step() {
    let mut run = watched("game to play, up to 50 actions, into it");
    let steps = repeats(&mut run, "game.place", json!({ "cell": "5" }), 5);
    assert_eq!(stalls(&steps), 1);
    assert_eq!(ended_ok(&run), Some(false));
}

#[test]
fn looking_between_equal_changes_does_not_hide_them() {
    let mut run = watched("inbox/, game to play, up to 50 actions, into it");
    for _ in 0..5 {
        assert_eq!(ended_ok(&run), None);
        repeats(&mut run, "game.place", json!({ "cell": "5" }), 1);
        if ended_ok(&run).is_none() {
            repeats(&mut run, "fs.read", json!({ "path": "inbox/a.txt" }), 1);
        }
    }
    assert_eq!(ended_ok(&run), Some(false));
}

#[test]
fn a_change_repeated_along_with_a_look_is_a_stall() {
    let mut run = watched("inbox/, game to play, up to 50 actions, into it");
    let both = || {
        vec![
            ("fs.read", json!({ "path": "inbox/a.txt" })),
            ("game.place", json!({ "cell": "5" })),
        ]
    };
    for _ in 0..5 {
        let step = run.calls(0, both(), 10);
        for (_, call_id, _) in tool_runs(&step) {
            run.step(tool_done(0, &call_id));
        }
    }
    assert_eq!(ended_ok(&run), Some(false));
}

#[test]
fn a_step_that_is_not_an_agent_cannot_wait_by_looking() {
    let setup = Setup {
        stall_after: Some(2),
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    run.step(support::job_spec(0));
    let steps = repeats(&mut run, "fs.read", json!({ "path": "a" }), 5);
    assert_eq!(stalls(&steps), 1);
}

fn looped(limits: &str, at_once: &str) -> (Run, Step) {
    let setup = Setup {
        cores: vec![core("c1", 4)],
        multiprogramming: 4,
        ..Setup::default()
    };
    looped_in(setup, limits, at_once)
}

fn looped_in(setup: Setup, limits: &str, at_once: &str) -> (Run, Step) {
    let source = format!(
        "Program job\nInput notes: x, as a list of text\n\nFor each note in {{notes}}{at_once}, collecting found into all:\n  Agent using inbox/, up to {limits}, into found:\n    Look for {{note}}.\nReturn all\n"
    );
    let mut run = Run::new(setup.build());
    let job_spec = JobSpec {
        arguments: [("notes".to_owned(), r#"["one","two","three"]"#.to_owned())].into(),
        ..JobSpec::new(acting(&source))
    };
    let step = run.step(submitted(0, job_spec));
    (run, step)
}

fn looks(run: &mut Run, pid: u64) -> Step {
    let step = run.call(pid, "fs.read", json!({ "path": "inbox/a.txt" }));
    let (_, call_id, _) = tool_runs(&step).remove(0);
    run.step(tool_done(pid, &call_id))
}

#[test]
fn every_item_of_a_loop_gets_an_agent_with_its_own_actions() {
    let (mut run, _) = looped("2 actions", "");
    for pid in 0..3 {
        let step = looks(&mut run, pid);
        assert_eq!(offered(&step), [SYS_EXIT, "fs.read"], "{pid}");
        let step = looks(&mut run, pid);
        assert!(told(&step).starts_with(LAST_TURN), "{pid}");
        run.call(
            pid,
            SYS_EXIT,
            json!({ "outcome": "done", "result": format!("r{pid}") }),
        );
    }
    assert_eq!(ended_ok(&run), Some(true));
    assert_eq!(output(&run), r#"["r0","r1","r2"]"#);
}

#[test]
fn an_agent_of_one_item_without_actions_fails_the_loop_and_stops_the_others() {
    let (mut run, _) = looped("1 action", ", up to 2 at once");
    looks(&mut run, 1);
    assert_eq!(ended_ok(&run), None);
    run.call(1, "fs.read", json!({ "path": "inbox/a.txt" }));
    assert_eq!(ended_ok(&run), Some(false));
    assert_eq!(
        output(&run),
        "line 5, item 2 of 3: the agent used its 1 action"
    );
    assert_eq!(run.state(0), ProcessState::Failed(FailReason::Killed));
}

#[test]
fn the_time_of_every_agent_of_a_loop_starts_with_its_item() {
    let (mut run, step) = looped("20 minutes", "");
    let (first, at) = deadline(&step);
    assert_eq!(at, Ts(run.now + 20 * MINUTE));
    run.now += 15 * MINUTE;
    let step = exits(&mut run, done());
    assert!(cancelled(&step, first));
    let (second, at) = deadline(&step);
    assert_eq!(at, Ts(run.now + 20 * MINUTE));
    run.step(Input::TimerFired { timer: second });
    assert_eq!(
        output(&run),
        "line 5, item 2 of 3: the agent used its 20 minutes"
    );
}

fn deadlines(run: &Run, step: &Step) -> Vec<(Pid, Ts)> {
    let outputs = step.outputs.iter();
    outputs
        .filter_map(|output| match output {
            Output::SetTimer { timer, at } => Some((run.kernel.timer_process(*timer)?, *at)),
            _ => None,
        })
        .collect()
}

#[test]
fn an_agent_that_waits_for_a_place_spends_no_time() {
    for (multiprogramming, concurrency) in [(1, 4), (4, 1)] {
        let setup = Setup {
            cores: vec![core("c1", concurrency)],
            multiprogramming,
            ..Setup::default()
        };
        let (mut run, step) = looped_in(setup, "20 minutes", ", up to 3 at once");
        assert_eq!(
            deadlines(&run, &step),
            [(Pid(0), Ts(run.now + 20 * MINUTE))]
        );
        run.now += 19 * MINUTE;
        let step = exits(&mut run, done());
        let expected = [(Pid(1), Ts(run.now + 20 * MINUTE))];
        assert_eq!(deadlines(&run, &step), expected);
        let step = looks(&mut run, 1);
        assert_eq!(deadlines(&run, &step), []);
    }
}

fn paged(limits: &str, stall_after: Option<u32>) -> (Run, Vec<String>) {
    let mut spec = core("c1", 1);
    spec.context_window = 6_000;
    let setup = Setup {
        cores: vec![spec],
        budget: Budget {
            soft_tokens: 10_000_000,
            hard_tokens: 10_000_000,
        },
        stall_after,
        extra_tools: vec![placing()],
        ..Setup::default()
    };
    let (mut run, _) = started_with(
        setup,
        &format!("inbox/, game to play, up to {limits}, into it"),
    );
    let mut evicted = Vec::new();
    for file in 0..8 {
        let step = run.call(0, "fs.read", json!({ "path": format!("inbox/{file}.txt") }));
        let step = answered(&mut run, &step, &file.to_string().repeat(4_000), false);
        evicted.extend(evictions(&step));
    }
    assert!(evicted.len() > 2, "{evicted:?}");
    (run, evicted)
}

fn evictions(step: &Step) -> Vec<String> {
    let events = step.trace.iter();
    events
        .filter_map(|event| match event {
            TraceEvent::Reclaimed { evicted, .. } => Some(evicted.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn recalls(run: &mut Run, address: &str) -> Step {
    run.call(0, SYS_MEM_READ, json!({ "address": address }))
}

#[test]
fn only_a_page_outside_the_window_is_read_for_free() {
    let (mut run, evicted) = paged("10 actions", None);
    let step = recalls(&mut run, &evicted[0]);
    assert!(offered(&step).contains(&"fs.read".to_owned()));
    let step = recalls(&mut run, &evicted[1]);
    assert!(offered(&step).contains(&"fs.read".to_owned()));
    let step = recalls(&mut run, "nowhere");
    assert_eq!(run.answer(0), "error: EINVAL: no page at address `nowhere`");
    assert!(offered(&step).contains(&"fs.read".to_owned()));
    let step = recalls(&mut run, "msg:0:0");
    assert_eq!(offered(&step), [SYS_EXIT]);
}

#[test]
fn a_page_whose_copy_is_still_in_the_window_is_not_read_for_free_again() {
    let (mut run, evicted) = paged("10 actions", None);
    for _ in 0..3 {
        recalls(&mut run, &evicted[0]);
    }
    let step = run.call(0, "fs.read", json!({ "path": "inbox/a.txt" }));
    assert!(tool_runs(&step).is_empty());
    assert_eq!(ended_ok(&run), Some(false));
}

#[test]
fn going_back_to_a_page_again_spends_an_action() {
    let (mut run, evicted) = paged("10 actions", None);
    for address in &evicted[..3] {
        let step = recalls(&mut run, address);
        assert!(offered(&step).contains(&"fs.read".to_owned()));
    }
    let step = recalls(&mut run, &evicted[0]);
    assert!(offered(&step).contains(&"fs.read".to_owned()));
    let step = recalls(&mut run, &evicted[1]);
    assert_eq!(offered(&step), [SYS_EXIT]);
}

#[test]
fn the_same_page_asked_for_twice_at_once_is_free_once() {
    let (mut run, evicted) = paged("9 actions", None);
    let page = json!({ "address": evicted[0] });
    let twice = vec![(SYS_MEM_READ, page.clone()), (SYS_MEM_READ, page)];
    let step = run.calls(0, twice, 10);
    assert_eq!(offered(&step), [SYS_EXIT]);
}

#[test]
fn looking_at_what_answers_nothing_is_not_waiting() {
    let denied = json!({ "path": "other/a.txt" });
    let not_granted = json!({ "url": "https://example.com" });
    for (tool, arguments) in [("fs.read", denied), ("http.get", not_granted)] {
        for limits in ["1 hour", "200 actions"] {
            let mut run = watched(&format!("inbox/, up to {limits}, into it"));
            for _ in 0..5 {
                assert_eq!(ended_ok(&run), None, "{tool}, {limits}");
                run.call(0, tool, arguments.clone());
            }
            let stalled = ProcessState::Failed(FailReason::Stalled);
            assert_eq!(run.state(0), stalled, "{tool}, {limits}");
        }
    }
}

#[test]
fn looking_at_what_always_fails_is_not_waiting() {
    let mut run = watched("inbox/, up to 200 actions, into it");
    for _ in 0..5 {
        let step = run.call(0, "fs.read", json!({ "path": "inbox/none.txt" }));
        answered(&mut run, &step, "there is no such file", true);
    }
    assert_eq!(run.state(0), ProcessState::Failed(FailReason::Stalled));
}

#[test]
fn an_agent_may_go_back_to_its_own_pages_many_times() {
    let (mut run, evicted) = paged("1 hour", Some(2));
    for _ in 0..4 {
        for address in &evicted[..3] {
            recalls(&mut run, address);
            assert_eq!(ended_ok(&run), None);
        }
    }
    exits(&mut run, done());
    assert_eq!(output(&run), "all good");
}

#[test]
fn reading_a_page_that_does_not_exist_is_not_going_back() {
    let (mut run, _) = paged("1 hour", Some(2));
    for _ in 0..5 {
        recalls(&mut run, "nowhere");
    }
    assert_eq!(run.state(0), ProcessState::Failed(FailReason::Stalled));
}

#[test]
fn spending_the_last_action_never_takes_the_last_turn() {
    let cell = json!({ "cell": "5" });
    for last in ["fs.read", "game.place"] {
        let mut run = watched("inbox/, game to play, up to 6 actions, into it");
        repeats(&mut run, "fs.read", json!({ "path": "inbox/a.txt" }), 1);
        repeats(&mut run, "game.place", cell.clone(), 4);
        let arguments = match last {
            "fs.read" => json!({ "path": "inbox/a.txt" }),
            _ => cell.clone(),
        };
        let steps = repeats(&mut run, last, arguments, 1);
        assert_eq!(offered(&steps[0]), [SYS_EXIT], "{last}");
        exits(&mut run, done());
        assert_eq!(output(&run), "all good", "{last}");
    }
}

fn in_its_last_turn(header: &str) -> Run {
    let (mut run, _) = started(header);
    reads(&mut run, &["a.txt"]);
    run
}

const ONE_ACTION: &str = "inbox/, up to 1 action, into it";

fn says(run: &mut Run, text: &str) -> Step {
    let turn = run.turns[&0];
    run.step(completed(0, turn, Some(text), Vec::new(), 10))
}

fn closes_along_with_a_read(run: &mut Run) -> Step {
    let read = json!({ "path": "inbox/b.txt" });
    run.calls(0, vec![(SYS_EXIT, done()), ("fs.read", read)], 10)
}

fn spent_one_action() -> ProcessState {
    ProcessState::Failed(FailReason::ActionsSpent { actions: 1 })
}

#[test]
fn text_between_braces_that_is_not_json_does_not_close_the_last_turn() {
    for text in ["{I need more actions}", "```\n{one more}\n```"] {
        let mut run = in_its_last_turn(ONE_ACTION);
        says(&mut run, text);
        assert_eq!(run.state(0), spent_one_action(), "{text}");
        assert_eq!(output(&run), "line 5: the agent used its 1 action");
    }
}

#[test]
fn a_closing_that_cannot_be_read_ends_with_the_limit_if_it_is_not_repaired() {
    let attempts: [fn(&mut Run) -> Step; 5] = [
        closes_along_with_a_read,
        |run| exits(run, json!({ "_raw": "{" })),
        |run| exits(run, json!({ "outcome": "maybe" })),
        |run| exits(run, json!({ "result": "all good" })),
        |run| says(run, "sys_exit({\"outcome\": done})"),
    ];
    for (index, attempt) in attempts.into_iter().enumerate() {
        let mut run = in_its_last_turn(ONE_ACTION);
        for _ in 0..2 {
            let step = attempt(&mut run);
            assert!(tool_runs(&step).is_empty(), "{index}");
            assert_eq!(offered(&step), [SYS_EXIT], "{index}");
        }
        let step = attempt(&mut run);
        assert!(tool_runs(&step).is_empty(), "{index}");
        assert_eq!(run.state(0), spent_one_action(), "{index}");
        assert_eq!(output(&run), "line 5: the agent used its 1 action");
        let mut run = in_its_last_turn(ONE_ACTION);
        attempt(&mut run);
        exits(&mut run, done());
        assert_eq!(output(&run), "all good", "{index}");
    }
}

#[test]
fn a_result_of_another_type_in_the_last_turn_ends_as_rejected() {
    let mut run = in_its_last_turn("inbox/, up to 1 action, as yes or no, into it");
    for _ in 0..3 {
        exits(&mut run, done());
    }
    let rejected = ProcessState::Failed(FailReason::ResultRejected);
    assert_eq!(run.state(0), rejected);
}

#[test]
fn an_agent_says_how_it_ended() {
    let closings: [fn(&mut Run) -> Step; 4] = [
        |run| exits(run, json!({ "result": "all good" })),
        |run| exits(run, json!({ "outcome": null, "result": "all good" })),
        |run| exits(run, json!({ "code": 0, "result": "all good" })),
        |run| says(run, "sys_exit({\"result\": \"all good\"})"),
    ];
    for closing in closings {
        let mut run = limited(5);
        let step = closing(&mut run);
        assert_eq!(
            told(&step),
            "error: EINVAL: `outcome` is missing: it must be done or failed. Call sys_exit again."
        );
        assert_eq!(ended_ok(&run), None);
        exits(&mut run, done());
        assert_eq!(output(&run), "all good");
    }
    let mut run = limited(5);
    exits(&mut run, json!({}));
    assert_eq!(ended_ok(&run), None);
}

fn asking_to_write() -> Policy {
    Policy {
        profile: "careful".to_owned(),
        mode: Mode::Enforce,
        default: Action::Allow,
        rules: vec![Rule {
            name: "writes".to_owned(),
            op: "fs.write".to_owned(),
            path: None,
            kind: None,
            resource: None,
            action: Action::Ask,
            timeout: Some(Dur::from_mins(1)),
            otherwise: None,
        }],
    }
}

#[test]
fn a_call_put_off_until_another_is_approved_spends_nothing() {
    let source = source("inbox/, notes/ to change, up to 3 actions, into it");
    let mut run = Run::new(Setup::default().build());
    let job_spec = JobSpec {
        arguments: [("who".to_owned(), "Ana".to_owned())].into(),
        policy: Some(asking_to_write()),
        ..JobSpec::new(acting(&source))
    };
    run.step(submitted(0, job_spec));
    let write = |file: &str| {
        let arguments = json!({ "path": format!("notes/{file}.txt"), "content": "x" });
        ("fs.write", arguments)
    };
    let turn = run.turns[&0];
    let read = ("fs.read", json!({ "path": "inbox/a.txt" }));
    let asked = run.calls(0, vec![write("a"), write("b"), read], 10);
    assert_eq!(
        acted(std::slice::from_ref(&asked)),
        ["fs.read inbox/a.txt, 1 left"]
    );
    run.step(tool_done(0, &format!("0-{turn}-2")));
    let approved = |run: &mut Run, call_id: String| {
        run.step(Input::Approval {
            pid: Pid(0),
            call_id: call_id.clone(),
            allow: true,
        });
        run.step(tool_done(0, &call_id))
    };
    let step = approved(&mut run, format!("0-{turn}-0"));
    assert_eq!(offered(&step), [SYS_EXIT, "fs.read", "fs.write"]);
    let turn = run.turns[&0];
    run.calls(0, vec![write("b")], 10);
    let step = approved(&mut run, format!("0-{turn}-0"));
    assert_eq!(offered(&step), [SYS_EXIT]);
}

fn cached_by(cache: CacheKind) -> Setup {
    let mut model = core("c1", 1);
    model.cache = cache;
    Setup {
        cores: vec![model],
        ..Setup::default()
    }
}

#[test]
fn an_agent_asks_to_keep_what_it_will_read_again() {
    let ttl = Dur::from_mins(5);
    let header = "inbox/, up to 5 actions, into it";
    let (mut run, first) = started_with(cached_by(CacheKind::Explicit { ttl }), header);
    let second = reads(&mut run, &["a.txt"]);
    for step in [first, second] {
        let asked = request(&step);
        let last = CacheHint {
            message_index: asked.messages.len() - 1,
        };
        assert_eq!(asked.cache_hints, [last]);
    }
    for cache in [CacheKind::None, CacheKind::Implicit { ttl }] {
        let (_, step) = started_with(cached_by(cache), header);
        assert!(request(&step).cache_hints.is_empty());
    }
}

#[test]
fn a_line_that_asks_once_does_not_pay_for_a_cache() {
    let ttl = Dur::from_mins(5);
    let mut run = Run::new(cached_by(CacheKind::Explicit { ttl }).build());
    let program = acting("Program job\n\nWrite a greeting, into it\nReturn it\n");
    let step = run.step(submitted(0, JobSpec::new(program)));
    assert!(request(&step).cache_hints.is_empty());
}
