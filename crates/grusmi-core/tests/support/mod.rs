#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::{Scope, Share};
use grusmi_abi::flows::{Flow, OpFacts, Sink, flows};
use grusmi_abi::{
    CacheKind, ClassSpec, Confidentiality, CoreId, CoreSpec, Cost, CpuResponse, DomainId, Dur,
    Executable, Feature, Finish, Grant, Input, JobId, JobSpec, Message, Output, Pid, ProcessState,
    Role, ToolCall, TraceEvent, Ts, TurnId, Usage,
};
use grusmi_core::{
    Admission, AdmissionView, BlockedView, Budget, DEFAULT_CONTEXT_HIGH, DEFAULT_CONTEXT_TARGET,
    Dispatch, DispatchView, DomainSelect, DomainSetup, DomainView, Kernel, KernelConfig, LruPager,
    Pager, Placement, PlacementView, Policies, RetrySettings, Step, Swapper, ToolInfo,
};
use serde_json::{Value, json};

pub const T0: Ts = Ts(0);

pub fn compile(source: &str) -> Result<Executable, grusmi_lang::CompileError> {
    grusmi_testkit::compile_granting(source, &grusmi_lang::Phrases::builtin())
        .map(sharing_with_the_site)
}

const SITE: &str = "example.com";

fn undeclared(executable: &Executable) -> Vec<Flow> {
    let tools = tools();
    let facts = |op: &str| {
        let known = tools.iter().find(|tool| tool.name == op);
        Some(known.map_or_else(OpFacts::unknown, ToolInfo::facts))
    };
    flows(executable, &facts)
        .into_iter()
        .filter(|flow| flow.confidential && !flow.shared)
        .collect()
}

fn sharing_with_the_site(mut executable: Executable) -> Executable {
    let goes_anywhere = |flow: &Flow| matches!(flow.sink, Sink::Anywhere(_));
    if undeclared(&executable).iter().any(goes_anywhere) {
        let mut can = executable.can.clone();
        for capability in &mut can {
            if capability.op == "http.get" && capability.scope.is_none() {
                capability.scope = Some(Scope::Host(SITE.to_owned()));
            }
        }
        executable = executable.with_tools(can);
    }
    for flow in undeclared(&executable) {
        executable
            .shares
            .push(Share::of(0, &flow.source, &flow.sink));
    }
    executable
}

pub fn spoken(name: &str, class: OpClass, phrase: &str, holes: &[&str]) -> OpSpec {
    let properties: serde_json::Map<String, Value> = holes
        .iter()
        .map(|hole| ((*hole).to_owned(), json!({ "type": "string" })))
        .collect();
    OpSpec {
        name: name.to_owned(),
        description: String::new(),
        parameters: json!({ "properties": properties, "required": holes }),
        confidentiality: Confidentiality::Public,
        exports: name == "http.get",
        effects: class != OpClass::Observe,
        class,
        mode: (class == OpClass::Change).then(|| "change".to_owned()),
        destinations: vec![holes[holes.len() - 1].to_owned()],
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

pub fn acting(source: &str) -> Executable {
    acting_with(&[], source)
}

pub fn acting_with(extra: &[OpSpec], source: &str) -> Executable {
    let mut ops = vec![
        spoken("fs.read", OpClass::Observe, "Read {path}", &["path"]),
        spoken(
            "fs.write",
            OpClass::Change,
            "Save {content} to {path}",
            &["content", "path"],
        ),
        spoken("http.get", OpClass::Observe, "Fetch {url}", &["url"]),
        OpSpec {
            mode: Some("play".to_owned()),
            destinations: Vec::new(),
            ..spoken("game.place", OpClass::Change, "Place in {cell}", &["cell"])
        },
    ];
    ops.extend(extra.iter().cloned());
    grusmi_lang::compile(source, &grusmi_lang::Phrases::new(&ops).unwrap()).unwrap()
}

pub fn placing() -> ToolInfo {
    ToolInfo {
        name: "game.place".to_owned(),
        description: "Place a mark".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { "cell": { "type": "string" } },
            "required": ["cell"]
        }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: true,
        ceiling: Confidentiality::Confidential,
        class: OpClass::Change,
        destinations: Vec::new(),
        lists_a_folder: false,
    }
}

pub struct TakeAll;

impl Admission for TakeAll {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId> {
        view.queue
            .iter()
            .take(view.free_slots)
            .map(|queued| queued.job)
            .collect()
    }
}

pub struct NeverSwap;

impl Swapper for NeverSwap {
    fn suspend_after(&mut self, _view: &BlockedView) -> Option<Dur> {
        None
    }
}

pub struct SwapAfter(pub Dur);

impl Swapper for SwapAfter {
    fn suspend_after(&mut self, _view: &BlockedView) -> Option<Dur> {
        Some(self.0)
    }
}

pub struct FirstDomain;

impl DomainSelect for FirstDomain {
    fn select(&mut self, view: &DomainView) -> Option<DomainId> {
        view.candidates
            .first()
            .map(|candidate| candidate.domain.clone())
    }
}

pub struct Oldest(pub u32);

impl Dispatch for Oldest {
    fn pick(&mut self, view: &DispatchView) -> Option<Pid> {
        view.ready.first().map(|entry| entry.pid)
    }

    fn quantum_turns(&self) -> u32 {
        self.0
    }
}

pub struct FirstCore;

impl Placement for FirstCore {
    fn place(&mut self, view: &PlacementView) -> Option<CoreId> {
        view.candidates
            .first()
            .map(|candidate| candidate.core.clone())
    }
}

#[derive(Clone, Default)]
pub struct Views(Arc<Mutex<Vec<PlacementView>>>);

impl Views {
    pub fn of(&self, pid: u64) -> Vec<PlacementView> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|view| view.pid == Pid(pid))
            .cloned()
            .collect()
    }

    pub fn last(&self, pid: u64) -> PlacementView {
        self.of(pid).pop().expect("the process was placed")
    }
}

