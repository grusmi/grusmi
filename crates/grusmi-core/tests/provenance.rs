mod support;

use std::collections::BTreeMap;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::flows::{Mark, Source, Taint};
use grusmi_abi::operations::Offer;
use grusmi_abi::{
    Action, Block, BlockCause, Confidentiality, CoreId, Dur, Executable, ExternalEvent, FailReason,
    Input, JobId, JobSpec, Mode, Note, Pid, Policy, ProcessState, Rule, SYS_MEM_READ,
    SYS_MEM_WRITE, Step as Statement, ToolCall, TraceEvent, Trust,
};
use grusmi_core::{Kernel, Step, ToolInfo};
use grusmi_lang::Phrases;
use grusmi_testkit::{compile_granting, mail_manifest};
use serde_json::{Value, json};
use support::{Run, call, completed, core, invocations, submitted, tool_runs};

use Confidentiality::{Confidential, Public};
use Trust::{Trusted, Untrusted};

const TEAM: &str = "team@example.com";
const LEAK: &str = "error: EPERM: confidential data cannot leave through `mail.send`";
const SENDS: &str =
    "Program p\n\nRead news/a.txt, into text\nSend {text} to team@example.com\nReturn \"sent\"\n";
const SHARES: &str = "Program p\nShare news/ with team@example.com\n\nRead news/a.txt, into text\nSend {text} to team@example.com\nReturn \"sent\"\n";

fn file_op(name: &str, class: OpClass, phrase: &str, holes: &[&str]) -> OpSpec {
    let properties: serde_json::Map<String, Value> = holes
        .iter()
        .map(|hole| ((*hole).to_owned(), json!({ "type": "string" })))
        .collect();
    OpSpec {
        name: name.to_owned(),
        description: String::new(),
        parameters: json!({ "type": "object", "properties": properties, "required": holes }),
        confidentiality: Public,
        exports: false,
        effects: class != OpClass::Observe,
        class,
        mode: None,
        destinations: vec!["path".to_owned()],
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

fn ops() -> Vec<OpSpec> {
    let mut ops = vec![
        file_op("fs.read", OpClass::Observe, "Read {path}", &["path"]),
        file_op(
            "fs.write",
            OpClass::Change,
            "Save {content} to {path}",
            &["content", "path"],
        ),
    ];
    ops.extend(mail_manifest().ops);
    ops.push(OpSpec {
        exports: true,
        destinations: vec!["url".to_owned()],
        ..file_op("http.get", OpClass::Observe, "Fetch {url}", &["url"])
    });
    ops
}

#[derive(Clone, Copy)]
struct World {
    files: Confidentiality,
    mail_takes: Confidentiality,
}

const OPEN: World = World {
    files: Public,
    mail_takes: Confidential,
};
const SECRET: World = World {
    files: Confidential,
    ..OPEN
};

fn tools(world: World) -> Vec<ToolInfo> {
    ops()
        .into_iter()
        .map(|op| {
            let is_mail = op.name.starts_with("mail.");
            ToolInfo {
                confidentiality: match op.name.as_str() {
                    "fs.read" => world.files,
                    _ => op.confidentiality,
                },
                ceiling: if is_mail {
                    world.mail_takes
                } else {
                    Confidential
                },
                name: op.name,
                description: op.description,
                parameters: op.parameters,
                exports: op.exports,
                effects: op.effects,
                class: op.class,
                destinations: op.destinations,
                lists_a_folder: false,
            }
        })
        .collect()
}

fn kernel_with(tools: Vec<ToolInfo>, cores: Vec<grusmi_abi::CoreSpec>) -> Kernel {
    let ids: Vec<CoreId> = cores.iter().map(|core| core.id.clone()).collect();
    let mut config = support::config(8, false, cores);
    config.tools = tools;
    config.budget = grusmi_core::Budget {
        soft_tokens: 1_000_000,
        hard_tokens: 1_000_000,
    };
    let policies = support::policies(
        ids,
        Box::new(support::NeverSwap),
        Box::new(support::Oldest(100)),
    );
    Kernel::new(config, policies).unwrap()
}

fn kernel(world: World) -> Kernel {
    kernel_with(tools(world), vec![core("c1", 8)])
}

fn compiled(source: &str) -> Executable {
    compile_granting(source, &Phrases::new(&ops()).unwrap()).unwrap()
}

fn job(executable: Executable, arguments: &[(&str, &str)]) -> JobSpec {
    JobSpec {
        arguments: arguments
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        ..JobSpec::new(executable)
    }
}

fn started(world: World, source: &str) -> Run {
    let mut run = Run::new(kernel(world));
    run.step(submitted(0, job(compiled(source), &[])));
    run
}

fn refused_by(mut kernel: Kernel, executable: Executable) -> Option<String> {
    kernel.handle(support::T0, submitted(0, job(executable, &[])));
    kernel
        .job_output(JobId(0))
        .filter(|output| output.contains(" sends "))
}

fn refused(world: World, executable: Executable) -> Option<String> {
    refused_by(kernel(world), executable)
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

fn reads(run: &mut Run, pid: u64, output: &str) -> Step {
    located(run, pid);
    answered(run, pid, "action", output)
}

fn says(run: &mut Run, pid: u64, result: &str) -> Step {
    run.call(
        pid,
        "sys_exit",
        json!({ "outcome": "done", "result": result }),
    )
}

fn becomes_confidential(run: &mut Run, node: &str) -> Step {
    run.step(Input::NodeSealed {
        node: node.to_owned(),
    })
}

fn sent(step: &Step) -> bool {
    tool_runs(step)
        .iter()
        .any(|(_, _, tool)| tool == "mail.send")
}

fn leaked(step: &Step) -> Vec<Vec<String>> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::LeakBlocked { sources, tool, .. } => {
                assert_eq!(tool, "mail.send");
                Some(sources.clone())
            }
            _ => None,
        })
        .collect()
}

fn blocks(run: &Run) -> Vec<Block> {
    run.kernel.job_blocks(JobId(0))
}

fn leak_block() -> Vec<Block> {
    vec![Block {
        op: "mail.send".to_owned(),
        target: String::new(),
        cause: BlockCause::Leak,
    }]
}

fn origins_of(run: &Run, pid: u64) -> Taint {
    run.kernel.process_origins(Pid(pid)).unwrap()
}

fn sources(taint: &Taint) -> Vec<String> {
    taint
        .marks()
        .map(|(source, _)| source.to_string())
        .collect()
}

fn secrets(taint: &Taint) -> Vec<String> {
    taint.secrets().map(Source::to_string).collect()
}

#[test]
fn a_program_that_would_leak_does_not_load() {
    assert_eq!(refused(OPEN, compiled(SENDS)), None);
    assert_eq!(
        refused(SECRET, compiled(SENDS)).as_deref(),
        Some(
            "line 4 sends news/a.txt to team@example.com; add: Share news/a.txt with team@example.com"
        )
    );
    assert_eq!(refused(SECRET, compiled(SHARES)), None);
}

