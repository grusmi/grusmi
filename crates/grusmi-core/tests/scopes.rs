mod support;

use grusmi_abi::exe::{Capability, Scope};
use grusmi_abi::{
    Action, Block, BlockCause, CpuResponse, Executable, Finish, Grant, Input, JobId, JobSpec, Mode,
    Output, Pid, Policy, Rule, Step as Statement, TraceEvent, TurnId, Usage,
};
use grusmi_core::{Step, ToolInfo, clean_target};
use serde_json::{Value, json};
use support::compile;
use support::{Run, Setup};

fn job(source: &str, policy: Option<Policy>) -> JobSpec {
    JobSpec {
        system_prompt: "instruction process".to_owned(),
        capabilities: Some(vec![
            Grant::Tool(Some("fs.read".to_owned())),
            Grant::Tool(Some("http.get".to_owned())),
        ]),

        policy,
        ..JobSpec::new(compile(source).unwrap())
    }
}

fn started(source: &str, policy: Option<Policy>) -> Run {
    let mut run = Run::new(Setup::default().build());
    run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(job(source, policy)),
    });
    run
}

fn complaining() -> Policy {
    Policy {
        profile: "audit".to_owned(),
        mode: Mode::Complain,
        default: Action::Deny,
        rules: vec![Rule {
            name: "no-reads".to_owned(),
            op: "fs.read".to_owned(),
            path: None,
            kind: None,
            resource: None,
            action: Action::Deny,
            timeout: None,
            otherwise: None,
        }],
    }
}

fn runs(step: &Step) -> Vec<(String, Vec<Scope>)> {
    step.outputs
        .iter()
        .filter_map(|output| match output {
            Output::RunTool { tool, scope, .. } => Some((tool.clone(), scope.clone())),
            _ => None,
        })
        .collect()
}

fn denials(step: &Step) -> Vec<TraceEvent> {
    step.trace
        .iter()
        .filter(|event| matches!(event, TraceEvent::ScopeDenied { .. }))
        .cloned()
        .collect()
}

fn denied(op: &str, target: &str) -> TraceEvent {
    TraceEvent::ScopeDenied {
        pid: Pid(0),
        op: op.to_owned(),
        target: target.to_owned(),
        confidentiality: grusmi_abi::Confidentiality::Public,
    }
}

const DOCS: &str = "Program p\nCan fs.read in docs/\n\nOpen the file, into text\nReturn text\n";
const API: &str =
    "Program p\nCan http.get on api.example.com\n\nGet the page, into text\nReturn text\n";

fn read(run: &mut Run, arguments: Value) -> Step {
    run.call(0, "fs.read", arguments)
}

#[test]
fn an_out_of_scope_path_is_denied_without_dispatch() {
    for (path, target) in [
        ("secret.txt", "secret.txt"),
        ("docs/../secret.txt", "secret.txt"),
        ("docsX/a.txt", "docsX/a.txt"),
        ("docs", "docs"),
    ] {
        let mut run = started(DOCS, None);
        let step = read(&mut run, json!({ "path": path }));
        assert!(runs(&step).is_empty(), "{path}");
        assert_eq!(denials(&step), vec![denied("fs.read", target)], "{path}");
        assert_eq!(
            run.answer(0),
            format!("error: EPERM: out of scope: fs.read {target}")
        );
    }
}

#[test]
fn a_path_that_cannot_be_evaluated_is_denied() {
    for arguments in [
        json!({ "path": "/etc/passwd" }),
        json!({ "path": "../outside.txt" }),
        json!({ "path": 7 }),
        json!({}),
    ] {
        let mut run = started(DOCS, None);
        let step = read(&mut run, arguments.clone());
        assert!(runs(&step).is_empty(), "{arguments}");
        assert_eq!(denials(&step).len(), 1, "{arguments}");
    }
}

