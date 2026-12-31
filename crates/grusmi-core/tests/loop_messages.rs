mod support;

use std::collections::BTreeMap;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::{Confidentiality, Executable, Input, JobId, JobSpec, Output, Pid, Quota};
use grusmi_abi::{SYS_EXIT, Step as Statement};
use grusmi_core::{Step, ToolInfo};
use serde_json::{Value, json};
use support::{Run, Setup, acting_with, refusal, submitted, tool_runs};

fn send() -> OpSpec {
    OpSpec {
        name: "mail.send".to_owned(),
        description: "Send a message".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" }, "to": { "type": "string" } },
            "required": ["text", "to"]
        }),
        confidentiality: Confidentiality::Public,
        exports: true,
        effects: true,
        class: OpClass::Emit,
        mode: Some("send".to_owned()),
        destinations: vec!["to".to_owned()],
        phrases: vec!["Send {text} to {to}".to_owned()],
        returns: None,
    }
}

fn tool(op: OpSpec) -> ToolInfo {
    ToolInfo {
        name: op.name,
        description: op.description,
        parameters: op.parameters,
        confidentiality: op.confidentiality,
        exports: op.exports,
        effects: op.effects,
        ceiling: Confidentiality::Public,
        class: op.class,
        destinations: op.destinations,
        lists_a_folder: false,
    }
}

fn setup() -> Setup {
    Setup {
        extra_tools: vec![tool(send())],
        ..Setup::default()
    }
}

fn program(limits: &str, body: &str) -> Executable {
    let source = format!(
        "Program p\nInput cities (public): x, as a list of text\n\nFor each city in {{cities}}{limits}:\n{body}Return \"done\"\n"
    );
    acting_with(&[send()], &source)
}

fn job(executable: Executable, cities: usize) -> JobSpec {
    let cities: Vec<String> = (1..=cities)
        .map(|number| format!("city-{number}"))
        .collect();
    JobSpec {
        arguments: BTreeMap::from([("cities".to_owned(), serde_json::to_string(&cities).unwrap())]),
        ..JobSpec::new(executable)
    }
}

fn started(limits: &str, body: &str, cities: usize) -> (Run, Step) {
    let mut run = Run::new(setup().build());
    let step = run.step(submitted(0, job(program(limits, body), cities)));
    (run, step)
}

fn texts(step: &Step) -> Vec<Value> {
    step.outputs
        .iter()
        .filter_map(|output| match output {
            Output::RunTool { arguments, .. } => Some(arguments["text"].clone()),
            _ => None,
        })
        .collect()
}

fn all_sent(run: &mut Run, mut step: Step) -> Vec<Value> {
    let mut sent = Vec::new();
    loop {
        sent.extend(texts(&step));
        let Some((pid, call_id, _)) = tool_runs(&step).pop() else {
            return sent;
        };
        step = run.step(Input::ToolCompleted {
            pid,
            call_id,
            output: "sent".to_owned(),
            failed: false,
        });
    }
}

fn outcome(run: &Run) -> (bool, String) {
    let ended = run.kernel.job_end(JobId(0)).expect("the job ended").ok;
    (ended, run.kernel.job_output(JobId(0)).unwrap())
}

const SEND: &str = "  Send {city} to a@x.com\n";

#[test]
fn a_loop_inside_its_limit_sends_every_message() {
    let (mut run, step) = started(", up to 3 messages", SEND, 3);
    assert_eq!(all_sent(&mut run, step), ["city-1", "city-2", "city-3"]);
    assert_eq!(outcome(&run), (true, "done".to_owned()));
}

#[test]
fn a_loop_over_its_limit_fails_before_its_first_item() {
    let (run, step) = started(", up to 3 messages, up to 2 at once", SEND, 4);
    assert_eq!(step.outputs, []);
    assert_eq!(run.kernel.processes().len(), 0);
    assert_eq!(
        outcome(&run),
        (
            false,
            "line 4: this loop would send up to 4 messages and its limit is 3: no item ran"
                .to_owned()
        )
    );
}

#[test]
fn a_loop_counts_the_branch_that_sends_the_most() {
    let body = "  Decide {city}: x or y, into kind\n  If kind is x:\n    Judge {city}\n  Otherwise:\n    Send {city} to a@x.com\n    Send {city} to b@x.com\n";
    let (run, _) = started(", up to 5 messages", body, 3);
    assert_eq!(
        outcome(&run).1,
        "line 4: this loop would send up to 6 messages and its limit is 5: no item ran"
    );
    let (run, _) = started(", up to 6 messages", body, 3);
    assert!(run.kernel.job_end(JobId(0)).is_none());
}

#[test]
fn the_limit_of_an_agent_counts_once_for_each_item() {
    let agent = "  Agent using mail to send to a@x.com, up to 9 actions and 2 messages:\n    Tell them about {city}.\n";
    let (run, _) = started(", up to 5 messages", agent, 3);
    assert_eq!(
        outcome(&run).1,
        "line 4: this loop would send up to 6 messages and its limit is 5: no item ran"
    );
    let (mut run, _) = started(", up to 6 messages", agent, 3);
    for pid in 0..3 {
        run.call(
            pid,
            SYS_EXIT,
            json!({ "outcome": "done", "result": "told" }),
        );
    }
    assert!(outcome(&run).0);
}

#[test]
fn an_empty_list_sends_nothing() {
    let (run, step) = started(", up to 1 message", SEND, 0);
    assert_eq!(texts(&step), Vec::<Value>::new());
    assert!(outcome(&run).0);
}

#[test]
fn a_line_that_ran_before_the_loop_is_not_undone() {
    let source = "Program p\nInput cities (public): x, as a list of text\n\nSend \"hello\" to a@x.com\nFor each city in {cities}, up to 1 message:\n  Send {city} to a@x.com\nReturn \"done\"\n";
    let mut run = Run::new(setup().build());
    let step = run.step(submitted(0, job(acting_with(&[send()], source), 2)));
    assert_eq!(all_sent(&mut run, step), ["hello"]);
    assert_eq!(
        outcome(&run).1,
        "line 5: this loop would send up to 2 messages and its limit is 1: no item ran"
    );
    assert!(run.kernel.process_state(Pid(1)).is_none());
}

#[test]
fn a_loop_whose_count_does_not_match_its_lines_does_not_start() {
    let altered = |quota: Option<Quota>| {
        let mut executable = program(
            ", up to 9 messages",
            "  Send {city} to a@x.com\n  Send {city} to b@x.com\n",
        );
        let Statement::ForEach(repeated) = &mut executable.body[0] else {
            panic!("not a loop")
        };
        repeated.messages = quota;
        refusal(setup().build(), job(executable, 1))
    };
    let quota = |each: u32| {
        Some(Quota {
            most: 9.try_into().unwrap(),
            each: each.try_into().unwrap(),
        })
    };
    let expected = "line 4: this loop can send 2 messages for each item and was approved for ";
    assert_eq!(
        altered(None),
        Some(format!("{expected}0; reinstall the program"))
    );
    assert_eq!(
        altered(quota(1)),
        Some(format!("{expected}1; reinstall the program"))
    );
}
