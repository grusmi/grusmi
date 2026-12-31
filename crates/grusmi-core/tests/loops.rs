mod support;

use std::collections::BTreeMap;

use grusmi_abi::exe::Scope;
use grusmi_abi::{
    Confidentiality, FailReason, Input, Item, JobId, JobSpec, Output, Pid, ProcessState, TraceEvent,
};
use grusmi_core::{Budget, Kernel, Step, parts};
use grusmi_testkit::opening;
use serde_json::json;
use support::{Run, Setup, acting, completed, core, finished, invocations, submitted};

const NOTES: &str = "Program p\nInput notes: x, as a list of text\n\nFor each note in {notes}, collecting title into titles:\n  Name {note}, into title\nReturn titles\n";
const TWO_STEPS: &str = "Program p\nInput notes: x, as a list of text\n\nFor each note in {notes}, up to 2 at once, collecting title into titles:\n  Sum up {note}, into summary\n  Name {summary}, into title\nReturn titles\n";
const FILES: &str = "Program p\nInput files: x, as a list of file names\n\nFor each file in {files}, up to 2 at once, collecting text into texts:\n  Read docs/{file}, into text\nReturn texts\n";

fn at_once(limit: u32) -> String {
    NOTES.replace("{notes},", &format!("{{notes}}, up to {limit} at once,"))
}

fn setup() -> Setup {
    Setup {
        multiprogramming: 16,
        cores: vec![core("c1", 16)],
        ..Setup::default()
    }
}

fn job(source: &str, arguments: &[(&str, &str)]) -> JobSpec {
    JobSpec {
        arguments: arguments
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        ..JobSpec::new(acting(source))
    }
}

fn notes(count: usize) -> String {
    let notes: Vec<String> = (1..=count).map(|number| format!("note-{number}")).collect();
    serde_json::to_string(&notes).unwrap()
}

fn launched(kernel: Kernel, job_spec: JobSpec) -> (Run, Step) {
    let mut run = Run::new(kernel);
    let step = run.step(submitted(0, job_spec));
    (run, step)
}

fn started(source: &str, count: usize) -> (Run, Step) {
    launched(setup().build(), job(source, &[("notes", &notes(count))]))
}

fn called(step: &Step) -> Vec<u64> {
    invocations(step).iter().map(|(pid, _, _)| pid.0).collect()
}

fn answer(run: &mut Run, pid: u64, result: &str) -> Step {
    run.call(
        pid,
        "sys_exit",
        json!({ "outcome": "done", "result": result }),
    )
}

fn give_up(run: &mut Run, pid: u64, reason: &str) -> Step {
    run.call(
        pid,
        "sys_exit",
        json!({ "outcome": "failed", "reason": reason }),
    )
}

fn output(run: &Run) -> String {
    run.kernel
        .job_output(JobId(0))
        .expect("the job has an output")
}

fn is_running(run: &Run) -> bool {
    run.kernel.job_end(JobId(0)).is_none()
}

fn succeeded(run: &Run) -> bool {
    run.kernel.job_end(JobId(0)).expect("the job ended").ok
}

fn prompt(run: &Run, pid: u64) -> String {
    run.kernel.process_messages(Pid(pid)).unwrap()[1]
        .text
        .clone()
        .unwrap()
}

fn progress(step: &Step) -> Vec<(u32, u32, u32)> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::LoopAdvanced {
                line, done, total, ..
            } => Some((*line, *done, *total)),
            _ => None,
        })
        .collect()
}

fn items(step: &Step) -> Vec<(u64, u32, Option<Item>)> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::InstructionStarted {
                pid, line, item, ..
            } => Some((pid.0, *line, *item)),
            _ => None,
        })
        .collect()
}

fn killed(run: &Run, pid: u64) -> bool {
    run.state(pid) == ProcessState::Failed(FailReason::Killed)
}