#[test]
fn an_out_of_scope_host_is_denied_without_dispatch() {
    for (url, target) in [
        (
            "http://api.example.com.evil.com/",
            "api.example.com.evil.com",
        ),
        ("http://evil.com/?api.example.com", "evil.com"),
        ("https://EVIL.com:8443/x", "evil.com"),
        ("http://user@api.example.com@evil.com/", ""),
        ("api.example.com", ""),
        ("http:evil.com/x://api.example.com", ""),
        ("file://api.example.com/", ""),
        ("ftp://api.example.com/x", ""),
        (" https://api.example.com/", ""),
        ("http://evil.com\\@api.example.com/", "evil.com"),
        ("http://127.0.0.1:8080/x", "127.0.0.1"),
        ("http://[::1]:8080/x", "[::1]"),
    ] {
        let mut run = started(API, None);
        let step = run.call(0, "http.get", json!({ "url": url }));
        assert!(runs(&step).is_empty(), "{url}");
        assert_eq!(denials(&step), vec![denied("http.get", target)], "{url}");
    }
}

#[test]
fn an_operation_that_takes_a_url_reaches_a_host_whatever_its_name() {
    let known = support::tools().into_iter();
    let mut pages = known.filter(|tool| tool.name == "http.get");
    let setup = Setup {
        extra_tools: vec![ToolInfo {
            name: "pages.get".to_owned(),
            ..pages.next().unwrap()
        }],
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    let mut spec = job(&API.replace("http.get", "pages.get"), None);
    spec.capabilities = Some(vec![Grant::Tool(Some("pages.get".to_owned()))]);
    run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(spec),
    });
    let step = run.call(
        0,
        "pages.get",
        json!({ "url": "http://[::1]:8080/x", "path": "a" }),
    );
    assert_eq!(denials(&step), vec![denied("pages.get", "[::1]")]);
}

#[test]
fn the_scheme_of_an_in_scope_url_is_case_insensitive() {
    for url in ["HTTP://api.example.com/x", "HttpS://api.example.com:8443/"] {
        let mut run = started(API, None);
        let step = run.call(0, "http.get", json!({ "url": url }));
        assert!(denials(&step).is_empty(), "{url}");
        assert_eq!(runs(&step).len(), 1, "{url}");
    }
}

#[test]
fn complain_mode_does_not_waive_a_scope() {
    let mut run = started(DOCS, Some(complaining()));
    let step = read(&mut run, json!({ "path": "secret.txt" }));
    assert!(runs(&step).is_empty());
    assert_eq!(denials(&step), vec![denied("fs.read", "secret.txt")]);
    assert!(
        !step
            .trace
            .iter()
            .any(|event| matches!(event, TraceEvent::PolicyWouldBlock { .. }))
    );
}

#[test]
fn an_in_scope_call_carries_its_scopes_to_the_driver() {
    let mut run = started(
        "Program p\nCan fs.read in docs/, fs.read in notes.txt\n\nOpen the file, into text\nReturn text\n",
        None,
    );
    let step = read(&mut run, json!({ "path": "docs/a/b.txt" }));
    assert!(denials(&step).is_empty());
    assert_eq!(
        runs(&step),
        vec![(
            "fs.read".to_owned(),
            vec![
                Scope::Path("docs/".to_owned()),
                Scope::Path("notes.txt".to_owned())
            ]
        )]
    );
    let mut run = started(API, None);
    let step = run.call(
        0,
        "http.get",
        json!({ "url": "https://API.example.com:8443/x" }),
    );
    assert_eq!(
        runs(&step),
        vec![(
            "http.get".to_owned(),
            vec![Scope::Host("api.example.com".to_owned())]
        )]
    );
}

#[test]
fn an_unscoped_capability_leaves_the_whole_node() {
    let mut run = started(
        "Program p\nCan fs.read, fs.read in docs/\n\nOpen the file, into text\nReturn text\n",
        None,
    );
    let step = read(&mut run, json!({ "path": "anywhere.txt" }));
    assert_eq!(runs(&step), vec![("fs.read".to_owned(), Vec::new())]);
}