#[test]
fn an_executable_altered_by_hand_does_not_load() {
    let mut altered = compiled(SHARES);
    altered.shares.clear();
    assert!(refused(SECRET, altered).is_some());
    let mut altered = compiled(SHARES);
    altered.shares[0].source = "other/".to_owned();
    assert!(refused(SECRET, altered).is_some());
}

#[test]
fn an_operation_that_was_missing_counts_when_its_node_appears() {
    let program = compiled(SENDS);
    let without = |world: World, name: &str| {
        let present = tools(world)
            .into_iter()
            .filter(|tool| !tool.name.starts_with(name))
            .collect();
        kernel_with(present, vec![core("c1", 8)])
    };
    let no_way_out = || without(SECRET, "mail.");
    assert_eq!(
        refused_by(no_way_out(), program.clone()).as_deref(),
        Some(
            "line 4 sends news/a.txt to any destination of mail.send; Share cannot cover a destination that the program does not write"
        )
    );
    assert!(refused_by(without(OPEN, "fs."), program.clone()).is_some());
    assert!(refused(SECRET, program).is_some());

    let mut shared = compiled(SHARES);
    assert!(refused_by(no_way_out(), shared.clone()).is_some());
    let known = ops();
    shared.pin_operations(&|op| {
        let spec = known.iter().find(|spec| spec.name == op)?;
        Some(Offer { spec, node: None })
    });
    assert_eq!(refused_by(no_way_out(), shared), None);
}

#[test]
fn a_shared_secret_leaves_only_where_the_node_takes_it() {
    let mut run = started(SECRET, SHARES);
    let step = reads(&mut run, 0, "the numbers");
    assert!(sent(&step));
    assert!(leaked(&step).is_empty());

    let closed = |files| World {
        files,
        mail_takes: Public,
    };
    assert_eq!(
        refused(closed(Confidential), compiled(SHARES)),
        Some(
            "line 5 sends news/a.txt to team@example.com and the node `mail` takes only public data"
                .to_owned()
        )
    );
    let mut run = started(closed(Public), SHARES);
    located(&mut run, 0);
    becomes_confidential(&mut run, "fs");
    let step = answered(&mut run, 0, "action", "the numbers");
    assert!(!sent(&step));
    assert_eq!(leaked(&step), [Vec::<String>::new()]);
    assert_eq!(blocks(&run), leak_block());
}

#[test]
fn data_that_became_confidential_stops_at_the_way_out() {
    for (source, leaves) in [(SENDS, false), (SHARES, true)] {
        let mut run = started(OPEN, source);
        located(&mut run, 0);
        becomes_confidential(&mut run, "fs");
        let step = answered(&mut run, 0, "action", "the numbers");
        assert_eq!(sent(&step), leaves);
        if !leaves {
            assert_eq!(leaked(&step), [["news/a.txt"]]);
            assert_eq!(blocks(&run), leak_block());
        }
    }
    let mut run = started(OPEN, SENDS);
    becomes_confidential(&mut run, "other");
    assert!(sent(&reads(&mut run, 0, "the numbers")));
}

#[test]
fn a_job_that_waits_to_start_loads_with_the_node_as_it_is_now() {
    let mut config = support::config(1, false, vec![core("c1", 8)]);
    config.tools = tools(OPEN);
    let policies = support::policies(
        vec![CoreId::new("c1")],
        Box::new(support::NeverSwap),
        Box::new(support::Oldest(100)),
    );
    let mut run = Run::new(Kernel::new(config, policies).unwrap());
    let think = compiled("Program busy\n\nThink, into thought\nReturn thought\n");
    run.step(submitted(1, job(think, &[])));
    run.step(submitted(0, job(compiled(SENDS), &[])));
    becomes_confidential(&mut run, "fs");
    says(&mut run, 0, "done");
    let output = run.kernel.job_output(JobId(0)).expect("the job ended");
    assert!(output.starts_with("line 4 sends news/a.txt"), "{output}");
}

const CHAIN: &str = "Program p\n\nRead news/a.txt, into text\nSum up {text}, into summary\nName the topics of {summary}, as a list of text, into topics\nSend {topics} to team@example.com\nReturn \"sent\"\n";

#[test]
fn a_secret_that_went_through_two_models_and_a_list_still_stops() {
    let mut run = started(OPEN, CHAIN);
    reads(&mut run, 0, "the numbers");
    says(&mut run, 1, "they fell");
    becomes_confidential(&mut run, "fs");
    let step = says(&mut run, 2, "[\"sales\", \"costs\"]");
    assert_eq!(leaked(&step), [["news/a.txt"]]);
    assert!(!sent(&step));
}

const BRANCHES: &str = "Program p\n\nRead news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nIf bad is yes:\n  Think it over\nOtherwise:\n  Send \"all is well\" to team@example.com\nReturn \"done\"\n";

#[test]
fn a_way_out_that_depends_on_a_secret_stops_too() {
    let mut run = started(OPEN, BRANCHES);
    reads(&mut run, 0, "the numbers");
    becomes_confidential(&mut run, "fs");
    let step = says(&mut run, 1, "no");
    assert_eq!(leaked(&step), [["news/a.txt"]]);
}

const EARLY: &str = "Program p\n\nRead news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nIf bad is yes:\n  Return \"bad\"\nSend \"all is well\" to team@example.com\nReturn \"done\"\n";

#[test]
fn what_follows_an_early_return_depends_on_its_condition() {
    let mut run = started(OPEN, EARLY);
    reads(&mut run, 0, "the numbers");
    becomes_confidential(&mut run, "fs");
    let step = says(&mut run, 1, "no");
    assert_eq!(leaked(&step), [["news/a.txt"]]);
}

const NESTED: &str = "Program p\nInput polite (public): whether to greet, as yes or no\n\nRead news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nIf bad is no:\n  If polite is yes:\n    Think it over\n  Otherwise:\n    Send \"all is well\" to team@example.com\nReturn \"done\"\n";

#[test]
fn a_condition_counts_inside_the_ones_it_holds() {
    let mut run = Run::new(kernel(OPEN));
    run.step(submitted(0, job(compiled(NESTED), &[("polite", "no")])));
    reads(&mut run, 0, "the numbers");
    becomes_confidential(&mut run, "fs");
    let step = says(&mut run, 1, "no");
    assert_eq!(leaked(&step), [["news/a.txt"]]);
}

const AFTER: &str = "Program p\n\nRead news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nIf bad is yes:\n  Think it over\nSend \"hello\" to team@example.com\nReturn \"done\"\n";

#[test]
fn what_follows_a_closed_branch_is_free() {
    let mut run = started(OPEN, AFTER);
    reads(&mut run, 0, "the numbers");
    becomes_confidential(&mut run, "fs");
    let step = says(&mut run, 1, "no");
    assert!(sent(&step));
}

