mod support;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::flows::Source;
use grusmi_abi::{Confidentiality, CpuRequest, Input, JobId, JobSpec, Output, Pid, Schema};
use grusmi_core::{Kernel, Step, ToolInfo};
use grusmi_lang::{Phrases, compile};
use serde_json::{Value, json};
use support::{Run, core, submitted, tool_runs};

use Confidentiality::{Confidential, Public};

const FIX: &str = "Program fixer\nInput issue: what fails\n\nCopy src/, into work\nAgent using work to change, keys/, up to 9 actions:\n  Fix {issue}.\nCompare {work} with src/, into patch\nReturn patch\n";

fn op(name: &str, class: OpClass, phrase: &str, parameters: Value) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        description: String::new(),
        parameters,
        confidentiality: Public,
        exports: false,
        effects: class != OpClass::Observe,
        class,
        mode: (class == OpClass::Change).then(|| "change".to_owned()),
        destinations: vec!["path".to_owned()],
        phrases: [phrase]
            .iter()
            .filter(|phrase| !phrase.is_empty())
            .map(|phrase| (*phrase).to_owned())
            .collect(),
        returns: (name == "fs.copy").then_some(Schema::Resource),
    }
}

fn ops() -> Vec<OpSpec> {
    let text = json!({ "type": "string" });
    let path = json!({ "properties": { "path": text }, "required": ["path"] });
    let both =
        json!({ "properties": { "path": text, "content": text }, "required": ["path", "content"] });
    let copy = json!({ "properties": { "path": text, "into": text }, "required": ["path"] });
    let compare = json!({
        "properties": { "copy": Schema::Resource, "path": text },
        "required": ["copy", "path"]
    });
    vec![
        op("fs.copy", OpClass::Observe, "Copy {path}", copy),
        op(
            "fs.compare",
            OpClass::Observe,
            "Compare {copy} with {path}",
            compare,
        ),
        op("vault.read", OpClass::Observe, "Open {path}", path.clone()),
        op("copy.read", OpClass::Observe, "", path.clone()),
        op("copy.list", OpClass::Observe, "", path),
        op("copy.write", OpClass::Change, "", both),
    ]
}

fn kernel() -> Kernel {
    let cores = vec![core("c1", 8)];
    let ids = cores.iter().map(|core| core.id.clone()).collect();
    let mut config = support::config(8, false, cores);
    config.tools = ops()
        .into_iter()
        .map(|op| ToolInfo {
            confidentiality: if op.name == "vault.read" {
                Confidential
            } else {
                Public
            },
            name: op.name,
            description: op.description,
            parameters: op.parameters,
            exports: op.exports,
            effects: op.effects,
            ceiling: Confidential,
            class: op.class,
            destinations: op.destinations,
            lists_a_folder: false,
        })
        .collect();
    let policies = support::policies(
        ids,
        Box::new(support::NeverSwap),
        Box::new(support::Oldest(100)),
    );
    Kernel::new(config, policies).unwrap()
}

fn started(source: &str) -> (Run, Step) {
    let program = compile(source, &Phrases::new(&ops()).unwrap()).unwrap();
    let mut run = Run::new(kernel());
    let given = program
        .inputs
        .iter()
        .map(|input| (input.name.clone(), "no".to_owned()));
    let job_spec = JobSpec {
        arguments: given.collect(),
        ..JobSpec::new(program)
    };
    run.step(submitted(0, job_spec));
    located(&mut run, 0);
    let step = answered(&mut run, 0, "action", "work");
    (run, step)
}

fn located(run: &mut Run, pid: u64) -> Step {
    run.step(Input::ActionResolved {
        pid: Pid(pid),
        call_id: "action".to_owned(),
        resolved: None,
        unresolved: None,
    })
}

fn answered(run: &mut Run, pid: u64, call_id: &str, output: &str) -> Step {
    run.step(Input::ToolCompleted {
        pid: Pid(pid),
        call_id: call_id.to_owned(),
        output: output.to_owned(),
        failed: false,
    })
}

fn uses(run: &mut Run, pid: u64, op: &str, arguments: Value) -> Step {
    let step = run.call(pid, op, arguments);
    let runs = tool_runs(&step);
    for (_, call_id, _) in &runs {
        answered(run, pid, call_id, "ok");
    }
    step
}

fn ends(run: &mut Run, pid: u64) -> Step {
    run.call(
        pid,
        "sys_exit",
        json!({ "outcome": "done", "result": "done" }),
    )
}

fn request(step: &Step) -> CpuRequest {
    let mut asked = step.outputs.iter().filter_map(|output| match output {
        Output::InvokeCpu { request, .. } => Some(request.clone()),
        _ => None,
    });
    asked.next().expect("the agent got a turn")
}

fn secrets(run: &Run, pid: u64) -> Vec<String> {
    let origins = run.kernel.process_origins(Pid(pid)).unwrap();
    origins.secrets().map(Source::to_string).collect()
}