#[test]
fn a_driver_out_of_scope_becomes_scope_denied() {
    let mut run = started(DOCS, None);
    let step = read(&mut run, json!({ "path": "docs/link/secret.txt" }));
    let call_id = step
        .outputs
        .iter()
        .find_map(|output| match output {
            Output::RunTool { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .unwrap();
    let step = run.step(Input::ToolOutOfScope {
        pid: Pid(0),
        call_id,
        op: "fs.read".to_owned(),
        target: "private/secret.txt".to_owned(),
    });
    assert_eq!(
        denials(&step),
        vec![denied("fs.read", "private/secret.txt")]
    );
    assert_eq!(
        run.answer(0),
        "error: EPERM: out of scope: fs.read private/secret.txt"
    );
}

#[test]
fn a_stale_out_of_scope_answer_is_ignored() {
    let mut run = started(DOCS, None);
    let step = run.step(Input::ToolOutOfScope {
        pid: Pid(0),
        call_id: "nope".to_owned(),
        op: "fs.read".to_owned(),
        target: "x".to_owned(),
    });
    assert!(denials(&step).is_empty());
    assert!(
        step.trace
            .contains(&TraceEvent::StaleIgnored { pid: Pid(0) })
    );
}

#[test]
fn a_block_answered_by_the_driver_is_recorded() {
    let mut run = started(DOCS, None);
    let step = read(&mut run, json!({ "path": "docs/link/secret.txt" }));
    let (_, call_id, _) = support::tool_runs(&step).remove(0);
    run.step(Input::ToolOutOfScope {
        pid: Pid(0),
        call_id,
        op: "fs.read".to_owned(),
        target: "private/secret.txt".to_owned(),
    });
    let step = run.call(0, "sys_exit", json!({ "result": "ok" }));
    assert!(step.trace.contains(&TraceEvent::ResultRejected {
        pid: Pid(0),
        attempt: 1,
        problem: "blocked and not accounted for: `fs.read private/secret.txt`".to_owned(),
    }));
}

fn read_resolved(run: &mut Run, path: &str, resolved: &str) -> Step {
    let turn = run.turns[&0];
    run.step(Input::TurnCompleted {
        pid: Pid(0),
        turn: TurnId(turn),
        response: CpuResponse {
            text: None,
            tool_calls: vec![support::call("c0", "fs.read", json!({ "path": path }))],
            finish: Finish::ToolCalls,
            usage: Usage::default(),
            echo: None,
        },
        resolved: [(0, resolved.to_owned())].into(),
        unresolved: Default::default(),
    })
}

#[test]
fn a_path_that_resolves_outside_the_scope_never_leaves_the_kernel() {
    for resolved in ["private/a.txt", "", "docs"] {
        let mut run = started(DOCS, None);
        let step = read_resolved(&mut run, "docs/link/a.txt", resolved);
        assert!(runs(&step).is_empty(), "{resolved}");
        let target = if resolved.is_empty() { "." } else { resolved };
        assert_eq!(denials(&step), vec![denied("fs.read", target)]);
        assert_eq!(
            run.answer(0),
            format!("error: EPERM: out of scope: fs.read {target}")
        );
    }
}

#[test]
fn a_path_has_to_be_in_scope_as_written_and_as_resolved() {
    let mut run = started(DOCS, None);
    let step = read_resolved(&mut run, "link/a.txt", "docs/a.txt");
    assert!(runs(&step).is_empty());
    assert_eq!(denials(&step), vec![denied("fs.read", "link/a.txt")]);
    let mut run = started(DOCS, None);
    let step = read_resolved(&mut run, "docs/link/a.txt", "docs/real/a.txt");
    assert_eq!(runs(&step).len(), 1);
}

#[test]
fn the_target_of_a_network_call_is_shown_when_it_is_only_a_host_and_a_port() {
    for target in [
        "api.example.com",
        "api.example.com:8443",
        "localhost:11434",
        "127.0.0.1:8080",
        "[::1]",
        "[::1]:8080",
        "[2001:db8::7]:443",
    ] {
        assert_eq!(clean_target(true, target), target);
    }
    for target in [
        "",
        "::1",
        "[::1",
        "[::1]8080",
        "[::1]:port",
        "[::1]:8080/secret",
        "[secret]:8080",
        "[fe80::1%secret]:80",
        "api.example.com:8443/secret",
        "user:secret@api.example.com",
        "https://api.example.com/?q=secret",
    ] {
        assert_eq!(clean_target(true, target), "", "{target}");
    }
}

#[test]
fn an_exit_has_to_name_the_blocked_ipv6_host() {
    let mut run = started(API, None);
    run.call(0, "http.get", json!({ "url": "http://[::1]:8080/x" }));
    let step = run.call(
        0,
        "sys_exit",
        json!({ "result": "ok", "despite": ["http.get"] }),
    );
    assert!(step.trace.contains(&TraceEvent::ResultRejected {
        pid: Pid(0),
        attempt: 1,
        problem: "blocked and not accounted for: `http.get [::1]`".to_owned(),
    }));
}

fn capabilities(text: &str) -> Vec<Capability> {
    text.split(", ")
        .filter(|item| !item.is_empty())
        .map(|item| item.parse().unwrap())
        .collect()
}

fn with_step_permissions(source: &str, steps: &[&str]) -> Executable {
    let mut exe = compile(source).unwrap();
    let mut given = steps.iter();
    for statement in &mut exe.body {
        if let Statement::Instruct { can, .. } = statement
            && let Some(text) = given.next()
        {
            *can = capabilities(text);
        }
    }
    exe
}

fn started_with(exe: Executable) -> Run {
    let mut run = Run::new(
        Setup {
            cores: vec![support::core("c1", 8)],
            multiprogramming: 8,
            ..Setup::default()
        }
        .build(),
    );
    run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(JobSpec::new(exe)),
    });
    run
}

#[test]
fn a_decide_step_is_offered_only_sys_exit() {
    let mut run = Run::new(Setup::default().build());
    run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(job(
            "Program p\nCan fs.read in inbox/\n\nDecide what to do: act or wait, into choice\nReturn choice\n",
            None,
        )),
    });
    assert_eq!(run.kernel.process_tools(Pid(0)).unwrap(), ["sys_exit"]);
}

