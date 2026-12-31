mod support;

use grusmi_abi::{
    Action, BlockReason, Dur, Grant, Input, JobId, JobSpec, Mode, Operation, Output, Pid, Policy,
    ProcessState, Rule, TimerId, TraceEvent,
};
use grusmi_core::Step;
use serde_json::json;
use support::{Run, Setup, submitted, task};

fn rule(name: &str, op: &str, path: Option<&str>, action: Action) -> Rule {
    Rule {
        name: name.to_owned(),
        op: op.to_owned(),
        path: path.map(str::to_owned),
        kind: None,
        resource: None,
        action,
        timeout: (action == Action::Ask).then(|| Dur::from_mins(1)),
        otherwise: None,
    }
}

fn guarded(mode: Mode, rules: Vec<Rule>) -> Run {
    guarded_with(Setup::default(), mode, rules)
}

fn guarded_with(setup: Setup, mode: Mode, rules: Vec<Rule>) -> Run {
    guarded_task(setup, mode, rules, &support::everything())
}

fn guarded_task(setup: Setup, mode: Mode, rules: Vec<Rule>, can: &str) -> Run {
    let mut run = Run::new(setup.build());
    run.step(submitted(
        0,
        JobSpec {
            policy: Some(Policy {
                profile: "strict".to_owned(),
                mode,
                default: Action::Allow,
                rules,
            }),
            ..task(can)
        },
    ));
    run
}

fn read(run: &mut Run, path: &str) -> (Step, String) {
    let turn = run.turns[&0];
    let step = run.call(0, "fs.read", json!({ "path": path }));
    (step, format!("0-{turn}-0"))
}

fn ran(step: &Step) -> bool {
    step.outputs
        .iter()
        .any(|output| matches!(output, Output::RunTool { .. }))
}

fn asked(step: &Step) -> Option<(String, Operation, Option<String>)> {
    step.outputs.iter().find_map(|output| match output {
        Output::AskApproval {
            call_id,
            operation,
            rule,
            ..
        } => Some((call_id.clone(), operation.clone(), rule.clone())),
        _ => None,
    })
}

fn timer(step: &Step) -> TimerId {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, .. } => Some(*timer),
            _ => None,
        })
        .expect("a timer was set")
}

fn approve(run: &mut Run, call_id: &str, allow: bool) -> Step {
    run.step(Input::Approval {
        pid: Pid(0),
        call_id: call_id.to_owned(),
        allow,
    })
}

fn guard() -> Vec<Rule> {
    vec![
        rule("secrets", "fs.read", Some("secret/**"), Action::Deny),
        rule("docs", "fs.read", Some("docs/**"), Action::Ask),
    ]
}

#[test]
fn a_denied_operation_never_runs_and_names_its_rule() {
    let mut run = guarded(Mode::Enforce, guard());
    let (step, _) = read(&mut run, "./secret/key");
    assert!(!ran(&step));
    assert_eq!(
        run.answer(0),
        "error: EACCES: denied by policy rule `secrets`"
    );
    assert!(step.trace.contains(&TraceEvent::PolicyDecided {
        pid: Pid(0),
        operation: Operation::tool("fs.read", Some("secret/key")),
        rule: Some("secrets".to_owned()),
        action: Action::Deny,
        confidentiality: grusmi_abi::Confidentiality::Public,
    }));
}

fn read_resolved(run: &mut Run, path: &str, resolved: &str) -> Step {
    let turn = run.turns[&0];
    run.step(Input::TurnCompleted {
        pid: Pid(0),
        turn: grusmi_abi::TurnId(turn),
        response: grusmi_abi::CpuResponse {
            text: None,
            tool_calls: vec![support::call("c0", "fs.read", json!({ "path": path }))],
            finish: grusmi_abi::Finish::ToolCalls,
            usage: grusmi_abi::Usage::default(),
            echo: None,
        },
        resolved: [(0, resolved.to_owned())].into(),
        unresolved: Default::default(),
    })
}

