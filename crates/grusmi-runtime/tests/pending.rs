mod support;

use std::sync::Arc;

use grusmi_abi::{
    BlockReason, CpuError, Dur, ExternalEvent, FailReason, Input, JobId, LogLine, Output, Pid,
    ProcessState, RunPhase, TimerId, TraceEvent, Ts, TurnId,
};
use grusmi_core::Kernel;
use grusmi_devices::DeviceTable;
use grusmi_runtime::{SuspendAfter, WalConfig, pending, still_pending};
use grusmi_sched::default_registry;
use grusmi_sim::restore;
use serde_json::json;
use support::{Reply, calls, config, files, header, program_job, task};
use tempfile::TempDir;

const CAN: &str = "fs.read, fs.write, fs.list, sys_request_human";

struct Recorder {
    config: WalConfig,
    devices: Arc<DeviceTable>,
    _root: TempDir,
}

impl Recorder {
    fn new() -> Recorder {
        let root = TempDir::new().unwrap();
        Recorder {
            config: config(),
            devices: files(&root),
            _root: root,
        }
    }

    fn kernel(&self) -> Kernel {
        self.config
            .build_kernel_with_devices(&default_registry(), &self.devices)
            .unwrap()
    }

    fn record(&self, inputs: Vec<Input>) -> Vec<LogLine> {
        let mut kernel = self.kernel();
        let mut log = vec![header(&self.config, "")];
        for (index, input) in inputs.into_iter().enumerate() {
            let ts = Ts(index as u64 * 10);
            log.push(LogLine::Input {
                ts,
                input: input.clone(),
            });
            let step = kernel.handle(ts, input);
            log.extend(
                step.trace
                    .into_iter()
                    .map(|event| LogLine::Trace { ts, event }),
            );
            log.extend(
                step.outputs
                    .into_iter()
                    .map(|output| LogLine::recorded(ts, output)),
            );
        }
        log
    }

    fn open(&self, log: &[LogLine]) -> Vec<Output> {
        let (kernel, _) = restore(log, self.kernel()).unwrap();
        pending(log, &kernel)
    }

    fn open_after(&self, inputs: Vec<Input>) -> Vec<Output> {
        self.open(&self.record(inputs))
    }
}

fn arrived() -> Input {
    Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(task(CAN, "Fix it")),
    }
}

fn answered(turn: u64, reply: Reply) -> Input {
    Input::TurnCompleted {
        pid: Pid(0),
        turn: TurnId(turn),
        resolved: Default::default(),
        unresolved: Default::default(),
        response: reply.unwrap(),
    }
}