const REWRITTEN: &str = "Program p\n\nRead news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nSay hello, into greeting\nIf bad is yes:\n  Say goodbye, into greeting\nSend {greeting} to team@example.com\nReturn \"done\"\n";

#[test]
fn a_variable_written_in_a_branch_carries_its_condition() {
    for (bad, leaves) in [("yes", false), ("no", false)] {
        let mut run = started(OPEN, REWRITTEN);
        reads(&mut run, 0, "the numbers");
        says(&mut run, 1, bad);
        becomes_confidential(&mut run, "fs");
        let mut step = says(&mut run, 2, "hello");
        if bad == "yes" {
            step = says(&mut run, 3, "goodbye");
        }
        assert_eq!(sent(&step), leaves, "{bad}");
        assert_eq!(leaked(&step), [["news/a.txt"]], "{bad}");
    }
}

#[test]
fn a_condition_does_not_move_a_step_to_another_core() {
    let mut public = core("open", 8);
    public.max_confidentiality = Public;
    let mut run = Run::new(kernel_with(tools(SECRET), vec![public]));
    let source = "Program p\nInput quiet: whether to stay quiet, as yes or no\n\nIf quiet is no:\n  Say hello\nReturn \"done\"\n";
    let step = run.step(submitted(0, job(compiled(source), &[("quiet", "no")])));
    assert_eq!(invocations(&step).len(), 1);
}

fn agent(can: &str, lines: &str) -> Executable {
    compiled(&format!("Program p\n{can}\n\n{lines}\n"))
}

#[test]
fn a_destination_that_a_model_writes_is_never_shared() {
    let program = agent(
        "Can fs.read in news/, mail.send\nShare news/ with team@example.com",
        "Read news/a.txt, into text\nSend {text} to team@example.com\nTell the team about it, into told\nReturn told",
    );
    let mut run = Run::new(kernel(OPEN));
    run.step(submitted(0, job(program, &[])));
    let step = reads(&mut run, 0, "the numbers");
    assert!(sent(&step));
    answered(&mut run, 1, "action", "ok");
    let turn = run.turns[&2];
    run.call(2, "fs.read", json!({ "path": "news/b.txt" }));
    answered(&mut run, 2, &format!("2-{turn}-0"), "more");
    becomes_confidential(&mut run, "fs");
    let step = run.call(2, "mail.send", json!({ "content": "x", "to": TEAM }));
    assert_eq!(run.answer(2), LEAK);
    assert_eq!(leaked(&step), [["news/"]]);
}

#[test]
fn the_real_place_of_a_link_is_a_source() {
    let program = agent(
        "Can fs.read in docs/, fs.read in news/",
        "Look, into seen\nReturn seen",
    );
    let mut run = Run::new(kernel(SECRET));
    run.step(submitted(0, job(program, &[])));
    let turn = run.turns[&0];
    let link = call("c", "fs.read", json!({ "path": "docs/link" }));
    let mut input = completed(0, turn, None, vec![link], 10);
    if let Input::TurnCompleted { resolved, .. } = &mut input {
        resolved.insert(0, "news/real.txt".to_owned());
    }
    run.step(input);
    answered(&mut run, 0, "c", "x");
    assert_eq!(secrets(&origins_of(&run, 0)), ["docs/", "news/"]);
}