#[test]
fn a_rule_matches_the_resolved_path_of_the_call() {
    let mut run = guarded(Mode::Enforce, guard());
    let step = read_resolved(&mut run, "notes/link/key", "secret/key");
    assert!(!ran(&step));
    assert!(step.trace.contains(&TraceEvent::PolicyDecided {
        pid: Pid(0),
        operation: Operation::tool("fs.read", Some("secret/key")),
        rule: Some("secrets".to_owned()),
        action: Action::Deny,
        confidentiality: grusmi_abi::Confidentiality::Public,
    }));
    let mut run = guarded(Mode::Enforce, guard());
    let step = read_resolved(&mut run, "secret/link", "src/main.rs");
    assert!(ran(&step));
}

#[test]
fn a_call_whose_path_cannot_be_resolved_is_denied() {
    let mut run = guarded(Mode::Complain, guard());
    let turn = run.turns[&0];
    let step = run.step(Input::TurnCompleted {
        pid: Pid(0),
        turn: grusmi_abi::TurnId(turn),
        response: grusmi_abi::CpuResponse {
            text: None,
            tool_calls: vec![support::call(
                "c0",
                "fs.read",
                json!({ "path": "dangling/x" }),
            )],
            finish: grusmi_abi::Finish::ToolCalls,
            usage: grusmi_abi::Usage::default(),
            echo: None,
        },
        resolved: Default::default(),
        unresolved: [(0, "path `dangling/x` cannot be resolved".to_owned())].into(),
    });
    assert!(!ran(&step));
    assert_eq!(
        run.answer(0),
        "error: EACCES: path `dangling/x` cannot be resolved"
    );
}

fn dispatched_path(step: &Step) -> Option<Option<String>> {
    step.outputs.iter().find_map(|output| match output {
        Output::RunTool { resolved, .. } => Some(resolved.clone()),
        _ => None,
    })
}

#[test]
fn the_run_carries_the_path_the_policy_decided_on() {
    let mut run = guarded(Mode::Enforce, guard());
    let step = read_resolved(&mut run, "secret/link", "src/main.rs");
    assert_eq!(dispatched_path(&step), Some(Some("src/main.rs".to_owned())));
}

#[test]
fn an_approved_run_carries_the_path_the_operator_approved() {
    let mut run = guarded(Mode::Enforce, guard());
    let step = read_resolved(&mut run, "notes/link", "docs/guide.md");
    let (call_id, operation, _) = asked(&step).expect("the call needs approval");
    assert_eq!(operation, Operation::tool("fs.read", Some("docs/guide.md")));
    let step = approve(&mut run, &call_id, true);
    assert_eq!(
        dispatched_path(&step),
        Some(Some("docs/guide.md".to_owned()))
    );
}

#[test]
fn an_allowed_operation_runs_without_a_trace() {
    let mut run = guarded(Mode::Enforce, guard());
    let (step, _) = read(&mut run, "src/main.rs");
    assert!(ran(&step));
    assert!(
        !step
            .trace
            .iter()
            .any(|event| matches!(event, TraceEvent::PolicyDecided { .. }))
    );
}

#[test]
fn an_approved_operation_runs_after_the_approval() {
    let mut run = guarded(Mode::Enforce, guard());
    let (step, call_id) = read(&mut run, "docs/plan.md");
    assert!(!ran(&step));
    assert_eq!(
        asked(&step),
        Some((
            call_id.clone(),
            Operation::tool("fs.read", Some("docs/plan.md")),
            Some("docs".to_owned())
        ))
    );
    assert_eq!(run.state(0), ProcessState::Blocked(BlockReason::Approval));
    let step = approve(&mut run, &call_id, true);
    assert!(ran(&step));
    run.step(support::tool_done(0, &call_id));
    assert_eq!(
        run.answer(0),
        grusmi_core::data_frame("fs.read", "tool output")
    );
    assert!(!run.state(0).is_final());
    assert_ne!(run.state(0), ProcessState::Blocked(BlockReason::Approval));
}

