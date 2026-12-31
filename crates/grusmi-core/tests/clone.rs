mod support;

use grusmi_abi::{
    BlockReason, ClassSpec, CloneMode, FailReason, Input, JobId, JobSpec, LockClass, Output, Pid,
    ProcessState, Role, TraceEvent,
};
use grusmi_core::{Dispatch, DispatchView, Kernel, Step, data_frame};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use support::{Run, Setup, submitted, task, tool_done};

fn lock(name: &str) -> ClassSpec {
    ClassSpec {
        name: name.to_owned(),
        lock: LockClass {
            capacity: 1,
            rw: false,
        },
    }
}

fn kernel(classes: Vec<ClassSpec>) -> Kernel {
    Setup {
        cores: vec![support::core("c1", 8)],
        multiprogramming: 8,
        classes,
        ..Setup::default()
    }
    .build()
}

const CLONING: &str = "fs.read, sys_clone, sys_acquire on a";

fn job_spec(max_processes: Option<u32>, can: &str) -> Input {
    submitted(
        0,
        JobSpec {
            max_processes,
            ..task(can)
        },
    )
}

fn started() -> Run {
    let mut run = Run::new(kernel(vec![lock("a")]));
    run.step(job_spec(None, CLONING));
    run
}

fn fork(run: &mut Run, parent: u64, arguments: Value) -> Step {
    let mut arguments = arguments;
    arguments["mode"] = json!("fork");
    run.call(parent, "sys_clone", arguments)
}

fn exit(run: &mut Run, pid: u64, result: &str) -> Step {
    run.call(pid, "sys_exit", json!({ "result": result }))
}

#[test]
fn a_fork_copies_the_conversation_and_answers_each_side() {
    let mut run = started();
    let turn = run.turns[&0];
    let step = run.call(0, "sys_clone", json!({ "mode": "fork" }));
    assert_ne!(run.turns[&0], turn);
    assert!(
        step.outputs
            .iter()
            .all(|output| matches!(output, Output::InvokeCpu { .. })),
        "{:?}",
        step.outputs
    );
    assert!(step.trace.contains(&TraceEvent::Cloned {
        parent: Pid(0),
        child: Pid(1),
        mode: CloneMode::Fork,
    }));
    assert_eq!(
        run.answer(1),
        "clone returned 0 (you are agent 1, child of agent 0)"
    );
    let parent = run.kernel.process_messages(Pid(0)).unwrap().to_vec();
    let child = run.kernel.process_messages(Pid(1)).unwrap().to_vec();
    assert_eq!(child.len(), parent.len());
    assert_eq!(child[..parent.len() - 1], parent[..parent.len() - 1]);
    assert!(step.outputs.iter().any(|output| matches!(
        output,
        Output::InvokeCpu { pid, .. } if *pid == Pid(1)
    )));
    assert_eq!(run.answer(0), "clone returned 1");
}

#[test]
fn sys_clone_must_be_the_only_call_of_its_turn() {
    let mut run = started();
    let step = run.calls(
        0,
        vec![
            ("sys_clone", json!({ "mode": "thread" })),
            ("fs.read", json!({ "path": "a" })),
        ],
        10,
    );
    assert!(
        !step
            .trace
            .iter()
            .any(|event| matches!(event, TraceEvent::Cloned { .. }))
    );
    let texts: Vec<String> = run
        .kernel
        .process_messages(Pid(0))
        .unwrap()
        .iter()
        .filter(|message| message.role == Role::Tool)
        .filter_map(|message| message.text.clone())
        .collect();
    assert!(texts[0].starts_with("error: EINVAL: sys_clone must be the only call"));
}

#[test]
fn flags_that_only_processes_have_are_invalid_on_a_thread() {
    let mut run = started();
    for flags in [
        json!({ "mode": "thread", "max_tokens": 100 }),
        json!({ "mode": "thread", "capabilities": ["tool:fs.read"] }),
        json!({ "mode": "spoon" }),
    ] {
        run.call(0, "sys_clone", flags);
        assert!(
            run.answer(0).starts_with("error: EINVAL"),
            "{}",
            run.answer(0)
        );
    }
    assert_eq!(run.kernel.live_processes(), 1);
}

