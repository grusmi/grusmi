mod support;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::Scope;
use grusmi_abi::{
    Action, ActionOutcome, Confidentiality, CpuRequest, Dur, Input, JobId, JobSpec, Mode, Output,
    Pid, Policy, Rule, SYS_EXIT, ToolSpec, TraceEvent,
};
use grusmi_core::{Step, ToolInfo};
use serde_json::{Value, json};
use support::{Run, Setup, acting_with, submitted, tool_runs};

fn send() -> OpSpec {
    OpSpec {
        name: "mail.send".to_owned(),
        description: "Send a message".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "text": { "type": "string" },
                "to": { "type": "string" },
                "subject": { "type": "string", "maxLength": 80, "default": "{program}" }
            },
            "required": ["text", "to"]
        }),
        confidentiality: Confidentiality::Public,
        exports: true,
        effects: true,
        class: OpClass::Emit,
        mode: Some("send".to_owned()),
        destinations: vec!["to".to_owned()],
        phrases: vec![
            "Send {text} to {to}".to_owned(),
            "Send {text} to {to} about {subject}".to_owned(),
        ],
        returns: None,
    }
}

const PAGE: &str = "Page {who} with {text}";

fn page() -> OpSpec {
    OpSpec {
        name: "pager.page".to_owned(),
        description: PAGE.to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" }, "who": { "type": "string" } },
            "required": ["text", "who"]
        }),
        mode: Some("page".to_owned()),
        destinations: vec!["who".to_owned()],
        phrases: vec![PAGE.to_owned()],
        ..send()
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