fn fixing(resources: &str) -> String {
    FIX.replace("work to change, keys/", resources)
}

#[test]
fn an_agent_with_a_copy_is_told_its_other_places() {
    let (_, step) = started(&fixing("work to change, keys/"));
    let prompt = request(&step).messages[1].text.clone().unwrap();
    assert!(
        prompt.contains("\nWhere each tool works:\n- keys/: vault.read\nwork/ is your own"),
        "{prompt}"
    );
}

#[test]
fn an_agent_is_told_where_its_copy_is() {
    let (_, step) = started(&fixing("work to change"));
    let request = request(&step);
    let prompt = request.messages[1].text.clone().unwrap();
    assert!(
        prompt.contains(
            "\nwork/ is your own copy of a folder: every path in it starts with work/.\n"
        ),
        "{prompt}"
    );
    assert!(!prompt.contains("Variable work"), "{prompt}");
    assert!(!prompt.contains("Where each tool works"), "{prompt}");
    let tools: Vec<&str> = request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(tools, ["sys_exit", "copy.read", "copy.list", "copy.write"]);
}

#[test]
fn an_agent_reaches_only_its_copy() {
    let (mut run, _) = started(&fixing("work"));
    for (op, arguments, refusal) in [
        (
            "copy.read",
            json!({ "path": "other/a" }),
            "out of scope: copy.read other/a",
        ),
        (
            "copy.read",
            json!({ "path": "work/../other/a" }),
            "out of scope: copy.read other/a",
        ),
        ("copy.list", json!({}), "out of scope: copy.list"),
        (
            "copy.write",
            json!({ "path": "work/a", "content": "" }),
            "`copy.write` is not granted",
        ),
        (
            "fs.copy",
            json!({ "path": "src/", "into": "work" }),
            "`fs.copy` is not granted",
        ),
    ] {
        let step = run.call(1, op, arguments);
        assert!(tool_runs(&step).is_empty(), "{op}");
        assert!(run.answer(1).contains(refusal), "{op}: {}", run.answer(1));
    }
}

#[test]
fn a_copy_keeps_the_secrets_of_the_agent_that_changed_it() {
    let source = |modes: &str| {
        FIX.replace("Agent", "Open keys/a.txt, into key\nAgent")
            .replace("work to change, keys/", &format!("work{modes}"))
            .replace("Fix {issue}", "Fix {issue} with {key}")
            .replace("Input issue", "Input issue (public)")
    };
    for (modes, expected) in [("", vec![]), (" to change", vec!["keys/a.txt"])] {
        let (mut run, _) = started(&source(modes));
        located(&mut run, 1);
        answered(&mut run, 1, "action", "the key");
        assert_eq!(secrets(&run, 2), ["keys/a.txt"]);
        ends(&mut run, 2);
        assert_eq!(secrets(&run, 3), expected, "{modes}");
    }
}

#[test]
fn an_agent_is_born_with_the_secrets_of_its_copy() {
    let source = "Program p\n\nCopy src/, into work\nOpen keys/a.txt, into key\nAgent using work to change, up to 5 actions:\n  Fix it with {key}.\nAgent using work, up to 5 actions, into seen:\n  Look at it.\nReturn seen\n";
    let (mut run, _) = started(source);
    located(&mut run, 1);
    answered(&mut run, 1, "action", "the key");
    ends(&mut run, 2);
    assert_eq!(secrets(&run, 3), ["keys/a.txt"]);
}

#[test]
fn a_change_that_was_skipped_tells_its_condition() {
    let source = "Program p\nInput hidden: yes or no\n\nCopy src/, into work\nIf hidden is yes:\n  Agent using work to change, up to 5 actions:\n    Change it.\nCompare {work} with src/, into patch\nReturn patch\n";
    let (run, step) = started(source);
    assert!(step.outputs.iter().any(
        |output| matches!(output, Output::ResolveAction { tool, .. } if tool == "fs.compare")
    ));
    assert_eq!(secrets(&run, 1), ["hidden"]);
}

#[test]
fn a_program_fixes_a_folder_through_its_copy() {
    let (mut run, _) = started(&fixing("work to change"));
    let step = uses(
        &mut run,
        1,
        "copy.write",
        json!({ "path": "work/a", "content": "x" }),
    );
    assert_eq!(tool_runs(&step).len(), 1);
    ends(&mut run, 1);
    let step = located(&mut run, 2);
    let compared = step.outputs.iter().find_map(|output| match output {
        Output::RunTool {
            tool,
            arguments,
            scope,
            ..
        } => Some((tool.clone(), arguments.clone(), scope.clone())),
        _ => None,
    });
    let (tool, arguments, scope) = compared.unwrap();
    assert_eq!(tool, "fs.compare");
    assert_eq!(arguments, json!({ "copy": "work", "path": "src/" }));
    assert_eq!(scope[0].to_string(), "in src/");
    answered(&mut run, 2, "action", "");
    assert_eq!(run.kernel.job_output(JobId(0)).as_deref(), Some(""));
}