pub struct Recorder(pub Views);

impl Placement for Recorder {
    fn place(&mut self, view: &PlacementView) -> Option<CoreId> {
        self.0.0.lock().unwrap().push(view.clone());
        view.candidates
            .first()
            .map(|candidate| candidate.core.clone())
    }
}

pub fn core(id: &str, concurrency: u32) -> CoreSpec {
    CoreSpec {
        id: CoreId::new(id),
        family: "fake".to_owned(),
        features: vec![Feature::new("tools")],
        context_window: 128_000,
        max_output_tokens: None,
        cost: Cost {
            input: 1.0,
            output: 2.0,
            cached_input: 0.1,
            cache_write: None,
        },
        concurrency,
        tokens_per_minute: None,
        speed_tps: 50.0,
        cache: CacheKind::None,
        size: grusmi_abi::CoreSize::Small,
        max_confidentiality: grusmi_abi::Confidentiality::Confidential,
    }
}

pub fn tools() -> Vec<ToolInfo> {
    vec![
        ToolInfo {
            name: "fs.read".to_owned(),
            description: "Read a file".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
            confidentiality: Confidentiality::Confidential,
            exports: false,
            effects: false,
            ceiling: Confidentiality::Confidential,
            class: OpClass::Observe,
            destinations: vec!["path".to_owned()],
            lists_a_folder: false,
        },
        ToolInfo {
            name: "fs.write".to_owned(),
            description: "Write a file".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
            confidentiality: Confidentiality::Public,
            exports: false,
            effects: true,
            ceiling: Confidentiality::Confidential,
            class: OpClass::Change,
            destinations: vec!["path".to_owned()],
            lists_a_folder: false,
        },
        ToolInfo {
            name: "http.get".to_owned(),
            description: "Fetch a URL".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "url": { "type": "string" } },
                "required": ["url"]
            }),
            confidentiality: Confidentiality::Public,
            exports: true,
            effects: false,
            ceiling: Confidentiality::Public,
            class: OpClass::Observe,
            destinations: vec!["url".to_owned()],
            lists_a_folder: false,
        },
        ToolInfo {
            name: "tests.run".to_owned(),
            description: "Run the tests".to_owned(),
            parameters: json!({ "type": "object", "properties": {} }),
            confidentiality: Confidentiality::Public,
            exports: false,
            effects: false,
            ceiling: Confidentiality::Confidential,
            class: OpClass::Observe,
            destinations: Vec::new(),
            lists_a_folder: false,
        },
    ]
}