#[test]
fn a_fork_asks_nothing_of_the_host() {
    let mut run = started();
    let step = fork(&mut run, 0, json!({}));
    assert_eq!(run.answer(0), "clone returned 1");
    let asked: Vec<&Output> = step
        .outputs
        .iter()
        .filter(|output| !matches!(output, Output::InvokeCpu { .. }))
        .collect();
    assert!(asked.is_empty(), "{asked:?}");
}

#[test]
fn vfork_is_not_a_mode() {
    let mut run = started();
    run.call(0, "sys_clone", json!({ "mode": "vfork" }));
    assert_eq!(
        run.answer(0),
        "error: EINVAL: `mode` must be thread or fork"
    );
    assert_eq!(run.kernel.live_processes(), 1);
}

#[test]
fn children_can_only_receive_fewer_capabilities() {
    let mut run = Run::new(kernel(Vec::new()));
    run.step(job_spec(None, "fs.read, sys_clone"));
    run.call(
        0,
        "sys_clone",
        json!({ "mode": "fork", "capabilities": ["tool:tests.run"] }),
    );
    assert_eq!(
        run.answer(0),
        "error: EPERM: `tool:tests.run` is not granted to the parent"
    );
    fork(&mut run, 0, json!({ "capabilities": ["tool:fs.read"] }));
    assert_eq!(run.answer(0), "clone returned 1");
    assert_eq!(
        run.kernel.process_tools(Pid(1)).unwrap(),
        ["sys_exit", "fs.read"]
    );
}

#[test]
fn the_process_limit_answers_eagain() {
    for (limit, answer) in [
        (2, "error: EAGAIN: the job already runs 2 agents"),
        (1, "error: EAGAIN: the job already runs 1 agents"),
    ] {
        let mut run = Run::new(kernel(Vec::new()));
        run.step(job_spec(Some(limit), "sys_clone"));
        for _ in 0..limit {
            run.call(0, "sys_clone", json!({ "mode": "thread" }));
        }
        assert!(run.answer(0).starts_with(answer), "{}", run.answer(0));
    }
}

#[test]
fn waiting_with_no_hang_and_timeouts_answer_without_a_child() {
    let mut run = started();
    run.call(0, "sys_wait", json!({}));
    assert_eq!(run.answer(0), "error: ECHILD: no child to wait for");
    fork(&mut run, 0, json!({}));
    run.call(0, "sys_wait", json!({ "timeout_secs": 0 }));
    assert_eq!(run.answer(0), "no child has finished");
    let step = run.call(0, "sys_wait", json!({ "timeout_secs": 5 }));
    let timer = step
        .outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, .. } => Some(*timer),
            _ => None,
        })
        .unwrap();
    run.step(Input::TimerFired { timer });
    assert_eq!(
        run.answer(0),
        "error: ETIMEDOUT: no child finished within 5 s"
    );
}

#[test]
fn a_parent_waiting_on_a_child_that_needs_its_lock_gets_edeadlk() {
    let mut run = started();
    run.call(0, "sys_acquire", json!({ "name": "a" }));
    assert_eq!(run.answer(0), "acquired");
    fork(&mut run, 0, json!({}));
    run.call(1, "sys_acquire", json!({ "name": "a" }));
    assert_eq!(run.state(1), ProcessState::Blocked(BlockReason::Resource));
    let step = run.call(0, "sys_wait", json!({ "pid": 1 }));
    assert!(run.answer(0).starts_with(
        "error: EDEADLK: waiting would deadlock: agent 1 waits for `a` (held by agent 0)"
    ));
    assert!(
        step.trace
            .iter()
            .any(|event| matches!(event, TraceEvent::WaitDeadlock { .. }))
    );
    assert!(!matches!(run.state(0), ProcessState::Blocked(_)));
}