#[test]
fn a_step_cannot_use_the_permission_of_another_step() {
    let exe = with_step_permissions(
        "Program p\nCan fs.read, fs.write\n\nLook at the notes, into notes\nKeep {notes}, into saved\nReturn saved\n",
        &["fs.read", "fs.write"],
    );
    let mut run = started_with(exe);
    assert_eq!(
        run.kernel.process_tools(Pid(0)).unwrap(),
        ["sys_exit", "fs.read"]
    );
    let step = run.call(0, "fs.write", json!({ "path": "note.txt" }));
    assert!(runs(&step).is_empty());
    assert_eq!(
        run.answer(0),
        "error: EPERM: tool `fs.write` is not granted"
    );
    assert_eq!(
        run.kernel.process_blocks(Pid(0)),
        vec![Block {
            op: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            cause: BlockCause::Grant,
        }]
    );
}

#[test]
fn a_child_keeps_the_scopes_of_its_step() {
    let exe = with_step_permissions(
        "Program p\nCan fs.read in docs/, fs.read in other/, sys_clone\n\nLook at the notes, into notes\nLook at the rest of {notes}, into rest\nReturn rest\n",
        &["fs.read in docs/, sys_clone", "fs.read in other/"],
    );
    let mut run = started_with(exe);
    run.call(
        0,
        "sys_clone",
        json!({ "mode": "fork", "capabilities": ["tool:fs.read"] }),
    );
    assert_eq!(run.answer(0), "clone returned 1");
    let step = run.call(1, "fs.read", json!({ "path": "other/a.txt" }));
    assert!(runs(&step).is_empty());
    assert_eq!(
        step.trace
            .iter()
            .filter(|event| matches!(event, TraceEvent::ScopeDenied { .. }))
            .count(),
        1
    );
    assert_eq!(
        run.answer(1),
        "error: EPERM: out of scope: fs.read other/a.txt"
    );
    let step = run.call(1, "fs.read", json!({ "path": "docs/a.txt" }));
    assert_eq!(
        runs(&step),
        vec![("fs.read".to_owned(), vec![Scope::Path("docs/".to_owned())])]
    );
}

#[test]
fn a_child_that_asks_for_fewer_capabilities_keeps_only_the_scopes_of_those() {
    let exe = with_step_permissions(
        "Program p\nCan fs.read in docs/, fs.write in out/, sys_clone\n\nLook at the notes, into notes\nReturn notes\n",
        &["fs.read in docs/, fs.write in out/, sys_clone"],
    );
    let mut run = started_with(exe);
    run.call(
        0,
        "sys_clone",
        json!({ "mode": "fork", "capabilities": ["tool:fs.write"] }),
    );
    run.call(1, "fs.read", json!({ "path": "docs/a.txt" }));
    assert_eq!(run.answer(1), "error: EPERM: tool `fs.read` is not granted");
    let step = run.call(1, "fs.write", json!({ "path": "out/a.txt" }));
    assert_eq!(
        runs(&step),
        vec![("fs.write".to_owned(), vec![Scope::Path("out/".to_owned())])]
    );
}