pub fn config(multiprogramming: usize, counts_blocked: bool, cores: Vec<CoreSpec>) -> KernelConfig {
    KernelConfig {
        multiprogramming,
        max_waiting: 64,
        max_processes: 8,
        counts_blocked,
        budget: Budget {
            soft_tokens: 10_000,
            hard_tokens: 20_000,
        },
        retry: RetrySettings::default(),
        cores,
        tools: tools(),
        classes: Vec::new(),
        users: BTreeMap::new(),
        stall_after: None,
        operator_timeout: None,
        operator_default: "No operator is available.".to_owned(),
        context_high: DEFAULT_CONTEXT_HIGH,
        context_target: DEFAULT_CONTEXT_TARGET,
    }
}

pub fn policies(
    cores: Vec<CoreId>,
    swapper: Box<dyn Swapper>,
    dispatch: Box<dyn Dispatch>,
) -> Policies {
    Policies {
        admission: Box::new(TakeAll),
        swapper,
        domain_select: Box::new(FirstDomain),
        domains: vec![DomainSetup {
            id: DomainId::new("main"),
            cores,
            dispatch,
            placement: Box::new(FirstCore),
        }],
        pager: Box::new(LruPager),
    }
}

pub struct Setup {
    pub multiprogramming: usize,
    pub max_waiting: usize,
    pub counts_blocked: bool,
    pub cores: Vec<CoreSpec>,
    pub swapper: Box<dyn Swapper>,
    pub dispatch: Box<dyn Dispatch>,
    pub budget: Budget,
    pub classes: Vec<ClassSpec>,
    pub users: BTreeMap<String, Vec<Grant>>,
    pub placement: Box<dyn Placement>,
    pub stall_after: Option<u32>,
    pub operator_timeout: Option<Dur>,
    pub pager: Box<dyn Pager>,
    pub extra_tools: Vec<ToolInfo>,
}

impl Default for Setup {
    fn default() -> Self {
        Setup {
            multiprogramming: 4,
            max_waiting: 64,
            counts_blocked: false,
            cores: vec![core("c1", 1)],
            swapper: Box::new(NeverSwap),
            dispatch: Box::new(Oldest(100)),
            budget: Budget {
                soft_tokens: 10_000,
                hard_tokens: 20_000,
            },
            classes: Vec::new(),
            users: BTreeMap::new(),
            placement: Box::new(FirstCore),
            stall_after: None,
            operator_timeout: None,
            pager: Box::new(LruPager),
            extra_tools: Vec::new(),
        }
    }
}

impl Setup {
    pub fn try_build(self) -> Result<Kernel, String> {
        let ids = self.cores.iter().map(|spec| spec.id.clone()).collect();
        let mut config = config(self.multiprogramming, self.counts_blocked, self.cores);
        config.max_waiting = self.max_waiting;
        config.budget = self.budget;
        config.classes = self.classes;
        config.users = self.users;
        config.stall_after = self.stall_after;
        config.operator_timeout = self.operator_timeout;
        config.tools.extend(self.extra_tools);
        let mut policies = policies(ids, self.swapper, self.dispatch);
        policies.domains[0].placement = self.placement;
        policies.pager = self.pager;
        Kernel::new(config, policies)
    }

    pub fn build(self) -> Kernel {
        self.try_build().expect("valid test kernel")
    }
}

pub const EVERY_CALL: &str = "sys_clone, sys_pipe, sys_send, sys_recv, sys_close, sys_acquire, sys_mem_write, sys_request_human";
pub const EVERY_TOOL: &str = "fs.read, fs.write, http.get, tests.run";

pub fn program(can: &str, lines: &[&str]) -> Executable {
    let can = if can.is_empty() {
        String::new()
    } else {
        format!("Can {can}\n")
    };
    compile(&format!("Program job\n{can}\n{}\n", lines.join("\n"))).unwrap()
}

pub fn task(can: &str) -> JobSpec {
    described_task(can, "Do the task")
}

pub fn described_task(can: &str, instruction: &str) -> JobSpec {
    let lines = [
        format!("{instruction}, into result"),
        "Return result".to_owned(),
    ];
    let executable = program(can, &[&lines[0], &lines[1]]);
    JobSpec {
        system_prompt: "test process".to_owned(),
        ..JobSpec::new(executable)
    }
}

pub fn everything() -> String {
    format!("{EVERY_TOOL}, {EVERY_CALL}")
}

pub fn submitted(job: u64, job_spec: JobSpec) -> Input {
    Input::JobSubmitted {
        job: JobId(job),
        job_spec: Box::new(job_spec),
    }
}

