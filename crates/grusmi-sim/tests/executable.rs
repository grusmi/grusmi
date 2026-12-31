use grusmi_abi::{
    CacheKind, Confidentiality, CoreId, CoreSize, CoreSpec, Cost, CpuResponse, DomainId, Feature,
    Finish, Input, JobId, JobSpec, LOG_VERSION, LogKind, LogLine, Output, Pid, ToolCall,
    TraceEvent, Ts, TurnId, Usage,
};
use grusmi_core::{
    AUTO_REPLY, Budget, DEFAULT_CONTEXT_HIGH, DEFAULT_CONTEXT_TARGET, DomainSetup, Kernel,
    KernelConfig, LruPager, Params, Policies, RetrySettings, ToolInfo,
};
use grusmi_hal::{Instr, encode_behavior};
use grusmi_lang::{Phrases, compile};
use grusmi_sched::default_registry;
use grusmi_sim::{Workload, replay, replay_with, run_jobs};
use grusmi_testkit::compile_with_tools;
use serde_json::json;

const SMALL: &str = include_str!("../../../workloads/small.toml");
const TRIAGE: &str = "Program triage\nInput t: a ticket\n\nDecide what {t} is: bug or question, into kind\nIf kind is question:\n  Answer {t} briefly, into answer\n  Return answer\nReturn \"routed\"\n";

fn answer(contains: &str, result: &str) -> Instr {
    Instr::Answer {
        contains: contains.to_owned(),
        result: result.to_owned(),
        out: 5,
    }
}

fn triage_job() -> JobSpec {
    let script = [
        answer("Question:", "question"),
        answer("Answer (variable t) briefly", "short answer"),
    ];
    JobSpec {
        system_prompt: encode_behavior(&script),
        arguments: [("t".to_owned(), "How do I reset it?".to_owned())].into(),
        ..JobSpec::new(compile(TRIAGE, &Phrases::builtin()).unwrap())
    }
}

fn simulate(jobs: Vec<JobSpec>) -> Vec<LogLine> {
    let workload = Workload::parse(SMALL).unwrap();
    run_jobs(&workload, SMALL, &default_registry(), jobs).unwrap()
}