fn approving() -> Policy {
    Policy {
        profile: "careful".to_owned(),
        mode: Mode::Enforce,
        default: Action::Allow,
        rules: vec![Rule {
            name: "mail".to_owned(),
            op: "mail.send".to_owned(),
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
fn an_approval_does_not_let_out_what_became_confidential_meanwhile() {
    for (source, leaves) in [(SENDS, false), (SHARES, true)] {
        let mut run = Run::new(kernel(OPEN));
        let job_spec = JobSpec {
            policy: Some(approving()),
            ..job(compiled(source), &[])
        };
        run.step(submitted(0, job_spec));
        let step = reads(&mut run, 0, "the numbers");
        assert!(!sent(&step));
        becomes_confidential(&mut run, "fs");
        let step = run.step(Input::Approval {
            pid: Pid(1),
            call_id: "action".to_owned(),
            allow: true,
        });
        assert_eq!(sent(&step), leaves);
        assert_eq!(leaked(&step).is_empty(), leaves);
        if !leaves {
            assert_eq!(blocks(&run), leak_block());
        }
    }
}

const AGENT: &str = "Can fs.read in news/, mail.send, sys_clone, sys_pipe, sys_send, sys_recv";

fn agent_started() -> Run {
    let mut run = Run::new(kernel(OPEN));
    let program = agent(AGENT, "Work, into done\nReturn done");
    run.step(submitted(0, job(program, &[])));
    run
}

fn agent_reads(run: &mut Run, pid: u64) {
    let turn = run.turns[&pid];
    run.call(pid, "fs.read", json!({ "path": "news/a.txt" }));
    answered(run, pid, &format!("{pid}-{turn}-0"), "the numbers");
}

fn agent_sends(run: &mut Run, pid: u64) -> Step {
    run.call(pid, "mail.send", json!({ "content": "x", "to": TEAM }))
}

#[test]
fn sources_cross_to_a_clone_to_a_waiter_and_through_a_pipe() {
    let mut run = agent_started();
    agent_reads(&mut run, 0);
    run.call(0, "sys_clone", json!({ "mode": "fork" }));
    assert_eq!(sources(&origins_of(&run, 1)), sources(&origins_of(&run, 0)));

    let mut run = agent_started();
    run.call(0, "sys_clone", json!({ "mode": "fork" }));
    agent_reads(&mut run, 1);
    says(&mut run, 1, "the numbers");
    assert!(!sources(&origins_of(&run, 0)).contains(&"news/".to_owned()));
    run.call(0, "sys_wait", json!({}));
    assert!(sources(&origins_of(&run, 0)).contains(&"news/".to_owned()));

    for waits in [true, false] {
        let mut run = agent_started();
        run.call(0, "sys_pipe", json!({}));
        run.call(0, "sys_clone", json!({ "mode": "fork" }));
        if waits {
            run.call(0, "sys_recv", json!({ "fd": 3 }));
        }
        agent_reads(&mut run, 1);
        run.call(1, "sys_send", json!({ "fd": 4, "message": "the numbers" }));
        becomes_confidential(&mut run, "fs");
        if !waits {
            run.call(0, "sys_recv", json!({ "fd": 3 }));
        }
        let step = agent_sends(&mut run, 0);
        assert_eq!(leaked(&step), [["news/"]], "{waits}");
    }
}

const NOTING: &str = "Can fs.read in news/, sys_mem_read, sys_mem_write";

fn saved(step: &Step) -> (Confidentiality, Taint) {
    step.trace
        .iter()
        .find_map(|event| match event {
            TraceEvent::NoteSaved {
                confidentiality,
                origins,
                ..
            } => Some((*confidentiality, origins.clone())),
            _ => None,
        })
        .expect("a note was saved")
}

fn note_of(world: World) -> (Confidentiality, Taint) {
    let mut run = Run::new(kernel(world));
    let program = agent(NOTING, "Learn, into lesson\nReturn lesson");
    run.step(submitted(0, job(program, &[])));
    agent_reads(&mut run, 0);
    let turn = run.turns[&0];
    run.call(0, SYS_MEM_WRITE, json!({ "text": "the numbers" }));
    let step = run.step(Input::NoteWritten {
        pid: Pid(0),
        call_id: format!("0-{turn}-0"),
        note: "0-0".to_owned(),
    });
    saved(&step)
}

#[test]
fn a_note_remembers_where_its_text_came_from_and_that_it_is_not_trusted() {
    for (world, level) in [(OPEN, Public), (SECRET, Confidential)] {
        let (confidentiality, origins) = note_of(world);
        assert_eq!(confidentiality, level);
        assert_eq!(origins.confidentiality(), level);
        assert_eq!(origins.trust(), Untrusted);
        assert_eq!(sources(&origins), ["news/", "model"]);
    }
}

const REMEMBERS: &str = "Can sys_mem_read\nShare model with team@example.com";

fn recalls(world: World, confidentiality: Confidentiality, origins: Taint) -> (Run, Step) {
    recalls_with(tools(world), confidentiality, origins)
}

fn recalls_with(
    tools: Vec<ToolInfo>,
    confidentiality: Confidentiality,
    origins: Taint,
) -> (Run, Step) {
    let program = agent(
        REMEMBERS,
        "Recall, into memory\nSend {memory} to team@example.com\nReturn \"sent\"",
    );
    let mut run = Run::new(kernel_with(tools, vec![core("c1", 8)]));
    let job_spec = JobSpec {
        notes: vec![Note {
            id: "9-0".to_owned(),
            text: "the numbers".to_owned(),
            confidentiality,
            origins,
            replaces: None,
        }],
        ..job(program, &[])
    };
    run.step(submitted(0, job_spec));
    run.call(0, SYS_MEM_READ, json!({ "address": "note:9-0" }));
    let step = says(&mut run, 0, "the numbers");
    (run, step)
}

#[test]
fn what_a_note_brings_needs_the_share_of_its_real_source() {
    let news = |level| {
        let source = Source::Path {
            node: "fs".to_owned(),
            path: "news/".to_owned(),
        };
        Taint::of(source, Mark::new(level, Untrusted))
    };
    let cases = [
        (
            OPEN,
            Confidential,
            Taint::default(),
            vec!["an unknown source"],
        ),
        (OPEN, Public, news(Public), Vec::new()),
        (OPEN, Confidential, news(Public), vec!["an unknown source"]),
        (OPEN, Confidential, news(Confidential), vec!["news/"]),
        (OPEN, Public, news(Confidential).implied(), vec!["news/"]),
        (SECRET, Public, news(Public), vec!["news/"]),
    ];
    for (world, level, origins, stopped) in cases {
        let (run, step) = recalls(world, level, origins.clone());
        assert_eq!(sent(&step), stopped.is_empty(), "{origins:?}");
        assert_eq!(origins_of(&run, 1).trust(), Untrusted, "{origins:?}");
        assert!(
            origins_of(&run, 1).confidentiality() >= level,
            "{origins:?}"
        );
        if !stopped.is_empty() {
            assert_eq!(leaked(&step), [stopped], "{origins:?}");
        }
    }
}

#[test]
fn a_share_does_not_cover_the_same_folder_of_another_node_in_a_note() {
    for (node, stopped) in [("fs", Vec::new()), ("vault", vec!["news/old.txt"])] {
        let program = agent(
            "Can sys_mem_read\nShare news/ with team@example.com\nShare model with team@example.com",
            "Read news/a.txt, into text\nRecall, into memory\nSend {text} to team@example.com\nSend {memory} to team@example.com\nReturn \"sent\"",
        );
        let kept = Source::Path {
            node: node.to_owned(),
            path: "news/old.txt".to_owned(),
        };
        let mut run = Run::new(kernel(SECRET));
        let job_spec = JobSpec {
            notes: vec![Note {
                id: "9-0".to_owned(),
                text: "the numbers".to_owned(),
                confidentiality: Confidential,
                origins: Taint::of(kept, Mark::new(Confidential, Untrusted)),
                replaces: None,
            }],
            ..job(program, &[])
        };
        run.step(submitted(0, job_spec));
        reads(&mut run, 0, "today");
        run.call(1, SYS_MEM_READ, json!({ "address": "note:9-0" }));
        assert!(sent(&says(&mut run, 1, "the numbers")), "{node}");
        let step = answered(&mut run, 2, "action", "ok");
        assert_eq!(sent(&step), stopped.is_empty(), "{node}");
        assert_eq!(leaked(&step).concat(), stopped, "{node}");
    }
}

fn trusts(step: &Step) -> Vec<(u32, Trust)> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::InstructionEnded { line, trust, .. } => Some((*line, *trust)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_step_that_only_read_the_program_is_trusted() {
    let mut run = started(
        OPEN,
        "Program p\n\nSay hello, into greeting\nReturn greeting\n",
    );
    assert_eq!(trusts(&says(&mut run, 0, "hello")), [(3, Trusted)]);
}

#[test]
fn what_a_node_gives_is_untrusted_until_a_closed_type_holds_it() {
    let source = "Program p\n\nRead news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nExplain {bad}, into reason\nExplain {text} and {reason}, into other\nReturn other\n";
    let mut run = started(OPEN, source);
    assert_eq!(trusts(&reads(&mut run, 0, "x")), [(3, Untrusted)]);
    assert_eq!(trusts(&says(&mut run, 1, "no")), [(4, Untrusted)]);
    assert_eq!(trusts(&says(&mut run, 2, "because")), [(5, Trusted)]);
    assert_eq!(trusts(&says(&mut run, 3, "text")), [(6, Untrusted)]);
}

#[test]
fn an_input_is_untrusted_unless_its_type_is_closed() {
    for (schema, value, trust) in [
        ("a city", "Lima", Untrusted),
        ("a city, as yes or no", "yes", Trusted),
    ] {
        let source = format!(
            "Program p\nInput city (public): {schema}\n\nGreet {{city}}, into greeting\nReturn greeting\n"
        );
        let mut run = Run::new(kernel(OPEN));
        run.step(submitted(0, job(compiled(&source), &[("city", value)])));
        assert_eq!(
            trusts(&says(&mut run, 0, "hello")),
            [(4, trust)],
            "{schema}"
        );
    }
}

#[test]
fn what_the_operator_answers_is_trusted_and_secret() {
    let source = "Program p\n\nRead news/a.txt, into text\nAsk the operator {text}, into reply\nExplain {reply}, into reason\nReturn reason\n";
    for level in [Public, Confidential] {
        let mut run = started(OPEN, source);
        reads(&mut run, 0, "x");
        run.step(Input::External {
            pid: Pid(1),
            event: ExternalEvent::OperatorReply {
                text: "fine".to_owned(),
                confidentiality: level,
            },
        });
        let origins = origins_of(&run, 2);
        assert_eq!(origins.trust(), Trusted);
        assert_eq!(origins.confidentiality(), level);
        assert_eq!(sources(&origins), ["news/a.txt", "operator", "model"]);
    }
}

fn denied(step: &Step) -> Vec<(u64, String, String)> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::GrantDenied {
                pid, op, target, ..
            } => Some((pid.0, op.clone(), target.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn an_operation_that_the_step_does_not_have_leaves_a_trace() {
    let program = agent("Can fs.read in news/", "Look, into seen\nReturn seen");
    for (tool, arguments, target, is_a_block) in [
        ("mail.send", json!({ "content": "x", "to": TEAM }), "", true),
        (
            "fs.write",
            json!({ "path": "news/a.txt", "content": "x" }),
            "news/a.txt",
            true,
        ),
        ("sys_mem_write", json!({ "text": "x" }), "", false),
        ("shell.run", json!({ "path": "news/a.txt" }), "", false),
    ] {
        let mut run = Run::new(kernel(OPEN));
        run.step(submitted(0, job(program.clone(), &[])));
        let step = run.call(0, tool, arguments);
        assert_eq!(denied(&step), [(0, tool.to_owned(), target.to_owned())]);
        assert_eq!(
            !run.kernel.process_blocks(Pid(0)).is_empty(),
            is_a_block,
            "{tool}"
        );
        assert!(tool_runs(&step).is_empty());
    }
}

#[test]
fn a_denied_operation_carries_the_level_of_its_process() {
    let program = agent("Can fs.read in news/", "Look, into seen\nReturn seen");
    for (world, level, told) in [
        (OPEN, Public, "shell.hunter2"),
        (SECRET, Confidential, "unknown operation"),
    ] {
        let mut run = Run::new(kernel(world));
        run.step(submitted(0, job(program.clone(), &[])));
        agent_reads(&mut run, 0);
        let step = run.call(0, "shell.hunter2", json!({}));
        let seen = step.trace.iter().find_map(|event| match event {
            TraceEvent::GrantDenied {
                op,
                confidentiality,
                ..
            } => Some((op.as_str(), *confidentiality)),
            _ => None,
        });
        assert_eq!(seen, Some((told, level)));
    }
}

#[test]
fn a_confidential_process_that_names_a_real_operation_shows_it() {
    let program = agent("Can fs.read in news/", "Look, into seen\nReturn seen");
    for op in ["mail.send", "sys_mem_write"] {
        let mut run = Run::new(kernel(SECRET));
        run.step(submitted(0, job(program.clone(), &[])));
        agent_reads(&mut run, 0);
        let step = run.call(0, op, json!({}));
        assert_eq!(denied(&step), [(0, op.to_owned(), String::new())]);
    }
}

#[test]
fn a_discarded_turn_keeps_what_the_process_knows() {
    let sized = |name: &str, window: u64, level: Confidentiality| {
        let mut sized = core(name, 8);
        sized.context_window = window;
        sized.max_confidentiality = level;
        sized
    };
    let cores = vec![
        sized("narrow", 32_768, Confidential),
        sized("open", 100_000, Public),
        sized("wide", 200_000, Confidential),
    ];
    let source = "Program p\n\nRead news/a.txt, into text\nSum up {text}, into summary\nSend {summary} to team@example.com\nReturn \"sent\"\n";
    let mut run = Run::new(kernel_with(tools(OPEN), cores));
    run.step(submitted(0, job(compiled(source), &[])));
    let core_of = |step: &Step| {
        let mut used = invocations(step).into_iter();
        used.next().map(|(_, _, core)| core.0)
    };
    let step = reads(&mut run, 0, "the numbers");
    assert_eq!(core_of(&step).as_deref(), Some("narrow"));
    becomes_confidential(&mut run, "fs");
    let before = origins_of(&run, 1);
    assert_eq!(secrets(&before), ["news/a.txt"]);

    let answer = json!({ "outcome": "done", "result": "cut" });
    let calls = vec![call("lost", "sys_exit", answer)];
    let step = run.step(completed(1, run.turns[&1], None, calls, 32_700));
    assert_eq!(core_of(&step).as_deref(), Some("wide"));
    assert_eq!(origins_of(&run, 1), before);
    let step = says(&mut run, 1, "they fell");
    assert_eq!(leaked(&step), [["news/a.txt"]]);
}

#[test]
fn an_action_carries_what_it_uses_even_if_the_executable_hides_it() {
    let mut altered = compiled(SENDS);
    for step in &mut altered.body {
        if let Statement::Act { reads, .. } = step {
            reads.clear();
        }
    }
    let mut run = Run::new(kernel(OPEN));
    run.step(submitted(0, job(altered, &[])));
    located(&mut run, 0);
    becomes_confidential(&mut run, "fs");
    let step = answered(&mut run, 0, "action", "the numbers");
    assert_eq!(leaked(&step), [["news/a.txt"]]);
}

#[test]
fn a_secret_in_a_url_is_blocked_even_if_the_executable_hides_it() {
    let mut altered = compiled(
        "Program p\n\nRead news/a.txt, as one of topsecret or other, into name\nFetch https://example.com/{name}, into page\nReturn page\n",
    );
    for step in &mut altered.body {
        if let Statement::Act { reads, .. } = step {
            reads.clear();
        }
    }
    let mut run = Run::new(kernel(OPEN));
    run.step(submitted(0, job(altered, &[])));
    located(&mut run, 0);
    becomes_confidential(&mut run, "fs");
    let step = answered(&mut run, 0, "action", "topsecret");
    assert!(tool_runs(&step).is_empty());
    assert!(step.trace.iter().any(|event| matches!(
        event,
        TraceEvent::LeakBlocked { tool, sources, .. }
            if tool == "http.get" && *sources == ["news/a.txt"]
    )));
}

#[test]
fn an_input_that_the_launch_keeps_confidential_needs_its_share() {
    let source = |share: &str| {
        format!(
            "Program p\nInput city (public): a city\n{share}\nSend {{city}} to team@example.com\nReturn \"sent\"\n"
        )
    };
    let launch = |share: &str, marked: &[&str]| {
        let mut kernel = kernel(OPEN);
        let job_spec = JobSpec {
            confidential: marked.iter().map(|name| (*name).to_owned()).collect(),
            ..job(compiled(&source(share)), &[("city", "Lima")])
        };
        let step = kernel.handle(support::T0, submitted(0, job_spec));
        (sent(&step), kernel.job_output(JobId(0)))
    };
    assert_eq!(launch("", &[]), (true, None));
    let refused = "line 4 sends city to team@example.com; add: Share city with team@example.com";
    assert_eq!(launch("", &["city"]), (false, Some(refused.to_owned())));
    let share = "Share city with team@example.com\n";
    assert_eq!(launch(share, &["city"]), (true, None));
}

#[test]
fn an_answer_is_judged_before_it_arrives_like_when_it_does() {
    let program = agent(
        "Can fs.read in news/, mail.send",
        "Work, into done\nReturn done",
    );
    let mut run = Run::new(kernel(OPEN));
    run.step(submitted(0, job(program, &[])));
    agent_reads(&mut run, 0);
    let mail: ToolCall = call("c", "mail.send", json!({ "content": "x", "to": TEAM }));
    let judged = |run: &Run| {
        run.kernel
            .clearance(Pid(0))
            .of_answer(std::slice::from_ref(&mail))
    };
    assert_eq!(judged(&run), [true]);
    becomes_confidential(&mut run, "fs");
    assert_eq!(judged(&run), [false]);
}

#[test]
fn a_process_that_became_confidential_leaves_a_public_core() {
    let mut open = core("open", 8);
    open.max_confidentiality = Public;
    let mut run = Run::new(kernel_with(tools(OPEN), vec![open]));
    let program = agent("Can fs.read in news/", "Work, into done\nReturn done");
    run.step(submitted(0, job(program, &[])));
    let turn = run.turns[&0];
    run.call(0, "fs.read", json!({ "path": "news/a.txt" }));
    becomes_confidential(&mut run, "fs");
    let step = answered(&mut run, 0, &format!("0-{turn}-0"), "the numbers");
    assert!(invocations(&step).is_empty());
    assert_eq!(
        run.state(0),
        ProcessState::Failed(FailReason::NoPermittedCore)
    );
}

#[test]
fn what_an_approved_call_brings_keeps_its_source() {
    let mut run = Run::new(kernel(SECRET));
    let mut policy = approving();
    policy.rules[0].op = "fs.read".to_owned();
    let job_spec = JobSpec {
        policy: Some(policy),
        ..job(
            compiled(
                "Program p\n\nRead news/a.txt, into text\nExplain {text}, into reason\nReturn reason\n",
            ),
            &[],
        )
    };
    run.step(submitted(0, job_spec));
    located(&mut run, 0);
    run.step(Input::Approval {
        pid: Pid(0),
        call_id: "action".to_owned(),
        allow: true,
    });
    answered(&mut run, 0, "action", "the numbers");
    assert_eq!(secrets(&origins_of(&run, 1)), ["news/a.txt"]);
}

const TOLD_BY_A_SECRET: &str = "Program p\nShare news/a.txt with team@example.com\n\nRead news/a.txt, into text\nDecide whether {text} is bad: yes or no, into bad\nIf bad is no:\n  Send \"all is well\" to team@example.com\nReturn \"done\"\n";

#[test]
fn a_shared_condition_still_needs_a_node_that_takes_secrets() {
    for (mail_takes, leaves) in [(Confidential, true), (Public, false)] {
        let open = World {
            files: Public,
            mail_takes,
        };
        let mut run = started(open, TOLD_BY_A_SECRET);
        reads(&mut run, 0, "the numbers");
        becomes_confidential(&mut run, "fs");
        let step = says(&mut run, 1, "no");
        assert_eq!(sent(&step), leaves, "{mail_takes:?}");
        assert_eq!(leaked(&step).is_empty(), leaves, "{mail_takes:?}");
    }
}

#[test]
fn a_note_of_a_node_that_became_confidential_counts_before_the_answer_arrives() {
    let program = agent(
        "Can sys_mem_read, fs.write in out/",
        "Work, into done\nReturn done",
    );
    let source = Source::Path {
        node: "fs".to_owned(),
        path: "news/".to_owned(),
    };
    let note = Note {
        id: "9-0".to_owned(),
        text: "the numbers".to_owned(),
        confidentiality: Public,
        origins: Taint::of(source, Mark::new(Public, Untrusted)),
        replaces: None,
    };
    let mut tools = tools(OPEN);
    for tool in &mut tools {
        if tool.name == "fs.write" {
            tool.ceiling = Public;
        }
    }
    let mut run = Run::new(kernel_with(tools, vec![core("c1", 8)]));
    run.step(submitted(
        0,
        JobSpec {
            notes: vec![note],
            ..job(program, &[])
        },
    ));
    let answer = [
        call("r", SYS_MEM_READ, json!({ "address": "note:9-0" })),
        call("s", "fs.write", json!({ "content": "x", "path": "out/a" })),
    ];
    let judged = |run: &Run| run.kernel.clearance(Pid(0)).of_answer(&answer);
    assert_eq!(judged(&run), [false, true]);
    becomes_confidential(&mut run, "fs");
    assert_eq!(judged(&run), [false, false]);
}

fn with_a_public_folder(world: World) -> Vec<ToolInfo> {
    let mut tools = tools(world);
    for tool in &mut tools {
        if tool.name == "fs.write" {
            tool.ceiling = Public;
        }
    }
    tools
}

fn decided_by_a_secret(tools: Vec<ToolInfo>, cores: Vec<grusmi_abi::CoreSpec>, body: &str) -> Run {
    let source = format!(
        "Program p\nCan sys_mem_write, fs.read in news/\n\nRead news/a.txt, into text\nDecide whether {{text}} is bad: yes or no, into bad\nIf bad is yes:\n{body}\nReturn \"done\"\n"
    );
    let mut run = Run::new(kernel_with(tools, cores));
    run.step(submitted(0, job(compiled(&source), &[])));
    reads(&mut run, 0, "the numbers");
    run
}

#[test]
fn what_a_secret_decided_is_not_written_where_only_public_data_goes() {
    let source = "  Save \"YES\" to out/flag.txt";
    let mut run = decided_by_a_secret(with_a_public_folder(OPEN), vec![core("c1", 8)], source);
    becomes_confidential(&mut run, "fs");
    let step = says(&mut run, 1, "yes");
    assert!(tool_runs(&step).is_empty());
    let is_a_leak = |event: &TraceEvent| matches!(event, TraceEvent::LeakBlocked { tool, .. } if tool == "fs.write");
    assert!(step.trace.iter().any(is_a_leak));
}

#[test]
fn a_program_that_writes_a_secret_where_only_public_data_goes_does_not_load() {
    let refused = |source: &str| {
        let kernel = kernel_with(with_a_public_folder(SECRET), vec![core("c1", 8)]);
        kernel.leak_of(&compiled(source))
    };
    let told = Some(
        "line 4 sends news/a.txt to out/b.txt and the node `fs` takes only public data".to_owned(),
    );
    assert_eq!(
        refused(
            "Program p\n\nRead news/a.txt, into text\nSave {text} to out/b.txt\nReturn \"done\"\n"
        ),
        told
    );
    let decided = "Program p\nInput quiet: whether to stay quiet, as yes or no\n\nIf quiet is no:\n  Save \"x\" to out/b.txt\nReturn \"done\"\n";
    let told = "line 5 sends quiet to out/b.txt and the node `fs` takes only public data";
    assert_eq!(refused(decided), Some(told.to_owned()));
}

#[test]
fn what_happens_in_a_branch_that_a_secret_decided_is_told_as_a_secret() {
    let ended = |step: &Step| -> Vec<(u32, bool)> {
        step.trace
            .iter()
            .filter_map(|event| match event {
                TraceEvent::InstructionEnded {
                    line, confidential, ..
                } => Some((*line, *confidential)),
                _ => None,
            })
            .collect()
    };
    let started = |body: &str| {
        let mut run = decided_by_a_secret(tools(SECRET), vec![core("c1", 8)], body);
        let step = says(&mut run, 1, "yes");
        (run, step)
    };
    let (mut run, _) = started("  Say hello");
    assert_eq!(ended(&says(&mut run, 2, "hello")), [(7, true)]);

    let (_, step) = started("  Tell the operator \"it is bad\"");
    let told = step.trace.iter().find_map(|event| match event {
        TraceEvent::OperatorTold { confidential, .. } => Some(*confidential),
        _ => None,
    });
    assert_eq!(told, Some(true));

    let (mut run, _) = started("  Say hello");
    let refusal = json!({ "outcome": "failed", "reason": "it is bad" });
    run.call(2, "sys_exit", refusal);
    assert!(run.kernel.job_end(JobId(0)).is_some_and(|end| !end.ok));
    assert!(run.kernel.has_confidential_failure(JobId(0)));
}

#[test]
fn a_note_written_in_a_branch_that_a_secret_decided_is_a_secret() {
    let mut run = decided_by_a_secret(tools(SECRET), vec![core("c1", 8)], "  Say hello");
    says(&mut run, 1, "yes");
    let step = run.call(2, SYS_MEM_WRITE, json!({ "text": "it is bad" }));
    let note = step.outputs.iter().find_map(|output| match output {
        grusmi_abi::Output::WriteNote { call_id, note, .. } => {
            Some((call_id.clone(), note.clone()))
        }
        _ => None,
    });
    let (call_id, note) = note.unwrap();
    let step = run.step(Input::NoteWritten {
        pid: Pid(2),
        call_id,
        note,
    });
    let (level, origins) = saved(&step);
    assert_eq!(level, Confidential);
    assert_eq!(origins.read_confidentiality(), Confidential);
}

#[test]
fn what_a_secret_decided_needs_a_core_for_secrets_once_its_branch_is_over() {
    let source = |after: &str| {
        format!(
            "Program p\nInput quiet: whether to stay quiet, as yes or no\n\nSay hello, into greeting\nIf quiet is no:\n  Say goodbye, into greeting\n  Repeat {{greeting}}, into greeting\n{after}\nReturn \"done\"\n"
        )
    };
    let run_with = |after: &str, quiet: &str| {
        let mut public = core("open", 8);
        public.max_confidentiality = Public;
        let mut run = Run::new(kernel_with(tools(SECRET), vec![public]));
        run.step(submitted(
            0,
            job(compiled(&source(after)), &[("quiet", quiet)]),
        ));
        says(&mut run, 0, "hello");
        if quiet == "no" {
            says(&mut run, 1, "goodbye");
            says(&mut run, 2, "goodbye");
        }
        let last = if quiet == "no" { 3 } else { 1 };
        run.state(last)
    };
    let refused = ProcessState::Failed(FailReason::NoPermittedCore);
    for quiet in ["yes", "no"] {
        assert_eq!(run_with("Explain {greeting}", quiet), refused, "{quiet}");
        assert_ne!(run_with("Say it is over", quiet), refused, "{quiet}");
    }
}

fn public_core() -> grusmi_abi::CoreSpec {
    grusmi_abi::CoreSpec {
        max_confidentiality: Public,
        ..core("open", 8)
    }
}

const SPELLED: &str = "Program p\nInput bits: x, as a list of yes or no\n\nFor each bit in {bits}, collecting label into labels:\n  Say ZERO, into label\n  If bit is yes:\n    Say ONE, into label\n";

#[test]
fn a_list_spelled_by_its_branches_never_reaches_a_public_core() {
    let source = format!("{SPELLED}Summarize {{labels}}\nReturn \"done\"\n");
    let mut run = Run::new(kernel_with(tools(SECRET), vec![public_core()]));
    run.step(submitted(
        0,
        job(compiled(&source), &[("bits", "[true,false]")]),
    ));
    says(&mut run, 0, "ZERO");
    says(&mut run, 1, "ONE");
    says(&mut run, 2, "ZERO");
    let refused = ProcessState::Failed(FailReason::NoPermittedCore);
    assert_eq!(run.state(3), refused);
    assert_eq!(
        run.kernel
            .process_origins(Pid(3))
            .unwrap()
            .confidentiality(),
        Confidential
    );
}

#[test]
fn a_list_spelled_by_its_branches_is_not_saved_where_only_public_data_goes() {
    let source = format!("{SPELLED}Save {{labels}} to out/b.txt\nReturn \"done\"\n");
    let kernel = kernel_with(with_a_public_folder(SECRET), vec![core("c1", 8)]);
    assert_eq!(
        kernel.leak_of(&compiled(&source)).as_deref(),
        Some("line 8 sends bits to out/b.txt and the node `fs` takes only public data")
    );
}

#[test]
fn what_an_item_leaves_in_a_file_is_a_secret_for_the_next_one() {
    let source = "Program p\nInput notes: x, as a list of text\n\nFor each note in {notes}:\n  Read out/last.txt, into last\n  Summarize {last}\n  Save {note} to out/last.txt\nReturn \"done\"\n";
    let mut run = Run::new(kernel_with(
        tools(OPEN),
        vec![public_core(), core("own", 8)],
    ));
    run.step(submitted(
        0,
        job(compiled(source), &[("notes", r#"["one","two"]"#)]),
    ));
    let core_of = |step: &Step| invocations(step)[0].2.0.clone();
    reads(&mut run, 0, "old");
    says(&mut run, 1, "old");
    reads(&mut run, 2, "wrote");
    let step = reads(&mut run, 3, "one");
    assert_eq!(core_of(&step), "own");
    assert_eq!(
        run.kernel
            .process_origins(Pid(4))
            .unwrap()
            .confidentiality(),
        Confidential
    );
}

fn two_folders(taken: &str) -> Vec<ToolInfo> {
    let mut tools = tools(OPEN);
    for (name, class) in [
        (format!("{taken}.read"), OpClass::Observe),
        (format!("{taken}.write"), OpClass::Change),
    ] {
        let known = tools.iter().find(|tool| tool.class == class).unwrap();
        tools.push(ToolInfo {
            name,
            ..known.clone()
        });
    }
    tools
}

fn compiled_with_a_cache(source: &str) -> Executable {
    let mut known = ops();
    known.push(file_op(
        "cache.read",
        OpClass::Observe,
        "Read {path}",
        &["path"],
    ));
    known.push(file_op(
        "cache.write",
        OpClass::Change,
        "Save {content} to {path}",
        &["content", "path"],
    ));
    compile_granting(source, &Phrases::new(&known).unwrap()).unwrap()
}

fn runs(run: &mut Run, pid: u64, output: &str) -> Step {
    located(run, pid);
    answered(run, pid, "action", output)
}

#[test]
fn a_file_keeps_the_sources_of_what_was_saved_in_it() {
    let source = "Program p\n\nRead secret.txt, using fs, into s\nSave {s} to tmp/a.txt, using cache\nRead tmp/a.txt, using cache, into copy\nRead tmp/b.txt, using cache, into other\nSend {other} to team@example.com\nSend {copy} to team@example.com\nReturn \"done\"\n";
    let mut run = Run::new(kernel_with(two_folders("cache"), vec![core("c1", 8)]));
    run.step(submitted(0, job(compiled_with_a_cache(source), &[])));
    reads(&mut run, 0, "the numbers");
    runs(&mut run, 1, "saved");
    becomes_confidential(&mut run, "fs");
    runs(&mut run, 2, "the numbers");
    let step = runs(&mut run, 3, "nothing");
    assert!(sent(&step));
    let step = answered(&mut run, 4, "action", "ok");
    assert!(!sent(&step));
    assert_eq!(leaked(&step), [["secret.txt"]]);
}

const COPIED: &str = "Program p\nShare briefs/ with team@example.com\n\nRead reports/secret.txt, into s\nSave {s} to briefs/out.txt\nRead briefs/out.txt, into copy\nSend {copy} to team@example.com\nReturn \"done\"\n";

#[test]
fn a_shared_folder_does_not_share_what_was_copied_into_it() {
    let mut run = started(OPEN, COPIED);
    reads(&mut run, 0, "the numbers");
    runs(&mut run, 1, "saved");
    becomes_confidential(&mut run, "fs");
    let step = runs(&mut run, 2, "the numbers");
    assert!(!sent(&step));
    assert_eq!(leaked(&step), [["reports/secret.txt"]]);
}

fn moved_by_an_agent(steps: &str) -> Run {
    let program = agent(
        "Can fs.read in news/, fs.write in briefs/\nShare briefs/ with team@example.com",
        &format!("Work, into told\n{steps}\nReturn told"),
    );
    let mut run = Run::new(kernel(OPEN));
    run.step(submitted(0, job(program, &[])));
    agent_reads(&mut run, 0);
    run
}

#[test]
fn a_file_that_an_agent_wrote_keeps_what_the_agent_knew() {
    let read = "Read briefs/out.txt, into copy\nSend {copy} to team@example.com";
    for (written, link) in [
        ("briefs/out.txt", None),
        ("briefs/link", Some("briefs/out.txt")),
    ] {
        let mut run = moved_by_an_agent(read);
        let turn = run.turns[&0];
        let write = call("w", "fs.write", json!({ "path": written, "content": "x" }));
        let mut input = completed(0, turn, None, vec![write], 10);
        if let (Input::TurnCompleted { resolved, .. }, Some(link)) = (&mut input, link) {
            resolved.insert(0, link.to_owned());
        }
        run.step(input);
        answered(&mut run, 0, "w", "saved");
        says(&mut run, 0, "copied");
        becomes_confidential(&mut run, "fs");
        let step = runs(&mut run, 1, "x");
        assert_eq!(leaked(&step), [["news/"]], "{written}");
    }
}

#[test]
fn a_folder_and_what_it_holds_are_one_place() {
    let known = |path: &str, resolved: Option<&str>| {
        let source = format!(
            "Program p\n\nRead news/a.txt, into s\nSave {{s}} to out/day/a.txt\nRead {path}, into copy\nExplain {{copy}}, into last\nReturn last\n"
        );
        let mut run = started(OPEN, &source);
        reads(&mut run, 0, "the numbers");
        runs(&mut run, 1, "saved");
        run.step(Input::ActionResolved {
            pid: Pid(2),
            call_id: "action".to_owned(),
            resolved: resolved.map(str::to_owned),
            unresolved: None,
        });
        answered(&mut run, 2, "action", "x");
        sources(&origins_of(&run, 3)).contains(&"news/a.txt".to_owned())
    };
    assert!(known("out/day/a.txt", None));
    assert!(known("out/day", None));
    assert!(!known("out/day/b.txt", None));
    assert!(!known("out/day/a.txt.old", None));
}

#[test]
fn a_file_that_another_agent_writes_while_it_is_read_counts_too() {
    let program = agent(
        "Can fs.read in news/, fs.read in out/, fs.write in out/, sys_clone",
        "Work, into told\nReturn told",
    );
    let mut run = Run::new(kernel(OPEN));
    run.step(submitted(0, job(program, &[])));
    run.call(0, "sys_clone", json!({ "mode": "fork" }));
    agent_reads(&mut run, 1);
    let (reader, writer) = (run.turns[&0], run.turns[&1]);
    run.call(0, "fs.read", json!({ "path": "out/a.txt" }));
    run.call(
        1,
        "fs.write",
        json!({ "path": "out/a.txt", "content": "x" }),
    );
    answered(&mut run, 1, &format!("1-{writer}-0"), "saved");
    assert_eq!(sources(&origins_of(&run, 0)), ["model"]);
    answered(&mut run, 0, &format!("0-{reader}-0"), "x");
    assert_eq!(sources(&origins_of(&run, 0)), ["news/", "out/", "model"]);
}

#[test]
fn a_note_of_any_kind_of_operation_is_sealed_with_its_node() {
    for class in [OpClass::Observe, OpClass::Change, OpClass::Execute] {
        for (level, stopped) in [(Public, false), (Confidential, true)] {
            let mut tools = tools(OPEN);
            tools.push(ToolInfo {
                name: "runner.exec".to_owned(),
                confidentiality: level,
                class,
                effects: class != OpClass::Observe,
                ..tools[0].clone()
            });
            let mark = Mark::new(Public, Untrusted);
            let origins = Taint::of(Source::Node("runner".to_owned()), mark);
            let (_, step) = recalls_with(tools, Public, origins);
            assert_eq!(sent(&step), !stopped, "{class:?}");
            if stopped {
                assert_eq!(leaked(&step), [["runner"]], "{class:?}");
            }
        }
    }
}