#[test]
fn a_loop_runs_one_item_after_another_and_collects_in_order() {
    let (mut run, step) = started(NOTES, 3);
    assert_eq!(called(&step), [0]);
    assert!(prompt(&run, 0).contains("Variable note: note-1\n"));
    assert!(!prompt(&run, 0).contains("note-2"));
    assert_eq!(called(&answer(&mut run, 0, "one")), [1]);
    assert!(prompt(&run, 1).contains("Variable note: note-2\n"));
    assert_eq!(called(&answer(&mut run, 1, "two")), [2]);
    assert!(is_running(&run));
    answer(&mut run, 2, "three");
    assert!(succeeded(&run));
    assert_eq!(output(&run), r#"["one","two","three"]"#);
}

#[test]
fn the_order_is_that_of_the_list_and_not_that_of_the_answers() {
    let (mut run, step) = started(&at_once(3), 4);
    assert_eq!(called(&step), [0, 1, 2]);
    assert_eq!(called(&answer(&mut run, 2, "three")), [3]);
    answer(&mut run, 3, "four");
    answer(&mut run, 1, "two");
    assert!(is_running(&run));
    answer(&mut run, 0, "one");
    assert_eq!(output(&run), r#"["one","two","three","four"]"#);
}

#[test]
fn an_item_goes_on_without_waiting_for_the_others() {
    let (mut run, step) = started(TWO_STEPS, 3);
    assert_eq!(called(&step), [0, 1]);
    let step = answer(&mut run, 1, "sum of two");
    assert_eq!(called(&step), [2]);
    assert!(prompt(&run, 2).contains("Variable summary: sum of two\n"));
    let step = answer(&mut run, 2, "two");
    assert_eq!(called(&step), [3]);
    assert!(prompt(&run, 3).contains("Variable note: note-3\n"));
    answer(&mut run, 3, "sum of three");
    answer(&mut run, 0, "sum of one");
    assert!(prompt(&run, 5).contains("Variable summary: sum of one\n"));
    answer(&mut run, 5, "one");
    answer(&mut run, 4, "three");
    assert_eq!(output(&run), r#"["one","two","three"]"#);
}

#[test]
fn the_trace_tells_which_item_runs_and_how_many_are_done() {
    let (mut run, step) = started(&at_once(2), 3);
    let item = |number| Some(Item { number, total: 3 });
    assert_eq!(items(&step), [(0, 5, item(1)), (1, 5, item(2))]);
    assert_eq!(progress(&step), [(4, 0, 3)]);
    let step = answer(&mut run, 1, "two");
    assert_eq!(items(&step), [(2, 5, item(3))]);
    assert_eq!(progress(&step), [(4, 1, 3)]);
    assert_eq!(progress(&answer(&mut run, 0, "one")), [(4, 2, 3)]);
    let step = answer(&mut run, 2, "three");
    assert_eq!(progress(&step), [(4, 3, 3)]);
    assert!(step.trace.contains(&TraceEvent::LoopAdvanced {
        job: JobId(0),
        line: 4,
        text: "For each note in {notes}".to_owned(),
        done: 3,
        total: 3,
    }));
}

#[test]
fn lists_are_joined_and_the_program_goes_on() {
    let source = "Program p\nInput notes: x, as a list of text\n\nFor each note in {notes}, collecting found into all:\n  List the names in {note}, as a list of text, into found\nCount {all}, into count\nReturn count\n";
    let (mut run, _) = started(source, 3);
    answer(&mut run, 0, r#"["a", "b"]"#);
    answer(&mut run, 1, "[]");
    let step = answer(&mut run, 2, r#"["c"]"#);
    assert_eq!(called(&step), [3]);
    assert_eq!(items(&step), [(3, 6, None)]);
    assert!(prompt(&run, 3).contains(r#"Variable all: ["a","b","c"]"#));
    answer(&mut run, 3, "3");
    assert_eq!(output(&run), "3");
}

#[test]
fn an_item_that_fails_fails_the_line_and_cancels_the_ones_alive() {
    let (mut run, _) = started(&at_once(3), 5);
    answer(&mut run, 0, "one");
    let step = give_up(&mut run, 1, "it has no name");
    assert!(called(&step).is_empty());
    assert!(!succeeded(&run));
    assert_eq!(output(&run), "line 5, item 2 of 5: it has no name");
    assert!(killed(&run, 2) && killed(&run, 3));
    assert_eq!(run.kernel.live_processes(), 0);
    let ended: Vec<(u64, bool)> = step
        .trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::InstructionEnded { pid, ok, .. } => Some((pid.0, *ok)),
            _ => None,
        })
        .collect();
    assert_eq!(ended, [(1, false), (2, false), (3, false)]);
    let finishes = step
        .trace
        .iter()
        .filter(|event| matches!(event, TraceEvent::JobFinished { .. }));
    assert_eq!(finishes.count(), 1);
    let late = run.step(finished(2, 2, 10));
    assert!(late.outputs.is_empty(), "{:?}", late.outputs);
}

#[test]
fn a_cancelled_item_gives_its_core_back() {
    let kernel = Setup {
        cores: vec![core("c1", 2)],
        ..setup()
    }
    .build();
    let (mut run, _) = launched(kernel, job(&at_once(2), &[("notes", &notes(2))]));
    give_up(&mut run, 0, "no");
    let step = run.step(submitted(1, job(&at_once(2), &[("notes", &notes(2))])));
    assert_eq!(called(&step).len(), 2);
}

#[test]
fn an_empty_list_gives_an_empty_list_without_a_single_turn() {
    let (run, step) = started(NOTES, 0);
    assert!(step.outputs.is_empty());
    assert!(succeeded(&run));
    assert_eq!(output(&run), "[]");
    assert_eq!(run.kernel.job_value(JobId(0)), Some(json!([])));
    assert_eq!(progress(&step), [(4, 0, 0)]);
}

#[test]
fn an_empty_text_has_no_parts() {
    let source = "Program p\nInput text: x\n\nFor each part of {text}, collecting title into titles:\n  Name {part}, into title\nReturn titles\n";
    let (run, _) = launched(setup().build(), job(source, &[("text", "")]));
    assert_eq!(output(&run), "[]");
}

#[test]
fn a_loop_of_more_than_a_thousand_items_fails_before_it_starts() {
    let (_, step) = started(&at_once(2), 1000);
    assert_eq!(called(&step), [0, 1]);
    let (run, step) = started(&at_once(2), 1001);
    assert!(step.outputs.is_empty(), "{:?}", step.outputs);
    assert_eq!(run.kernel.processes(), []);
    assert!(!succeeded(&run));
    assert_eq!(
        output(&run),
        "line 4: {notes} has more than 1000 items, the most a loop can go through"
    );
}

#[test]
fn a_long_text_is_read_part_by_part() {
    let text: String = (0..3000)
        .map(|number| format!("Sentence number {number}.\n"))
        .collect();
    let expected = parts(&text);
    assert!(expected.len() > 2);
    let source = "Program p\nInput text: x\n\nFor each part of {text}, up to 16 at once, collecting title into titles:\n  Name {part}, into title\nReturn titles\n";
    let (run, step) = launched(setup().build(), job(source, &[("text", &text)]));
    assert_eq!(called(&step).len(), expected.len());
    for (pid, part) in expected.iter().enumerate() {
        assert!(prompt(&run, pid as u64).contains(&format!("Variable part: {part}\n[end of data")));
    }
}

#[test]
fn a_job_with_fewer_processes_runs_fewer_items_at_once() {
    let job_spec = JobSpec {
        max_processes: Some(2),
        ..job(&at_once(16), &[("notes", &notes(5))])
    };
    let (mut run, step) = launched(setup().build(), job_spec);
    assert_eq!(called(&step), [0, 1]);
    assert_eq!(called(&answer(&mut run, 0, "one")), [2]);
}

fn note_of(run: &Run, pid: u64) -> String {
    let prompt = prompt(run, pid);
    let note = prompt.split("Variable note: ").nth(1).unwrap();
    note.lines().next().unwrap().to_owned()
}

fn crowded(multiprogramming: usize) -> Kernel {
    Setup {
        multiprogramming,
        ..setup()
    }
    .build()
}

#[test]
fn items_that_wait_for_a_place_in_the_machine_start_in_order() {
    for (multiprogramming, limit) in [(1, 2), (1, 3), (2, 5)] {
        let job_spec = job(&at_once(limit), &[("notes", &notes(7))]);
        let (mut run, step) = launched(crowded(multiprogramming), job_spec);
        let mut called = called(&step);
        let mut started = Vec::new();
        while !called.is_empty() {
            assert!(called.len() <= multiprogramming);
            let pid = called.remove(0);
            let note = note_of(&run, pid);
            called.extend(self::called(&answer(&mut run, pid, &note)));
            started.push(note);
        }
        assert_eq!(serde_json::to_string(&started).unwrap(), notes(7));
        assert_eq!(output(&run), notes(7));
    }
}

#[test]
fn a_loop_that_runs_out_of_budget_says_where_and_starts_nothing_else() {
    let kernel = Setup {
        budget: Budget {
            soft_tokens: 100,
            hard_tokens: 100,
        },
        ..setup()
    }
    .build();
    let (mut run, _) = launched(kernel, job(&at_once(2), &[("notes", &notes(5))]));
    answer(&mut run, 0, "one");
    let turn = run.turns[&2];
    let step = run.step(completed(2, turn, Some("still thinking"), Vec::new(), 95));
    assert!(called(&step).is_empty());
    assert!(!succeeded(&run));
    assert_eq!(
        output(&run),
        "line 5, item 3 of 5: the token budget was exceeded"
    );
    assert_eq!(run.kernel.live_processes(), 0);
}

#[test]
fn a_loop_out_of_budget_names_the_line_that_spent_it() {
    let kernel = Setup {
        budget: Budget {
            soft_tokens: 100,
            hard_tokens: 100,
        },
        ..setup()
    }
    .build();
    let source = FILES.replace("Return texts", "Return \"done\"").replace(
        ", collecting text into texts:\n  Read docs/{file}, into text\n",
        ":\n  Read docs/{file}, into text\n  Sum up {text}\n",
    );
    let files = r#"["a.txt","b.txt","c.txt"]"#;
    let (mut run, _) = launched(kernel, job(&source, &[("files", files)]));
    resolve(&mut run, 1);
    assert_eq!(called(&reply(&mut run, 1, "B")), [2]);
    let turn = run.turns[&2];
    run.step(completed(2, turn, Some("still thinking"), Vec::new(), 100));
    assert_eq!(
        output(&run),
        "line 6, item 2 of 3: the token budget was exceeded"
    );
    assert_eq!(run.kernel.live_processes(), 0);
}

#[test]
fn a_killed_loop_ends_once_and_starts_nothing_else() {
    for already_done in [0, 1] {
        let (mut run, _) = started(&at_once(2), 5);
        for pid in 0..already_done {
            answer(&mut run, pid, "done");
        }
        let step = run.step(Input::KillJob { job: JobId(0) });
        assert!(called(&step).is_empty());
        let end = run.kernel.job_end(JobId(0)).unwrap();
        assert!(end.killed && !end.ok, "{end:?}");
        assert_eq!(run.kernel.live_processes(), 0);
        let finishes = step
            .trace
            .iter()
            .filter(|event| matches!(event, TraceEvent::ProgramFinished { .. }));
        assert_eq!(finishes.count(), 1);
    }
}

#[test]
fn an_item_that_answers_wrong_is_asked_again_alone() {
    let source = at_once(2).replace("{note}, into", "{note}, as a file name, into");
    let (mut run, _) = started(&source, 2);
    let step = answer(&mut run, 0, "../secret");
    assert_eq!(called(&step), [0]);
    answer(&mut run, 1, "b.txt");
    answer(&mut run, 0, "a.txt");
    assert_eq!(output(&run), r#"["a.txt","b.txt"]"#);
}

fn resolve(run: &mut Run, pid: u64) -> Step {
    run.step(Input::ActionResolved {
        pid: Pid(pid),
        call_id: "action".to_owned(),
        resolved: None,
        unresolved: None,
    })
}

fn reply(run: &mut Run, pid: u64, output: &str) -> Step {
    run.step(Input::ToolCompleted {
        pid: Pid(pid),
        call_id: "action".to_owned(),
        output: output.to_owned(),
        failed: false,
    })
}

#[test]
fn the_items_of_a_loop_can_be_actions_without_any_core() {
    let kernel = Setup {
        cores: Vec::new(),
        ..setup()
    }
    .build();
    let files = r#"["a.txt","b.txt","c.txt"]"#;
    let (mut run, step) = launched(kernel, job(FILES, &[("files", files)]));
    assert_eq!(step.outputs.len(), 2);
    let step = resolve(&mut run, 1);
    let Output::RunTool {
        arguments, scope, ..
    } = &step.outputs[0]
    else {
        panic!("{:?}", step.outputs)
    };
    assert_eq!(arguments, &json!({ "path": "docs/b.txt" }));
    assert_eq!(scope, &[Scope::Path("docs/".to_owned())]);
    let step = reply(&mut run, 1, "B");
    assert!(matches!(
        step.outputs[..],
        [Output::ResolveAction { pid: Pid(2), .. }]
    ));
    for (pid, text) in [(2, "C"), (0, "A")] {
        resolve(&mut run, pid);
        reply(&mut run, pid, text);
    }
    assert_eq!(output(&run), r#"["A","B","C"]"#);
}

#[test]
fn a_loop_of_instant_actions_runs_to_its_end_in_one_step() {
    let source = "Program p\nInput notes: x, as a list of text\n\nFor each note in {notes}, up to 4 at once:\n  Tell the operator {note}\nReturn \"told\"\n";
    let (run, step) = started(source, 50);
    assert_eq!(output(&run), "told");
    let told: Vec<&str> = step
        .trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::OperatorTold { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let expected: Vec<String> = (1..=50).map(|number| format!("note-{number}")).collect();
    assert_eq!(told, expected);
}

#[test]
fn an_item_without_steps_to_run_counts_as_done() {
    let source = "Program p\nInput notes: x, as a list of text\nInput wanted: x, as yes or no\n\nFor each note in {notes}, up to 2 at once:\n  If wanted is yes:\n    Think about {note}\nReturn \"done\"\n";
    let arguments = [("notes", &*notes(1000)), ("wanted", "no")];
    let (run, step) = launched(setup().build(), job(source, &arguments));
    assert!(step.outputs.is_empty());
    assert_eq!(output(&run), "done");
    assert_eq!(progress(&step).last(), Some(&(5, 1000, 1000)));
}

#[test]
fn an_item_starts_with_the_labels_of_its_list_and_not_with_those_of_another() {
    let source = "Program p\nInput files: x, as a list of file names\n\nFor each file in {files}, collecting title into titles:\n  Decide what {file} is: open or secret, into kind\n  If kind is secret:\n    Read docs/{file}, into text\n    Sum up {text}\n  Name {file}, into title\nCompare {titles}\nReturn \"done\"\n";
    let mut job_spec = job(source, &[("files", r#"["a.txt","b.txt"]"#)]);
    job_spec.executable = opening(acting(source), &["files"]).into();
    let (mut run, _) = launched(setup().build(), job_spec);
    let level = |run: &Run, pid: u64| {
        run.kernel
            .process_origins(Pid(pid))
            .unwrap()
            .confidentiality()
    };
    assert_eq!(level(&run, 0), Confidentiality::Public);
    answer(&mut run, 0, "secret");
    resolve(&mut run, 1);
    reply(&mut run, 1, "a secret");
    assert_eq!(level(&run, 2), Confidentiality::Confidential);
    answer(&mut run, 2, "summed");
    answer(&mut run, 3, "A");
    assert_eq!(level(&run, 4), Confidentiality::Public);
    assert!(prompt(&run, 4).contains("Variable file: b.txt"));
}

#[test]
fn the_list_of_a_loop_has_the_labels_of_all_its_items() {
    let source = "Program p\nInput files: x, as a list of file names\n\nFor each file in {files}, collecting title into titles:\n  Read docs/{file}, into text\n  Name {text}, into title\nThink of {files}\nCompare {titles}\nReturn \"done\"\n";
    let mut job_spec = job(source, &[("files", r#"["a.txt"]"#)]);
    job_spec.executable = opening(acting(source), &["files"]).into();
    let (mut run, _) = launched(setup().build(), job_spec);
    resolve(&mut run, 0);
    reply(&mut run, 0, "a secret");
    answer(&mut run, 1, "A");
    answer(&mut run, 2, "fine");
    let origins = |pid| run.kernel.process_origins(Pid(pid)).unwrap();
    assert_eq!(origins(2).confidentiality(), Confidentiality::Public);
    assert_eq!(origins(3).confidentiality(), Confidentiality::Confidential);
    let secrets: Vec<String> = origins(3).secrets().map(ToString::to_string).collect();
    assert_eq!(secrets, ["docs/"]);
}

#[test]
fn the_labels_of_a_secret_list_reach_a_step_that_does_not_read_it() {
    let source = "Program p\nInput notes: x, as a list of text\n\nFor each note in {notes}:\n  Think about nothing\n  Think about {note}\nReturn \"done\"\n";
    let (run, _) = started(source, 1);
    let origins = run.kernel.process_origins(Pid(0)).unwrap();
    let secrets: Vec<String> = origins.secrets().map(ToString::to_string).collect();
    assert_eq!(secrets, ["notes"]);
    assert_eq!(origins.confidentiality(), Confidentiality::Confidential);
}

#[test]
fn replaying_the_same_inputs_gives_the_same_steps() {
    let play = || {
        let (mut run, step) = started(TWO_STEPS, 3);
        let mut steps = vec![step];
        for pid in [1, 0, 2, 3, 4, 5] {
            steps.push(answer(&mut run, pid, &format!("answer {pid}")));
        }
        steps
    };
    assert_eq!(play(), play());
}

#[test]
fn what_ended_keeps_no_conversation() {
    let source = "Program p\nInput files: x, as a list of file names\n\nFor each file in {files}, up to 2 at once, collecting title into titles:\n  Read docs/{file}, into text\n  Name {text}, into title\nThink of {titles}, into end\nReturn end\n";
    let files = r#"["a.txt","b.txt"]"#;
    let (mut run, _) = launched(setup().build(), job(source, &[("files", files)]));
    let held = |run: &Run, pid: u64| run.kernel.process_messages(Pid(pid)).unwrap().len();
    resolve(&mut run, 0);
    reply(&mut run, 0, "a long text");
    assert_eq!((held(&run, 0), held(&run, 1), held(&run, 2)), (0, 1, 2));
    answer(&mut run, 2, "A");
    assert_eq!(held(&run, 2), 0);
    resolve(&mut run, 1);
    reply(&mut run, 1, "another");
    answer(&mut run, 3, "B");
    assert!(prompt(&run, 4).contains(r#"["A","B"]"#));
    answer(&mut run, 4, "done");
    assert_eq!(output(&run), "done");
    for pid in 0..5 {
        assert_eq!(held(&run, pid), 0, "{pid}");
        assert_eq!(run.kernel.process_result(Pid(pid)), None, "{pid}");
    }
}

#[test]
fn a_loop_does_not_disturb_another_job() {
    let mut run = Run::new(setup().build());
    let twice = job(&at_once(2), &[("notes", &notes(2))]);
    run.step(submitted(0, twice.clone()));
    run.step(submitted(1, twice));
    give_up(&mut run, 0, "no");
    assert!(run.kernel.job_end(JobId(0)).is_some());
    assert!(run.kernel.job_end(JobId(1)).is_none());
    answer(&mut run, 2, "one");
    answer(&mut run, 3, "two");
    assert_eq!(run.kernel.job_output(JobId(1)).unwrap(), r#"["one","two"]"#);
}

#[test]
fn a_failed_item_tells_its_block_and_whether_its_reason_is_secret() {
    let source = "Program p\nInput files: x, as a list of file names\n\nFor each file in {files}, up to 2 at once:\n  Decide what {file} is: open or secret, into kind\n  If kind is secret:\n    Read docs/{file}, into text\n    Sum up {text}\nReturn \"done\"\n";
    let started = || {
        let mut job_spec = job(source, &[("files", r#"["a.txt","b.txt"]"#)]);
        job_spec.executable = opening(acting(source), &["files"]).into();
        launched(setup().build(), job_spec).0
    };
    let mut open = started();
    give_up(&mut open, 1, "unclear");
    assert_eq!(output(&open), "line 5, item 2 of 2: unclear");
    assert!(!open.kernel.has_confidential_failure(JobId(0)));

    let mut secret = started();
    answer(&mut secret, 1, "secret");
    resolve(&mut secret, 2);
    reply(&mut secret, 2, "a secret");
    give_up(&mut secret, 3, "it says a secret");
    assert_eq!(output(&secret), "line 8, item 2 of 2: it says a secret");
    assert!(secret.kernel.has_confidential_failure(JobId(0)));

    let mut blocked = started();
    answer(&mut blocked, 0, "secret");
    blocked.step(Input::ActionResolved {
        pid: Pid(2),
        call_id: "action".to_owned(),
        resolved: Some("other/a.txt".to_owned()),
        unresolved: None,
    });
    let blocks: Vec<String> = blocked
        .kernel
        .job_blocks(JobId(0))
        .iter()
        .map(grusmi_abi::Block::describe)
        .collect();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(output(&blocked).starts_with("line 7, item 1 of 2: blocked: fs.read other/a.txt"));
    assert_eq!(blocked.kernel.live_processes(), 0);
}