fn events(log: &[LogLine]) -> Vec<TraceEvent> {
    log.iter()
        .filter_map(|line| match line {
            LogLine::Trace { event, .. } => Some(event.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn an_executable_runs_end_to_end_in_the_simulator() {
    let events = events(&simulate(vec![triage_job()]));
    assert!(events.contains(&TraceEvent::ProgramFinished {
        job: JobId(0),
        ok: true,
        output: "short answer".to_owned(),
        blocked: Vec::new(),
    }));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TraceEvent::JobFinished { ok: true, .. }))
    );
    let lines: Vec<u32> = events
        .iter()
        .filter_map(|event| match event {
            TraceEvent::InstructionStarted { line, .. } => Some(*line),
            _ => None,
        })
        .collect();
    assert_eq!(lines, [4, 6]);
}

#[test]
fn the_given_jobs_replace_the_generated_ones() {
    let log = simulate(vec![triage_job(), triage_job()]);
    let finished = events(&log)
        .iter()
        .filter(|event| matches!(event, TraceEvent::ProgramFinished { .. }))
        .count();
    assert_eq!(finished, 2);
}

#[test]
fn an_executable_run_replays_byte_for_byte() {
    let log = simulate(vec![triage_job()]);
    assert!(replay(&log, &default_registry()).unwrap() > 0);
}

const NOTES: &str = "Program notes\nCan fs.read\n\nOpen the secret, into secret\nSummarize {secret}, into summary\nReturn summary\n";

fn ceiling_core(id: &str, input: f64, ceiling: Confidentiality) -> CoreSpec {
    CoreSpec {
        id: CoreId::new(id),
        family: "fake".to_owned(),
        features: vec![Feature::new("tools")],
        context_window: 128_000,
        max_output_tokens: None,
        cost: Cost {
            input,
            output: 0.0,
            cached_input: 0.0,
            cache_write: None,
        },
        concurrency: 2,
        tokens_per_minute: None,
        speed_tps: 50.0,
        cache: CacheKind::None,
        size: CoreSize::Small,
        max_confidentiality: ceiling,
    }
}

fn two_ceiling_kernel() -> Kernel {
    let registry = default_registry();
    let params = Params::from([("quantum".to_owned(), "4".to_owned())]);
    let config = KernelConfig {
        multiprogramming: 4,
        max_waiting: 64,
        max_processes: 8,
        counts_blocked: false,
        budget: Budget {
            soft_tokens: 100_000,
            hard_tokens: 200_000,
        },
        retry: RetrySettings::default(),
        cores: vec![
            ceiling_core("cloud", 0.1, Confidentiality::Public),
            ceiling_core("local", 5.0, Confidentiality::Confidential),
        ],
        tools: vec![ToolInfo {
            name: "fs.read".to_owned(),
            description: "Read a file".to_owned(),
            parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            confidentiality: Confidentiality::Confidential,
            exports: false,
            effects: false,
            ceiling: Confidentiality::Public,
            class: grusmi_abi::device::OpClass::Observe,
            destinations: vec!["path".to_owned()],
            lists_a_folder: false,
        }],
        classes: Vec::new(),
        users: Default::default(),
        stall_after: None,
        operator_timeout: None,
        operator_default: AUTO_REPLY.to_owned(),
        context_high: DEFAULT_CONTEXT_HIGH,
        context_target: DEFAULT_CONTEXT_TARGET,
    };
    let policies = Policies {
        admission: registry.admission("fifo", &Params::new()).unwrap(),
        swapper: registry.swapper("never", &Params::new()).unwrap(),
        domain_select: registry.domain_select("cheapest", &Params::new()).unwrap(),
        domains: vec![DomainSetup {
            id: DomainId::new("default"),
            cores: vec![CoreId::new("cloud"), CoreId::new("local")],
            dispatch: registry.dispatch("round_robin", &params).unwrap(),
            placement: registry.placement("cheapest", &params).unwrap(),
        }],
        pager: Box::new(LruPager),
    };
    Kernel::new(config, policies).unwrap()
}

struct Recorder {
    kernel: Kernel,
    log: Vec<LogLine>,
    now: u64,
}

impl Recorder {
    fn step(&mut self, input: Input) -> Vec<Output> {
        self.now += 10;
        let ts = Ts(self.now);
        self.log.push(LogLine::Input {
            ts,
            input: input.clone(),
        });
        let step = self.kernel.handle(ts, input);
        self.log.extend(
            step.trace
                .into_iter()
                .map(|event| LogLine::Trace { ts, event }),
        );
        let outputs = step.outputs.clone();
        self.log.extend(
            step.outputs
                .into_iter()
                .map(|output| LogLine::recorded(ts, output)),
        );
        outputs
    }

    fn turn_of(&self, pid: u64) -> TurnId {
        self.log
            .iter()
            .rev()
            .find_map(|line| match line {
                LogLine::Trace {
                    event:
                        TraceEvent::TurnStarted {
                            pid: started, turn, ..
                        },
                    ..
                } if started.0 == pid => Some(*turn),
                _ => None,
            })
            .unwrap()
    }

    fn reply(&mut self, pid: u64, name: &str, arguments: serde_json::Value) -> Vec<Output> {
        let turn = self.turn_of(pid);
        self.step(Input::TurnCompleted {
            pid: Pid(pid),
            turn,
            resolved: Default::default(),
            unresolved: Default::default(),
            response: CpuResponse {
                text: None,
                tool_calls: vec![ToolCall {
                    id: format!("{pid}-{}", turn.0),
                    name: name.to_owned(),
                    arguments,
                }],
                finish: Finish::ToolCalls,
                usage: Usage {
                    input: 100,
                    output: 0,
                    cached_input: None,
                    cache_written: None,
                },
                echo: None,
            },
        })
    }
}

#[test]
fn a_program_log_replays_without_divergence() {
    let mut recorder = Recorder {
        kernel: two_ceiling_kernel(),
        log: vec![LogLine::Header {
            version: LOG_VERSION,
            run: String::new(),
            kind: LogKind::Daemon,
            seed: 0,
            workload: String::new(),
        }],
        now: 0,
    };
    recorder.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(JobSpec {
            system_prompt: "agent".to_owned(),
            ..JobSpec::new(compile_with_tools(NOTES))
        }),
    });
    let outputs = recorder.reply(0, "fs.read", json!({ "path": "secret.txt" }));
    let call_id = outputs
        .iter()
        .find_map(|output| match output {
            Output::RunTool { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .unwrap();
    recorder.step(Input::ToolCompleted {
        pid: Pid(0),
        call_id,
        output: "the secret".to_owned(),
        failed: false,
    });
    recorder.reply(0, "sys_exit", json!({ "result": "read" }));
    recorder.reply(1, "sys_exit", json!({ "result": "summary" }));
    let events = events(&recorder.log);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, TraceEvent::Migrated { .. }))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, TraceEvent::InstructionEnded { ok: true, .. }))
            .count(),
        2
    );
    let inputs = recorder
        .log
        .iter()
        .filter(|line| matches!(line, LogLine::Input { .. }))
        .count();
    assert_eq!(replay_with(&recorder.log, two_ceiling_kernel()), Ok(inputs));
}