#[test]
fn a_rejected_operation_answers_eacces() {
    let mut run = guarded(Mode::Enforce, guard());
    let (_, call_id) = read(&mut run, "docs/plan.md");
    let step = approve(&mut run, &call_id, false);
    assert!(!ran(&step));
    assert_eq!(
        run.answer(0),
        "error: EACCES: policy rule `docs` was not approved"
    );
}

#[test]
fn an_unanswered_approval_takes_its_otherwise() {
    let mut run = guarded(Mode::Enforce, guard());
    let (step, call_id) = read(&mut run, "docs/plan.md");
    let step = run.step(Input::TimerFired {
        timer: timer(&step),
    });
    assert!(!ran(&step));
    assert!(step.trace.contains(&TraceEvent::ApprovalExpired {
        pid: Pid(0),
        call_id: call_id.clone(),
        allow: false,
    }));
    let mut lenient = rule("docs", "fs.read", Some("docs/**"), Action::Ask);
    lenient.otherwise = Some(Action::Allow);
    let mut run = guarded(Mode::Enforce, vec![lenient]);
    let (step, _) = read(&mut run, "docs/plan.md");
    let step = run.step(Input::TimerFired {
        timer: timer(&step),
    });
    assert!(ran(&step));
}

#[test]
fn an_answer_without_a_pending_approval_is_ignored() {
    let mut run = guarded(Mode::Enforce, guard());
    let (_, call_id) = read(&mut run, "docs/plan.md");
    let step = approve(&mut run, "other", true);
    assert!(!ran(&step));
    assert!(
        step.trace
            .contains(&TraceEvent::StaleIgnored { pid: Pid(0) })
    );
    approve(&mut run, &call_id, false);
    let step = approve(&mut run, &call_id, true);
    assert!(!ran(&step));
}

#[test]
fn complain_mode_runs_the_call_and_records_what_it_would_block() {
    let mut run = guarded(Mode::Complain, guard());
    let (step, call_id) = read(&mut run, "secret/key");
    assert!(ran(&step));
    assert!(step.trace.contains(&TraceEvent::PolicyWouldBlock {
        pid: Pid(0),
        operation: Operation::tool("fs.read", Some("secret/key")),
        rule: Some("secrets".to_owned()),
        action: Action::Deny,
    }));
    run.step(support::tool_done(0, &call_id));
    let (step, _) = read(&mut run, "docs/plan.md");
    assert!(ran(&step));
    assert!(asked(&step).is_none());
}

#[test]
fn a_default_deny_names_the_profile() {
    let mut run = Run::new(Setup::default().build());
    run.step(submitted(
        0,
        JobSpec {
            policy: Some(Policy {
                default: Action::Deny,
                ..Policy::default()
            }),
            ..task("fs.read")
        },
    ));
    read(&mut run, "a");
    assert_eq!(
        run.answer(0),
        "error: EACCES: denied by the default of policy profile `default`"
    );
}

#[test]
fn a_question_gets_the_default_answer_when_its_time_runs_out() {
    let mut run = Run::new(
        Setup {
            operator_timeout: Some(Dur::from_mins(5)),
            ..Setup::default()
        }
        .build(),
    );
    run.step(support::job_spec(0));
    let step = run.call(0, "sys_request_human", json!({ "question": "Which?" }));
    let fired = run.step(Input::TimerFired {
        timer: timer(&step),
    });
    assert_eq!(run.answer(0), "No operator is available.");
    assert!(
        fired
            .outputs
            .iter()
            .any(|output| matches!(output, Output::InvokeCpu { .. }))
    );
}