#[test]
fn a_child_over_its_cap_fails_alone_and_the_job_budget_takes_all() {
    let mut run = started();
    fork(&mut run, 0, json!({ "max_tokens": 100 }));
    run.calls(1, vec![("fs.read", json!({ "path": "a" }))], 150);
    assert_eq!(
        run.state(1),
        ProcessState::Failed(FailReason::BudgetExceeded)
    );
    assert!(!run.state(0).is_final());
    run.call(0, "sys_wait", json!({}));
    assert_eq!(
        run.answer(0),
        format!(
            "agent 1 failed\n{}",
            data_frame("agent 1", "the token budget was exceeded")
        )
    );
    fork(&mut run, 0, json!({}));
    run.calls(2, vec![("fs.read", json!({ "path": "a" }))], 20_000);
    assert_eq!(
        run.state(0),
        ProcessState::Failed(FailReason::BudgetExceeded)
    );
    assert_eq!(
        run.state(2),
        ProcessState::Failed(FailReason::BudgetExceeded)
    );
    assert!(!run.kernel.job_end(JobId(0)).unwrap().ok);
}

#[test]
fn the_job_finishes_with_its_last_process_and_orphans_go_to_init() {
    let mut run = started();
    fork(&mut run, 0, json!({}));
    let step = exit(&mut run, 0, "parent done");
    assert!(
        step.trace
            .contains(&TraceEvent::Reparented { child: Pid(1) })
    );
    assert!(
        !step
            .trace
            .iter()
            .any(|event| matches!(event, TraceEvent::JobFinished { .. }))
    );
    let step = exit(&mut run, 1, "child done");
    assert!(step.trace.contains(&TraceEvent::JobFinished {
        job: JobId(0),
        pid: Pid(0),
        ok: true,
    }));
    assert_eq!(
        run.kernel.job_output(JobId(0)),
        Some("parent done".to_owned())
    );
}

#[test]
fn a_leader_exit_cuts_its_threads_and_kill_takes_every_process() {
    let mut run = started();
    run.call(0, "sys_clone", json!({ "mode": "thread" }));
    exit(&mut run, 0, "done");
    assert_eq!(run.state(1), ProcessState::Failed(FailReason::Killed));
    let mut run = started();
    fork(&mut run, 0, json!({}));
    run.call(0, "sys_clone", json!({ "mode": "thread" }));
    let step = run.step(Input::KillJob { job: JobId(0) });
    for pid in 0..3 {
        assert_eq!(run.state(pid), ProcessState::Failed(FailReason::Killed));
    }
    assert_eq!(
        step.trace
            .iter()
            .filter(|event| matches!(event, TraceEvent::JobFinished { .. }))
            .count(),
        1
    );
}

#[test]
fn a_child_without_a_free_slot_is_born_suspended_and_enters_later() {
    let mut run = Run::new(
        Setup {
            cores: vec![support::core("c1", 8)],
            multiprogramming: 1,
            ..Setup::default()
        }
        .build(),
    );
    run.step(job_spec(None, CLONING));
    run.call(0, "sys_clone", json!({ "mode": "thread" }));
    assert_eq!(run.answer(0), "clone returned 1");
    assert_eq!(run.state(1), ProcessState::Suspended(BlockReason::Child));
    run.call(0, "sys_wait", json!({ "pid": 1 }));
    assert!(matches!(run.state(1), ProcessState::Running(_)));
    exit(&mut run, 1, "joined");
    assert_eq!(
        run.answer(0),
        format!("agent 1 exited\n{}", data_frame("agent 1", "joined"))
    );
}

#[test]
fn a_job_never_runs_more_processes_than_the_kernel_allows() {
    for (wanted, allowed) in [(9, 8), (3, 3), (0, 1)] {
        let mut run = Run::new(kernel(Vec::new()));
        run.step(job_spec(Some(wanted), "sys_clone"));
        for _ in 1..allowed {
            run.call(0, "sys_clone", json!({ "mode": "thread" }));
            assert!(run.answer(0).starts_with("clone returned"), "{wanted}");
        }
        run.call(0, "sys_clone", json!({ "mode": "thread" }));
        assert_eq!(
            run.answer(0),
            format!("error: EAGAIN: the job already runs {allowed} agents (max_processes)")
        );
    }
}

type Seen = Arc<Mutex<Vec<(Vec<(Pid, JobId)>, BTreeMap<JobId, u32>)>>>;

struct Recording(Seen);