fn labels(outputs: &[Output]) -> Vec<String> {
    outputs
        .iter()
        .map(|output| match output {
            Output::InvokeCpu { pid, turn, .. } => format!("cpu {} {}", pid.0, turn.0),
            Output::RunTool { pid, call_id, .. } => format!("tool {} {call_id}", pid.0),
            Output::ResolveAction { pid, call_id, .. } => format!("resolve {} {call_id}", pid.0),
            Output::SetTimer { timer, .. } => format!("timer {}", timer.0),
            Output::AskOperator { pid, .. } => format!("ask {}", pid.0),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_turn_without_its_answer_is_pending() {
    let recorder = Recorder::new();
    assert_eq!(labels(&recorder.open_after(vec![arrived()])), ["cpu 0 0"]);
    let reply = calls(0, vec![("fs.list", json!({ "path": "." }))]);
    let log = recorder.record(vec![arrived(), answered(0, reply)]);
    assert_eq!(labels(&recorder.open(&log)), ["tool 0 call_0_0"]);
}

#[test]
fn tools_without_a_result_stay_pending_in_their_order() {
    let recorder = Recorder::new();
    let reply = calls(
        0,
        vec![
            ("fs.read", json!({ "path": "a" })),
            ("fs.list", json!({ "path": "." })),
            ("fs.write", json!({ "path": "b", "content": "x" })),
        ],
    );
    let done = Input::ToolCompleted {
        pid: Pid(0),
        call_id: "call_0_0".to_owned(),
        output: "a".to_owned(),
        failed: false,
    };
    let log = recorder.record(vec![arrived(), answered(0, reply), done]);
    assert_eq!(
        labels(&recorder.open(&log)),
        ["tool 0 call_0_1", "tool 0 call_0_2"]
    );
}

#[test]
fn a_tool_answered_out_of_scope_is_not_pending() {
    let recorder = Recorder::new();
    let reply = calls(
        0,
        vec![
            ("fs.read", json!({ "path": "a" })),
            ("fs.write", json!({ "path": "b", "content": "x" })),
        ],
    );
    let denied = Input::ToolOutOfScope {
        pid: Pid(0),
        call_id: "call_0_0".to_owned(),
        op: "fs.read".to_owned(),
        target: "a".to_owned(),
    };
    let log = recorder.record(vec![arrived(), answered(0, reply), denied]);
    assert_eq!(labels(&recorder.open(&log)), ["tool 0 call_0_1"]);
}

#[test]
fn timers_neither_fired_nor_cancelled_are_pending() {
    let recorder = Recorder::new();
    let failed = Input::TurnFailed {
        pid: Pid(0),
        turn: TurnId(0),
        error: CpuError::Transient {
            retry_after: Some(Dur(5)),
        },
    };
    let log = recorder.record(vec![arrived(), failed.clone()]);
    assert_eq!(labels(&recorder.open(&log)), ["timer 0"]);
    let fired = Input::TimerFired { timer: TimerId(0) };
    let log = recorder.record(vec![arrived(), failed, fired]);
    assert_eq!(labels(&recorder.open(&log)), ["cpu 0 1"]);
}

#[test]
fn unanswered_questions_and_their_suspend_timer_are_pending() {
    let recorder = Recorder::new();
    let ask = calls(
        0,
        vec![("sys_request_human", json!({ "question": "Why?" }))],
    );
    let log = recorder.record(vec![arrived(), answered(0, ask.clone())]);
    assert_eq!(labels(&recorder.open(&log)), ["ask 0", "timer 0"]);
    let reply = Input::External {
        pid: Pid(0),
        event: ExternalEvent::OperatorReply {
            text: "because".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        },
    };
    let log = recorder.record(vec![arrived(), answered(0, ask), reply]);
    assert_eq!(labels(&recorder.open(&log)), ["cpu 0 1"]);
}

#[test]
fn a_question_that_expired_is_not_asked_again_after_a_restart() {
    let mut recorder = Recorder::new();
    recorder.config.kernel.operator_timeout = SuspendAfter::After(Dur::from_secs(30));
    recorder.config.kernel.suspend_after = SuspendAfter::Never;
    let ask = |turn: u64, question: &str| {
        let call = ("sys_request_human", json!({ "question": question }));
        answered(turn, calls(0, vec![call]))
    };
    let expired = Input::TimerFired { timer: TimerId(0) };
    let mut inputs = vec![arrived(), ask(0, "Which?")];
    assert_eq!(
        labels(&recorder.open_after(inputs.clone())),
        ["timer 0", "ask 0"]
    );
    inputs.push(expired);
    assert_eq!(labels(&recorder.open_after(inputs.clone())), ["cpu 0 1"]);
    inputs.push(ask(1, "Which one now?"));
    let open = recorder.open_after(inputs);
    let questions: Vec<&str> = open
        .iter()
        .filter_map(|output| match output {
            Output::AskOperator { question, .. } => Some(question.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(questions, ["Which one now?"]);
}

#[test]
fn killed_jobs_leave_nothing_pending() {
    let recorder = Recorder::new();
    let reply = calls(
        0,
        vec![("fs.write", json!({ "path": "b", "content": "x" }))],
    );
    let kill = Input::KillJob { job: JobId(0) };
    let log = recorder.record(vec![arrived(), answered(0, reply), kill]);
    assert!(recorder.open(&log).is_empty(), "{:?}", recorder.open(&log));
}

#[test]
fn restoring_a_log_returns_the_kernel_in_its_logged_state() {
    let recorder = Recorder::new();
    let reply = calls(0, vec![("fs.list", json!({ "path": "." }))]);
    let log = recorder.record(vec![arrived(), answered(0, reply)]);
    let (kernel, inputs) = restore(&log, recorder.kernel()).unwrap();
    assert_eq!(inputs, 2);
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Blocked(BlockReason::Tool))
    );
}

fn output(output: Output) -> LogLine {
    LogLine::Output { ts: Ts(0), output }
}

fn idle() -> Kernel {
    Recorder::new().kernel()
}

fn input(input: Input) -> LogLine {
    LogLine::Input { ts: Ts(1), input }
}

#[test]
fn the_calls_of_an_process_that_ended_are_not_pending() {
    let log = vec![
        output(Output::RunTool {
            pid: Pid(1),
            call_id: "c".to_owned(),
            call_seq: 0,
            tool: "fs.write".to_owned(),
            arguments: json!({}),
            confidentiality: grusmi_abi::Confidentiality::Public,
            scope: Vec::new(),
            resolved: None,
            image: false,
        }),
        LogLine::Trace {
            ts: Ts(1),
            event: TraceEvent::StateChanged {
                pid: Pid(1),
                from: ProcessState::Running(RunPhase::Resolving),
                to: ProcessState::Failed(FailReason::Killed),
            },
        },
    ];
    assert!(pending(&log, &idle()).is_empty());
}

#[test]
fn a_turn_in_flight_comes_back_with_its_full_request() {
    let recorder = Recorder::new();
    let mut kernel = recorder.kernel();
    let sent = kernel
        .handle(Ts(0), arrived())
        .outputs
        .into_iter()
        .find(|output| matches!(output, Output::InvokeCpu { .. }))
        .unwrap();
    let log = recorder.record(vec![arrived()]);
    assert!(
        log.iter()
            .any(|line| matches!(line, LogLine::Invoked { .. }))
    );
    assert_eq!(recorder.open(&log), [sent]);
}

#[test]
fn a_full_model_call_from_an_older_log_stays_pending() {
    let recorder = Recorder::new();
    let log: Vec<LogLine> = recorder.record(vec![arrived()]);
    let mut kernel = recorder.kernel();
    let full: Vec<LogLine> = log
        .iter()
        .map(|line| match line {
            LogLine::Invoked { ts, .. } => LogLine::Output {
                ts: *ts,
                output: kernel
                    .handle(Ts(0), arrived())
                    .outputs
                    .into_iter()
                    .find(|output| matches!(output, Output::InvokeCpu { .. }))
                    .unwrap(),
            },
            other => other.clone(),
        })
        .collect();
    assert_eq!(labels(&recorder.open(&full)), ["cpu 0 0"]);
}

#[test]
fn after_the_restart_steps_only_work_recovered_from_the_log_is_still_pending() {
    let timer = |id: u64| Output::SetTimer {
        timer: TimerId(id),
        at: Ts(100),
    };
    let mut log = vec![output(timer(1)), output(timer(2))];
    let recovered = log.len();
    log.extend([
        input(Input::TimerFired { timer: TimerId(2) }),
        output(timer(3)),
    ]);
    assert_eq!(pending(&log, &idle()), [timer(1), timer(3)]);
    assert_eq!(still_pending(&log, recovered, &idle()), [timer(1)]);
}

#[test]
fn a_note_stays_pending_until_its_answer_or_the_end_of_its_process() {
    let write = |pid: u64, call: &str| Output::WriteNote {
        pid: Pid(pid),
        call_id: call.to_owned(),
        note: format!("0-{pid}"),
        text: "advice".to_owned(),
        replaces: None,
    };
    let mut log = vec![output(write(0, "a")), output(write(1, "b"))];
    assert_eq!(pending(&log, &idle()), [write(0, "a"), write(1, "b")]);
    log.push(input(Input::NoteWritten {
        pid: Pid(0),
        call_id: "a".to_owned(),
        note: "0-0".to_owned(),
    }));
    log.push(LogLine::Trace {
        ts: Ts(1),
        event: TraceEvent::StateChanged {
            pid: Pid(1),
            from: ProcessState::Running(RunPhase::Resolving),
            to: ProcessState::Failed(FailReason::Killed),
        },
    });
    assert!(pending(&log, &idle()).is_empty());
}

#[test]
fn an_interrupted_call_stops_running_and_waits_for_its_approval() {
    let write = json!({ "path": "a.txt", "content": "x" });
    let interrupted = Input::ToolInterrupted {
        pid: Pid(0),
        call_id: "call_0_0".to_owned(),
        call_seq: 0,
        resolved: None,
    };
    let inputs = vec![
        arrived(),
        answered(0, calls(0, vec![("fs.write", write)])),
        interrupted,
    ];
    let open = Recorder::new().open_after(inputs);
    assert!(
        matches!(
            open.as_slice(),
            [Output::AskApproval { call_id, interrupted: true, .. }] if call_id == "call_0_0"
        ),
        "{open:?}"
    );
}

#[test]
fn an_action_waits_for_its_real_path_and_then_for_its_driver() {
    let recorder = Recorder::new();
    let phrases = grusmi_lang::Phrases::new(recorder.devices.specs()).unwrap();
    let source = "Program save\n\nSave \"hello\" to notes/a.txt\nReturn \"done\"\n";
    let program = grusmi_lang::compile(source, &phrases).unwrap();
    let submitted = Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(program_job(program)),
    };
    let resolved = Input::ActionResolved {
        pid: Pid(0),
        call_id: "action".to_owned(),
        resolved: Some("notes/a.txt".to_owned()),
        unresolved: None,
    };
    assert_eq!(
        labels(&recorder.open_after(vec![submitted.clone()])),
        ["resolve 0 action"]
    );
    assert_eq!(
        labels(&recorder.open_after(vec![submitted, resolved])),
        ["tool 0 action"]
    );
}