#[test]
fn a_question_answered_in_time_cancels_its_timer() {
    let mut run = Run::new(
        Setup {
            operator_timeout: Some(Dur::from_mins(5)),
            ..Setup::default()
        }
        .build(),
    );
    run.step(support::job_spec(0));
    let step = run.call(0, "sys_request_human", json!({ "question": "Which?" }));
    let timer = timer(&step);
    let answered = run.step(Input::External {
        pid: Pid(0),
        event: grusmi_abi::ExternalEvent::OperatorReply {
            text: "this one".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        },
    });
    assert!(answered.outputs.contains(&Output::CancelTimer { timer }));
    assert_eq!(run.answer(0), "this one");
}

#[test]
fn without_a_timeout_a_question_waits_forever() {
    let mut run = Run::new(Setup::default().build());
    run.step(support::job_spec(0));
    let step = run.call(0, "sys_request_human", json!({ "question": "Which?" }));
    assert!(
        !step
            .outputs
            .iter()
            .any(|output| matches!(output, Output::SetTimer { .. }))
    );
}

fn fetch(run: &mut Run, url: &str) -> (Step, String) {
    let turn = run.turns[&0];
    let step = run.call(0, "http.get", json!({ "url": url }));
    (step, format!("0-{turn}-0"))
}

#[test]
fn an_approval_for_a_fetch_shows_only_its_host() {
    for (url, shown) in [
        (
            "https://allowed.example/hook?token=hunter2",
            "http.get allowed.example",
        ),
        ("https://user:hunter2@allowed.example/", "http.get"),
    ] {
        let mut run = guarded_task(
            Setup::default(),
            Mode::Enforce,
            vec![rule("fetches", "http.get", None, Action::Ask)],
            "http.get",
        );
        let (step, _) = fetch(&mut run, url);
        let (_, operation, rule) = asked(&step).expect("the fetch is asked");
        assert_eq!(operation.describe(), shown);
        assert_eq!(rule, Some("fetches".to_owned()));
    }
}

#[test]
fn a_rule_can_match_the_url_of_a_fetch() {
    let mut run = guarded_task(
        Setup::default(),
        Mode::Enforce,
        vec![rule(
            "blocked",
            "http.get",
            Some("https://blocked.example/**"),
            Action::Deny,
        )],
        "http.get",
    );
    let (blocked, _) = fetch(&mut run, "https://blocked.example/docs/a");
    assert!(!ran(&blocked));
    assert_eq!(
        run.answer(0),
        "error: EACCES: denied by policy rule `blocked`"
    );
    let (other, _) = fetch(&mut run, "https://allowed.example/docs/a");
    assert!(ran(&other));
}

fn guarded_program() -> Run {
    let mut run = Run::new(Setup::default().build());
    run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(JobSpec {
            capabilities: Some(
                ["fs.read", "http.get"]
                    .iter()
                    .map(|op| Grant::Tool(Some((*op).to_owned())))
                    .collect(),
            ),

            policy: Some(Policy {
                profile: "strict".to_owned(),
                mode: Mode::Enforce,
                default: Action::Allow,
                rules: [guard(), vec![rule("web", "http.get", None, Action::Deny)]].concat(),
            }),
            ..JobSpec::new(
                support::compile(
                    "Program p\nCan fs.read, http.get\n\nOpen it, into text\nReturn text\n",
                )
                .unwrap(),
            )
        }),
    });
    run
}

fn rejection(step: &Step) -> Option<String> {
    step.trace.iter().find_map(|event| match event {
        TraceEvent::ResultRejected { problem, .. } => Some(problem.clone()),
        _ => None,
    })
}

fn silent_end(run: &mut Run) -> Option<String> {
    rejection(&run.call(0, "sys_exit", json!({ "result": "ok" })))
}