impl Dispatch for Recording {
    fn pick(&mut self, view: &DispatchView) -> Option<Pid> {
        let ready = view
            .ready
            .iter()
            .map(|entry| (entry.pid, entry.job))
            .collect();
        self.0.lock().unwrap().push((ready, view.running.clone()));
        view.ready.first().map(|entry| entry.pid)
    }

    fn quantum_turns(&self) -> u32 {
        100
    }
}

#[test]
fn the_dispatcher_sees_the_job_of_each_ready_process_and_the_turns_running_per_job() {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let mut run = Run::new(
        Setup {
            cores: vec![support::core("c1", 8)],
            multiprogramming: 8,
            dispatch: Box::new(Recording(Arc::clone(&seen))),
            ..Setup::default()
        }
        .build(),
    );
    run.step(job_spec(None, CLONING));
    run.call(0, "sys_clone", json!({ "mode": "thread" }));
    run.step(submitted(1, task("")));
    let views = seen.lock().unwrap();
    let (ready, running) = views.last().unwrap();
    assert_eq!(ready, &[(Pid(2), JobId(1))]);
    assert_eq!(running.get(&JobId(0)), Some(&2));
    assert_eq!(running.get(&JobId(1)), None);
}

#[test]
fn a_second_thread_waiting_for_a_collected_child_gets_echild() {
    let mut run = started();
    run.call(0, "sys_clone", json!({ "mode": "thread" }));
    fork(&mut run, 0, json!({}));
    run.call(0, "sys_wait", json!({ "pid": 2 }));
    run.call(1, "sys_wait", json!({ "pid": 2 }));
    exit(&mut run, 2, "done");
    let answers = [run.answer(0), run.answer(1)];
    assert!(
        answers
            .iter()
            .any(|answer| answer.starts_with("agent 2 exited\n")
                && answer.ends_with(&data_frame("agent 2", "done"))),
        "{answers:?}"
    );
    assert!(
        answers
            .iter()
            .any(|answer| answer == "error: ECHILD: no child to wait for"),
        "{answers:?}"
    );
    assert!(!matches!(run.state(0), ProcessState::Blocked(_)));
    assert!(!matches!(run.state(1), ProcessState::Blocked(_)));
}

fn sigxcpu(step: &Step, pid: u64) -> usize {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::InvokeCpu {
                pid: id, request, ..
            } if id.0 == pid => Some(
                request
                    .messages
                    .iter()
                    .filter(|message| {
                        message
                            .text
                            .as_deref()
                            .is_some_and(|text| text.starts_with("SIGXCPU"))
                    })
                    .count(),
            ),
            _ => None,
        })
        .expect("expected a model call")
}

#[test]
fn every_live_process_of_the_job_is_warned_once_and_keeps_working() {
    let mut run = started();
    fork(&mut run, 0, json!({}));
    let parent = format!("0-{}-0", run.turns[&0]);
    let step = run.calls(0, vec![("fs.read", json!({ "path": "a" }))], 10_500);
    assert!(
        step.trace
            .contains(&TraceEvent::BudgetWarned { job: JobId(0) })
    );
    let step = run.step(tool_done(0, &parent));
    assert_eq!(sigxcpu(&step, 0), 1);
    let child = format!("1-{}-0", run.turns[&1]);
    run.calls(1, vec![("fs.read", json!({ "path": "b" }))], 10);
    let step = run.step(tool_done(1, &child));
    assert_eq!(sigxcpu(&step, 1), 1);
    let child = format!("1-{}-0", run.turns[&1]);
    run.calls(1, vec![("fs.read", json!({ "path": "c" }))], 10);
    let step = run.step(tool_done(1, &child));
    assert_eq!(sigxcpu(&step, 1), 1);
    assert!(!run.state(0).is_final());
    assert!(!run.state(1).is_final());
}

#[test]
fn an_process_forked_after_the_warning_is_warned_on_its_first_turn() {
    let mut run = started();
    let parent = format!("0-{}-0", run.turns[&0]);
    run.calls(0, vec![("fs.read", json!({ "path": "a" }))], 10_500);
    run.step(tool_done(0, &parent));
    let step = run.call(0, "sys_clone", json!({ "mode": "fork" }));
    assert_eq!(sigxcpu(&step, 1), 1);
}