pub fn refusal(mut kernel: Kernel, job_spec: JobSpec) -> Option<String> {
    let step = kernel.handle(T0, submitted(0, job_spec));
    kernel.check_invariants().unwrap();
    let end = kernel.job_end(JobId(0))?;
    assert!(!end.ok && !end.killed, "{end:?}");
    assert!(step.outputs.is_empty(), "{:?}", step.outputs);
    assert_eq!(kernel.processes(), []);
    kernel.job_output(JobId(0))
}

pub fn job_spec(job: u64) -> Input {
    submitted(job, task(&everything()))
}

pub fn job_described(job: u64, description: &str) -> Input {
    submitted(
        job,
        described_task(&everything(), &format!("Do {description}")),
    )
}

pub fn job_requiring(job: u64, features: &[&str]) -> Input {
    submitted(
        job,
        JobSpec {
            requires: features.iter().map(|name| Feature::new(*name)).collect(),
            ..task(&everything())
        },
    )
}

pub fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments,
    }
}

pub fn completed(
    pid: u64,
    turn: u64,
    text: Option<&str>,
    calls: Vec<ToolCall>,
    tokens: u64,
) -> Input {
    let finish = if calls.is_empty() {
        Finish::Stop
    } else {
        Finish::ToolCalls
    };
    Input::TurnCompleted {
        pid: Pid(pid),
        turn: TurnId(turn),
        resolved: Default::default(),
        unresolved: Default::default(),
        response: CpuResponse {
            text: text.map(str::to_owned),
            tool_calls: calls,
            finish,
            usage: Usage {
                input: tokens,
                output: 0,
                cached_input: None,
                cache_written: None,
            },
            echo: None,
        },
    }
}

pub fn finished(pid: u64, turn: u64, tokens: u64) -> Input {
    let exit = call(
        &format!("exit-{pid}-{turn}"),
        "sys_exit",
        json!({ "outcome": "done", "result": "done" }),
    );
    completed(pid, turn, None, vec![exit], tokens)
}

pub fn tool_done(pid: u64, call_id: &str) -> Input {
    Input::ToolCompleted {
        pid: Pid(pid),
        call_id: call_id.to_owned(),
        output: "tool output".to_owned(),
        failed: false,
    }
}

pub fn invocations(step: &Step) -> Vec<(Pid, TurnId, CoreId)> {
    step.outputs
        .iter()
        .filter_map(|output| match output {
            Output::InvokeCpu {
                pid, turn, core, ..
            } => Some((*pid, *turn, core.clone())),
            _ => None,
        })
        .collect()
}

pub fn tool_runs(step: &Step) -> Vec<(Pid, String, String)> {
    step.outputs
        .iter()
        .filter_map(|output| match output {
            Output::RunTool {
                pid, call_id, tool, ..
            } => Some((*pid, call_id.clone(), tool.clone())),
            _ => None,
        })
        .collect()
}

pub struct Run {
    pub kernel: Kernel,
    pub turns: BTreeMap<u64, u64>,
    pub now: u64,
}

impl Run {
    pub fn new(kernel: Kernel) -> Run {
        Run {
            kernel,
            turns: BTreeMap::new(),
            now: 0,
        }
    }

    pub fn step(&mut self, input: Input) -> Step {
        self.now += 10;
        let step = self.kernel.handle(Ts(self.now), input);
        for event in &step.trace {
            if let TraceEvent::TurnStarted { pid, turn, .. } = event {
                self.turns.insert(pid.0, turn.0);
            }
        }
        self.kernel.check_invariants().unwrap();
        step
    }

    pub fn calls(&mut self, pid: u64, calls: Vec<(&str, Value)>, tokens: u64) -> Step {
        let turn = self.turns[&pid];
        let calls = calls
            .into_iter()
            .enumerate()
            .map(|(index, (name, arguments))| {
                call(&format!("{pid}-{turn}-{index}"), name, arguments)
            })
            .collect();
        self.step(completed(pid, turn, None, calls, tokens))
    }

    pub fn call(&mut self, pid: u64, name: &str, arguments: Value) -> Step {
        self.calls(pid, vec![(name, arguments)], 10)
    }

    pub fn answer(&self, pid: u64) -> String {
        self.kernel
            .process_messages(Pid(pid))
            .unwrap()
            .iter()
            .rev()
            .find(|message: &&Message| message.role == Role::Tool)
            .and_then(|message| message.text.clone())
            .unwrap_or_default()
    }

    pub fn state(&self, pid: u64) -> ProcessState {
        self.kernel.process_state(Pid(pid)).unwrap()
    }
}