#[test]
fn a_denied_and_an_expired_approval_are_blocks() {
    let blocked = Some("blocked and not accounted for: `fs.read docs/plan.md`".to_owned());
    let mut run = guarded_program();
    let (_, call_id) = read(&mut run, "docs/plan.md");
    approve(&mut run, &call_id, false);
    assert_eq!(silent_end(&mut run), blocked);

    let mut run = guarded_program();
    let (step, _) = read(&mut run, "docs/plan.md");
    run.step(Input::TimerFired {
        timer: timer(&step),
    });
    assert_eq!(silent_end(&mut run), blocked);

    let mut run = guarded_program();
    let (step, call_id) = read(&mut run, "docs/plan.md");
    assert!(!ran(&step));
    approve(&mut run, &call_id, true);
    run.step(support::tool_done(0, &call_id));
    assert_eq!(silent_end(&mut run), None);
}

#[test]
fn a_policy_denial_is_a_block() {
    let mut run = guarded_program();
    read(&mut run, "./secret/key");
    fetch(&mut run, "https://example.com/x?q=hunter2");
    assert_eq!(
        silent_end(&mut run),
        Some(
            "blocked and not accounted for: `fs.read secret/key`, `http.get example.com`"
                .to_owned()
        )
    );
}

#[test]
fn an_unresolved_path_is_a_block() {
    let mut run = guarded_program();
    let turn = run.turns[&0];
    run.step(Input::TurnCompleted {
        pid: Pid(0),
        turn: grusmi_abi::TurnId(turn),
        resolved: Default::default(),
        unresolved: [(0, "it leaves the root".to_owned())].into(),
        response: grusmi_abi::CpuResponse {
            text: None,
            tool_calls: vec![support::call("c", "fs.read", json!({ "path": "a/link" }))],
            finish: grusmi_abi::Finish::ToolCalls,
            usage: Default::default(),
            echo: None,
        },
    });
    assert_eq!(
        silent_end(&mut run),
        Some("blocked and not accounted for: `fs.read a/link`".to_owned())
    );
}

fn two_reads(run: &mut Run) {
    let turn = run.turns[&0];
    run.calls(
        0,
        vec![
            ("fs.read", json!({ "path": "docs/a.md" })),
            ("fs.read", json!({ "path": "docs/b.md" })),
        ],
        10,
    );
    let first = format!("0-{turn}-0");
    approve(run, &first, true);
    run.step(support::tool_done(0, &first));
}

#[test]
fn a_call_refused_while_another_waits_for_approval_is_a_block() {
    let mut run = guarded_program();
    two_reads(&mut run);
    assert_eq!(
        silent_end(&mut run),
        Some("blocked and not accounted for: `fs.read docs/b.md`".to_owned())
    );
}

#[test]
fn a_refused_call_that_is_asked_again_and_runs_is_not_a_block() {
    let mut run = guarded_program();
    two_reads(&mut run);
    let (_, call_id) = read(&mut run, "docs/b.md");
    approve(&mut run, &call_id, true);
    run.step(support::tool_done(0, &call_id));
    assert_eq!(silent_end(&mut run), None);
}

#[test]
fn a_refused_call_that_is_asked_again_and_denied_is_a_block() {
    let mut run = guarded_program();
    two_reads(&mut run);
    let (_, call_id) = read(&mut run, "docs/b.md");
    approve(&mut run, &call_id, false);
    assert_eq!(
        silent_end(&mut run),
        Some("blocked and not accounted for: `fs.read docs/b.md`".to_owned())
    );
}

#[test]
fn a_policy_decision_never_traces_a_raw_url() {
    let mut run = guarded_program();
    let (step, _) = fetch(&mut run, "https://example.com/x?q=hunter2");
    assert!(step.trace.contains(&TraceEvent::PolicyDecided {
        pid: Pid(0),
        operation: Operation::tool("http.get", Some("example.com")),
        rule: Some("web".to_owned()),
        action: Action::Deny,
        confidentiality: grusmi_abi::Confidentiality::Public,
    }));
    assert!(!format!("{:?}", step.trace).contains("hunter2"));
}