fn started_under(policy: Option<Policy>, source: &str) -> (Run, Step) {
    let ops = [send(), page()];
    let executable = acting_with(&ops, source);
    let setup = Setup {
        extra_tools: ops.into_iter().map(tool).collect(),
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    let job_spec = JobSpec {
        policy,
        ..JobSpec::new(executable)
    };
    let step = run.step(submitted(0, job_spec));
    (run, step)
}

fn started(source: &str) -> (Run, Step) {
    started_under(None, source)
}

fn sent(step: &Step) -> Vec<Value> {
    step.outputs
        .iter()
        .filter_map(|output| match output {
            Output::RunTool { arguments, .. } => Some(arguments.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_parameter_that_asks_for_the_name_of_the_program_receives_it() {
    let (_, step) = started("Program rain-alert\n\nSend \"It rains.\" to team@example.com\n");
    assert_eq!(
        sent(&step),
        [json!({ "text": "It rains.", "to": "team@example.com", "subject": "rain-alert" })]
    );
}

#[test]
fn what_the_line_writes_replaces_the_name_of_the_program() {
    let (_, step) =
        started("Program rain-alert\n\nSend \"It rains.\" to team@example.com about \"Rain\"\n");
    assert_eq!(sent(&step)[0]["subject"], "Rain");
}

const TEAM: &str = "mail to send to team@example.com";
const BOTH: &str = "mail to send to team@example.com and ana@example.com";

fn source(resources: &str, limits: &str) -> String {
    format!(
        "Program watch\n\nAgent using {resources}, up to {limits}, into it:\n  Tell them.\nReturn it\n"
    )
}

fn agent(resources: &str, limits: &str) -> (Run, Step) {
    started(&source(resources, limits))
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

fn mail_tool(step: &Step) -> ToolSpec {
    let mut tools = request(step).tools;
    tools.retain(|tool| tool.name == "mail.send");
    tools.remove(0)
}

fn note(text: &str) -> Value {
    json!({ "text": text })
}

fn answered(run: &mut Run, step: &Step, output: &str, failed: bool) -> Step {
    let mut last = Step::default();
    for (pid, call_id, _) in tool_runs(step) {
        last = run.step(Input::ToolCompleted {
            pid,
            call_id,
            output: output.to_owned(),
            failed,
        });
    }
    last
}

fn sends(run: &mut Run, text: &str) -> Step {
    let step = run.call(0, "mail.send", note(text));
    assert_eq!(sent(&step).len(), 1, "{:?}", step.outputs);
    answered(run, &step, "sent", false)
}

const NO_MESSAGES: &str = "error: EDQUOT: no messages left";

#[test]
fn an_agent_with_one_address_is_not_offered_the_destination() {
    let (_, step) = agent(TEAM, "5 actions and 2 messages");
    let tool = mail_tool(&step);
    let properties = tool.parameters["properties"].as_object().unwrap();
    assert!(!properties.contains_key("to"), "{properties:?}");
    assert!(properties.contains_key("text"));
    assert_eq!(tool.parameters["required"], json!(["text"]));
    assert_eq!(
        tool.description,
        "Send a message. It always goes to team@example.com."
    );
}

#[test]
fn a_description_that_names_its_destination_is_completed_with_it() {
    let described = |resources: &str| {
        let (_, step) = agent(resources, "5 actions and 2 messages");
        let mut tools = request(&step).tools;
        tools.retain(|tool| tool.name == "pager.page");
        tools.remove(0).description
    };
    assert_eq!(
        described("pager to page to ana@example.com"),
        "Page ana@example.com with {text}"
    );
    assert_eq!(
        described("pager to page to ana@example.com and team@example.com"),
        PAGE
    );
}

#[test]
fn an_agent_with_several_addresses_picks_one_of_them() {
    let (_, step) = agent(BOTH, "5 actions and 2 messages");
    let tool = mail_tool(&step);
    assert_eq!(
        tool.parameters["properties"]["to"],
        json!({ "type": "string", "enum": ["ana@example.com", "team@example.com"] })
    );
    assert_eq!(tool.parameters["required"], json!(["text", "to"]));
    assert_eq!(tool.description, "Send a message");
}

#[test]
fn the_kernel_writes_the_only_address() {
    let (mut run, _) = agent(TEAM, "5 actions and 2 messages");
    let step = run.call(0, "mail.send", note("It rains."));
    assert_eq!(
        sent(&step),
        [json!({ "text": "It rains.", "to": "team@example.com", "subject": "watch" })]
    );
    let scopes = step.outputs.iter().find_map(|output| match output {
        Output::RunTool { scope, .. } => Some(scope.clone()),
        _ => None,
    });
    assert_eq!(scopes, Some(Vec::<Scope>::new()));
}

#[test]
fn a_chosen_address_reaches_the_driver_as_it_is_written() {
    let (mut run, _) = agent(BOTH, "5 actions and 2 messages");
    let step = run.call(
        0,
        "mail.send",
        json!({ "text": "x", "to": "ana@example.com" }),
    );
    assert_eq!(sent(&step)[0]["to"], "ana@example.com");
}

#[test]
fn an_agent_may_write_the_domain_in_any_case() {
    for resources in [TEAM, BOTH] {
        let (mut run, _) = agent(resources, "5 actions and 2 messages");
        let arguments = json!({ "text": "x", "to": "team@EXAMPLE.com" });
        let step = run.call(0, "mail.send", arguments);
        assert_eq!(sent(&step)[0]["to"], "team@example.com");
    }
}

#[test]
fn an_address_that_the_line_does_not_write_is_out_of_scope() {
    let eva = json!({ "text": "x", "to": "eva@example.com" });
    for (resources, arguments, shown) in [
        (TEAM, eva.clone(), " eva@example.com"),
        (BOTH, eva, " eva@example.com"),
        (BOTH, note("x"), ""),
        (TEAM, json!({ "text": "x", "to": null }), ""),
        (TEAM, json!({ "text": "x", "to": ["team@example.com"] }), ""),
        (TEAM, json!({ "_raw": "{" }), ""),
        (TEAM, json!("x"), ""),
    ] {
        let (mut run, _) = agent(resources, "5 actions and 1 message");
        let step = run.call(0, "mail.send", arguments.clone());
        assert_eq!(sent(&step), Vec::<Value>::new(), "{arguments}");
        assert_eq!(
            run.answer(0),
            format!("error: EPERM: out of scope: mail.send{shown}"),
            "{arguments}"
        );
        assert_eq!(offered(&step), [SYS_EXIT, "mail.send"]);
    }
}

#[test]
fn an_agent_is_told_how_many_messages_it_may_send() {
    let (_, step) = agent(TEAM, "5 actions and 2 messages");
    let prompt = request(&step).messages[1].text.clone().unwrap();
    assert!(
        prompt.contains("You may use at most 5 actions.\nYou may send at most 2 messages.\n"),
        "{prompt}"
    );
    let (_, step) = agent(TEAM, "5 minutes and 1 message");
    let prompt = request(&step).messages[1].text.clone().unwrap();
    assert!(
        prompt.contains(
            "Tell them.\nWhere each tool works:\n- team@example.com: mail.send\nYou may send at most 1 message.\n"
        ),
        "{prompt}"
    );
}

#[test]
fn an_agent_that_sent_its_messages_goes_on_without_sending() {
    let source = source(&format!("inbox/, {TEAM}"), "9 actions and 2 messages").replace(
        "Program watch\n",
        "Program watch\nShare inbox/ with team@example.com\n",
    );
    let (mut run, _) = started(&source);
    let step = sends(&mut run, "one");
    assert_eq!(offered(&step), [SYS_EXIT, "fs.read", "mail.send"]);
    let step = sends(&mut run, "two");
    assert_eq!(offered(&step), [SYS_EXIT, "fs.read"]);
    let step = run.call(0, "mail.send", note("three"));
    assert_eq!(sent(&step), Vec::<Value>::new());
    assert_eq!(run.answer(0), NO_MESSAGES);
    let step = run.call(0, "fs.read", json!({ "path": "inbox/a.txt" }));
    assert_eq!(tool_runs(&step).len(), 1);
    answered(&mut run, &step, "x", false);
    run.call(0, SYS_EXIT, json!({ "outcome": "done", "result": "ok" }));
    assert!(run.kernel.job_end(JobId(0)).unwrap().ok);
}

#[test]
fn the_messages_of_one_answer_count_one_by_one() {
    let (mut run, _) = agent(TEAM, "9 actions and 2 messages");
    let calls = ["one", "two", "three"].map(|text| ("mail.send", note(text)));
    let step = run.calls(0, calls.to_vec(), 10);
    let texts: Vec<Value> = sent(&step)
        .iter()
        .map(|call| call["text"].clone())
        .collect();
    assert_eq!(texts, ["one", "two"]);
}

#[test]
fn every_kind_of_message_counts_for_the_same_limit() {
    let (mut run, _) = agent(
        &format!("{TEAM}, pager to page to ana"),
        "9 actions and 1 message",
    );
    let calls = vec![("pager.page", note("one")), ("mail.send", note("two"))];
    let step = run.calls(0, calls, 10);
    assert_eq!(sent(&step), [json!({ "text": "one", "who": "ana" })]);
    assert_eq!(run.answer(0), NO_MESSAGES);
}

#[test]
fn a_message_that_failed_or_stayed_in_doubt_counts() {
    for reason in [
        "nothing was sent: the server did not answer",
        "EINTR: the server did not confirm the message; it may have taken effect",
    ] {
        let (mut run, _) = agent(TEAM, "9 actions and 1 message");
        let step = run.call(0, "mail.send", note("one"));
        let step = answered(&mut run, &step, reason, true);
        assert_eq!(offered(&step), [SYS_EXIT], "{reason}");
        let step = run.call(0, "mail.send", note("one"));
        assert_eq!(sent(&step), Vec::<Value>::new());
    }
}

fn interrupted(run: &mut Run, step: &Step) -> (String, Step) {
    let (pid, call_id, _) = tool_runs(step).remove(0);
    let step = run.step(Input::ToolInterrupted {
        pid,
        call_id: call_id.clone(),
        call_seq: 0,
        resolved: None,
    });
    (call_id, step)
}

fn approval(call_id: &str, allow: bool) -> Input {
    Input::Approval {
        pid: Pid(0),
        call_id: call_id.to_owned(),
        allow,
    }
}

#[test]
fn a_message_cut_by_a_restart_counts_once_even_if_it_is_repeated() {
    let (mut run, _) = agent(TEAM, "9 actions and 1 message");
    let first = run.call(0, "mail.send", note("one"));
    let (call_id, _) = interrupted(&mut run, &first);
    let again = run.step(approval(&call_id, true));
    assert_eq!(sent(&again), sent(&first));
    let step = answered(&mut run, &again, "sent", false);
    assert_eq!(offered(&step), [SYS_EXIT]);
}

#[test]
fn a_message_cut_by_a_restart_counts_even_if_it_is_not_repeated() {
    let (mut run, _) = agent(TEAM, "9 actions and 1 message");
    let first = run.call(0, "mail.send", note("one"));
    let (call_id, _) = interrupted(&mut run, &first);
    let step = run.step(approval(&call_id, false));
    assert_eq!(offered(&step), [SYS_EXIT]);
}

fn asking_for(op: &str) -> Policy {
    Policy {
        profile: "careful".to_owned(),
        mode: Mode::Enforce,
        default: Action::Allow,
        rules: vec![Rule {
            name: "sends".to_owned(),
            op: op.to_owned(),
            path: None,
            kind: None,
            resource: None,
            action: Action::Ask,
            timeout: Some(Dur::from_mins(1)),
            otherwise: None,
        }],
    }
}

fn asked(step: &Step) -> String {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::AskApproval { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .expect("the operator was asked")
}

fn described(step: &Step) -> String {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::AskApproval { operation, .. } => Some(operation.describe()),
            _ => None,
        })
        .expect("the operator was asked")
}

#[test]
fn an_approval_says_who_receives_the_message_and_its_subject() {
    let mail = "Send \"It rains.\" to team@example.com";
    for (op, line, shown) in [
        (
            "mail.send",
            format!("{mail} about \"Rain\""),
            "mail.send team@example.com, subject Rain, text of 9 bytes",
        ),
        (
            "mail.send",
            mail.to_owned(),
            "mail.send team@example.com, subject watch, text of 9 bytes",
        ),
        (
            "pager.page",
            "Page ana with \"It rains.\"".to_owned(),
            "pager.page ana, text of 9 bytes",
        ),
    ] {
        let source = format!("Program watch\n\n{line}\n");
        let (mut run, step) = started_under(Some(asking_for(op)), &source);
        assert_eq!(described(&step), shown);
        let policed = step.trace.iter().find_map(|event| match event {
            TraceEvent::PolicyDecided { operation, .. } => Some(operation.describe()),
            _ => None,
        });
        assert_eq!(policed.as_deref(), Some(op));

        let step = run.step(approval(&asked(&step), true));
        let (_, step) = interrupted(&mut run, &step);
        assert_eq!(described(&step), shown);
    }
}

#[test]
fn an_approval_of_an_agent_says_the_address_that_the_kernel_writes() {
    for (resources, arguments, shown) in [
        (TEAM, note("one"), "team@example.com"),
        (
            BOTH,
            json!({ "text": "one", "to": "ana@example.com" }),
            "ana@example.com",
        ),
    ] {
        let source = source(resources, "9 actions and 1 message");
        let (mut run, _) = started_under(Some(asking_for("mail.send")), &source);
        let step = run.call(0, "mail.send", arguments);
        assert_eq!(
            described(&step),
            format!("mail.send {shown}, subject watch, text of 3 bytes")
        );
    }
}

#[test]
fn a_message_the_operator_denied_was_never_tried() {
    let source = source(TEAM, "9 actions and 1 message");
    let (mut run, _) = started_under(Some(asking_for("mail.send")), &source);
    let step = run.call(0, "mail.send", note("one"));
    let step = run.step(approval(&asked(&step), false));
    assert_eq!(offered(&step), [SYS_EXIT, "mail.send"]);
    let step = run.call(0, "mail.send", note("two"));
    let step = run.step(approval(&asked(&step), true));
    assert_eq!(sent(&step)[0]["text"], "two");
}

#[test]
fn an_approved_message_does_not_exceed_what_was_sent_while_it_waited() {
    let resources = format!("{TEAM}, pager to page to ana");
    let source = source(&resources, "9 actions and 1 message");
    let (mut run, _) = started_under(Some(asking_for("mail.send")), &source);
    let calls = vec![("mail.send", note("one")), ("pager.page", note("two"))];
    let step = run.calls(0, calls, 10);
    let waiting = asked(&step);
    assert_eq!(sent(&step), [json!({ "text": "two", "who": "ana" })]);
    answered(&mut run, &step, "paged", false);
    let step = run.step(approval(&waiting, true));
    assert_eq!(sent(&step), Vec::<Value>::new());
    assert_eq!(run.answer(0), NO_MESSAGES);
}

#[test]
fn the_same_inputs_send_the_same_messages() {
    let play = || {
        let (mut run, first) = agent(TEAM, "9 actions and 2 messages");
        let mut steps = vec![first, sends(&mut run, "one"), sends(&mut run, "two")];
        steps.push(run.call(0, "mail.send", note("three")));
        steps
    };
    assert_eq!(play(), play());
}

#[test]
fn a_line_of_the_program_has_no_limit_of_messages() {
    let source = "Program p\n\nSend \"one\" to team@example.com\nSend \"two\" to team@example.com\nReturn \"ok\"\n";
    let (mut run, step) = started(source);
    let (pid, call_id, _) = tool_runs(&step).remove(0);
    let step = run.step(Input::ToolCompleted {
        pid,
        call_id,
        output: "sent".to_owned(),
        failed: false,
    });
    assert_eq!(sent(&step)[0]["text"], "two");
}

fn told(step: &Step) -> Vec<String> {
    step.trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::ActionStarted { op, target, .. } => Some(format!("{op} {target}")),
            TraceEvent::ActionEnded {
                op,
                target,
                outcome: ActionOutcome::Blocked,
                ..
            } => Some(format!("blocked {op} {target}")),
            _ => None,
        })
        .collect()
}

#[test]
fn the_trace_keeps_to_whom_the_subject_and_the_size_but_not_the_text() {
    let (mut run, _) = agent(TEAM, "9 actions and 1 message");
    let message = json!({ "text": "the códe is 1234", "subject": "Rain", "extra": "1234" });
    let step = run.call(0, "mail.send", message);
    assert_eq!(
        told(&step),
        ["mail.send team@example.com, subject Rain, text of 17 bytes"]
    );
    answered(&mut run, &step, "sent", false);
    let step = run.call(0, "mail.send", note("again"));
    assert_eq!(
        told(&step),
        ["blocked mail.send team@example.com, subject watch, text of 5 bytes"]
    );
}