fn web_program() -> Run {
    let mut run = Run::new(Setup::default().build());
    run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(JobSpec {
            capabilities: Some(
                ["http.get", "tests.run"]
                    .iter()
                    .map(|op| Grant::Tool(Some((*op).to_owned())))
                    .collect(),
            ),

            policy: Some(Policy {
                profile: "strict".to_owned(),
                mode: Mode::Enforce,
                default: Action::Allow,
                rules: vec![rule(
                    "admin",
                    "http.get",
                    Some("https://api.example.com/admin/*"),
                    Action::Ask,
                )],
            }),
            ..JobSpec::new(
                support::compile(
                    "Program p\nCan http.get, tests.run\n\nOpen it, into text\nReturn text\n",
                )
                .unwrap(),
            )
        }),
    });
    run
}

fn refused_next_to_an_approval(run: &mut Run, refused: Vec<(&str, serde_json::Value)>) {
    let turn = run.turns[&0];
    let mut calls = vec![(
        "http.get",
        json!({ "url": "https://api.example.com/admin/1" }),
    )];
    calls.extend(refused);
    run.calls(0, calls, 10);
    let first = format!("0-{turn}-0");
    approve(run, &first, true);
    run.step(support::tool_done(0, &first));
}

fn admin(page: u32) -> (&'static str, serde_json::Value) {
    let url = format!("https://api.example.com/admin/{page}");
    ("http.get", json!({ "url": url }))
}

fn fetch_and_finish(run: &mut Run, url: &str) {
    let (step, call_id) = fetch(run, url);
    if asked(&step).is_some() {
        approve(run, &call_id, true);
    }
    run.step(support::tool_done(0, &call_id));
}

const STILL_BLOCKED: &str = "blocked and not accounted for: `http.get api.example.com`";

#[test]
fn another_call_to_the_same_host_does_not_clear_a_refused_one() {
    let mut run = web_program();
    refused_next_to_an_approval(&mut run, vec![admin(2)]);
    fetch_and_finish(&mut run, "https://api.example.com/public");
    fetch_and_finish(&mut run, "https://api.example.com/admin/3");
    assert_eq!(silent_end(&mut run), Some(STILL_BLOCKED.to_owned()));
}

#[test]
fn the_same_call_written_in_another_form_clears_the_refused_one() {
    let mut run = web_program();
    let refused = json!({ "url": "https://api.example.com/admin/2", "note": null });
    refused_next_to_an_approval(&mut run, vec![("http.get", refused)]);
    fetch_and_finish(&mut run, "HTTPS://API.example.com:443/admin/2");
    assert_eq!(silent_end(&mut run), None);
}

#[test]
fn two_refused_calls_to_one_host_are_cleared_one_by_one() {
    let mut run = web_program();
    refused_next_to_an_approval(&mut run, vec![admin(2), admin(3)]);
    fetch_and_finish(&mut run, "https://api.example.com/admin/2");
    assert_eq!(silent_end(&mut run), Some(STILL_BLOCKED.to_owned()));
}

#[test]
fn syscalls_are_denied_by_their_operation() {
    let mut fork = rule("no-fork", "clone", None, Action::Deny);
    fork.kind = Some("fork".to_owned());
    let mut deploy = rule("no-deploy", "acquire", None, Action::Deny);
    deploy.resource = Some("job/deploy".to_owned());
    let mut run = guarded(Mode::Enforce, vec![fork, deploy]);
    for (name, arguments, rule) in [
        ("sys_clone", json!({ "mode": "fork" }), "no-fork"),
        ("sys_acquire", json!({ "name": "job/deploy" }), "no-deploy"),
    ] {
        run.call(0, name, arguments);
        assert_eq!(
            run.answer(0),
            format!("error: EACCES: denied by policy rule `{rule}`")
        );
    }
    assert_eq!(run.kernel.live_processes(), 1);
    run.call(0, "sys_clone", json!({ "mode": "thread" }));
    assert_eq!(run.answer(0), "clone returned 1");
}
