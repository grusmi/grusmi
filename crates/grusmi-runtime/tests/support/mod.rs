#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use grusmi_abi::control::JobEvent;
use grusmi_abi::device::Manifest;
use grusmi_abi::{
    CpuError, CpuRequest, CpuResponse, Executable, Finish, Input, JobId, JobSpec, LOG_VERSION,
    LogKind, LogLine, Message, Pid, ToolCall, Usage,
};
use grusmi_core::Registry;
use grusmi_devices::{DeviceTable, FileDriver};
use grusmi_hal::{
    BoxFuture, CoreDriver, CoreStream, Driver, core_manifest, stream_from, stream_of,
};
use grusmi_runtime::{
    Clock, CoreSlot, Cores, DaemonFile, Engine, EngineSettings, External, Finished, Inbox, Journal,
    OperatorMode, WalConfig,
};
use grusmi_sched::default_registry;
use grusmi_sim::replay_with;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time;

pub type Reply = Result<CpuResponse, CpuError>;

const LOCAL_CORE: &str = r#"
[[nodes]]
name = "ollama-small"
driver = "openai"
class = "core"
max_confidentiality = "confidential"

[nodes.settings]
base_url = "http://localhost:11434/v1"
model = "qwen3:4b-instruct"

[nodes.core]
"#;

pub fn daemon_file(text: &str) -> DaemonFile {
    DaemonFile::parse(&format!("{text}\n{LOCAL_CORE}")).unwrap()
}

pub fn config() -> WalConfig {
    let file = daemon_file("[kernel]\nmultiprogramming = 1\n");
    WalConfig::new(&file, 0, &External::default()).unwrap()
}

pub fn header(config: &WalConfig, run: &str) -> LogLine {
    LogLine::Header {
        version: LOG_VERSION,
        run: run.to_owned(),
        kind: LogKind::Daemon,
        seed: 0,
        workload: config.to_toml().unwrap(),
    }
}

pub fn settings(operator: OperatorMode) -> EngineSettings {
    EngineSettings {
        operator,
        probe_interval: Duration::from_millis(50),
    }
}

pub struct Rig {
    pub config: WalConfig,
    pub registry: Arc<Registry>,
    pub devices: Arc<DeviceTable>,
    pub operator: OperatorMode,
    pub observer: Option<UnboundedSender<JobEvent>>,
    pub run: String,
}

impl Rig {
    pub fn new(config: &WalConfig) -> Rig {
        Rig {
            config: config.clone(),
            registry: Arc::new(default_registry()),
            devices: Arc::new(DeviceTable::new()),
            operator: OperatorMode::Auto,
            observer: None,
            run: "run-a".to_owned(),
        }
    }

    pub fn start(self, cores: Cores) -> (Engine, Inbox) {
        let kernel = self
            .config
            .build_kernel_with_devices(&self.registry, &self.devices)
            .unwrap();
        let (engine, inbox) = Engine::new(
            kernel,
            cores,
            Journal::memory(header(&self.config, &self.run)),
            Clock::start(),
            settings(self.operator),
            self.observer,
        );
        (engine.with_devices(self.devices), inbox)
    }
}

pub fn files(root: &TempDir) -> Arc<DeviceTable> {
    let mut table = DeviceTable::new();
    table
        .register(Arc::new(FileDriver::new(root.path(), true).unwrap()))
        .unwrap();
    Arc::new(table)
}

pub fn program(can: &str, lines: &[&str]) -> Executable {
    let can = if can.is_empty() {
        String::new()
    } else {
        format!("Can {can}\n")
    };
    compile(&format!("Program job\n{can}\n{}\n", lines.join("\n"))).unwrap()
}

pub fn program_job(executable: Executable) -> JobSpec {
    JobSpec {
        system_prompt: "agent".to_owned(),
        ..JobSpec::new(executable)
    }
}

pub fn task(can: &str, instruction: &str) -> JobSpec {
    let first = format!("{instruction}, into result");
    program_job(program(can, &[&first, "Return result"]))
}

pub fn submit(engine: &mut Engine, job: u64, spec: JobSpec) -> Result<Vec<Finished>, String> {
    engine.submit(JobId(job), spec)
}

pub async fn drive(engine: &mut Engine, inbox: &mut Inbox, jobs: &[u64]) -> Vec<Finished> {
    drive_seeing(engine, inbox, jobs).await.0
}

pub async fn drive_seeing(
    engine: &mut Engine,
    inbox: &mut Inbox,
    jobs: &[u64],
) -> (Vec<Finished>, Vec<Message>) {
    let mut first_process = Vec::new();
    let mut waiting: BTreeSet<JobId> = jobs.iter().map(|job| JobId(*job)).collect();
    let mut finished = Vec::new();
    while !waiting.is_empty() {
        let input = time::timeout(Duration::from_secs(10), inbox.recv())
            .await
            .expect("the engine went quiet")
            .unwrap();
        for entry in engine.step(input).unwrap() {
            waiting.remove(&entry.job);
            finished.push(entry);
        }
        let messages = engine.kernel().process_messages(Pid(0));
        if let Some(messages) = messages.filter(|messages| !messages.is_empty()) {
            first_process = messages.to_vec();
        }
    }
    (finished, first_process)
}

pub fn inputs(log: &[LogLine]) -> usize {
    log.iter()
        .filter(|line| matches!(line, LogLine::Input { .. }))
        .count()
}

pub fn assert_replays(
    config: &WalConfig,
    registry: &Registry,
    devices: &DeviceTable,
    log: &[LogLine],
) {
    let kernel = config.build_kernel_with_devices(registry, devices).unwrap();
    assert_eq!(replay_with(log, kernel), Ok(inputs(log)));
}

pub fn tool_outputs(engine: &Engine) -> Vec<String> {
    engine
        .lines()
        .iter()
        .filter_map(|line| match line {
            LogLine::Input {
                input: Input::ToolCompleted { output, .. },
                ..
            } => Some(output.clone()),
            _ => None,
        })
        .collect()
}

pub struct Scripted {
    replies: Mutex<VecDeque<Reply>>,
}

impl Driver for Scripted {
    fn describe(&self) -> Manifest {
        core_manifest("scripted")
    }
}

impl CoreDriver for Scripted {
    fn generate(&self, _request: CpuRequest) -> CoreStream {
        let next = self
            .replies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        stream_from(async move {
            match next {
                Some(reply) => reply,
                None => future::pending().await,
            }
        })
    }
}

pub fn calls(step: usize, calls: Vec<(&str, Value)>) -> Reply {
    with_ids(calls, |index| format!("call_{step}_{index}"))
}

pub fn calls_with_fixed_ids(calls: Vec<(&str, Value)>) -> Reply {
    with_ids(calls, |index| format!("call_{index}"))
}

pub fn exit(step: usize, result: &str) -> Reply {
    calls(step, vec![("sys_exit", json!({ "result": result }))])
}

fn with_ids(calls: Vec<(&str, Value)>, id: impl Fn(usize) -> String) -> Reply {
    let tool_calls = calls
        .into_iter()
        .enumerate()
        .map(|(index, (name, arguments))| ToolCall {
            id: id(index),
            name: name.to_owned(),
            arguments,
        })
        .collect();
    Ok(CpuResponse {
        text: None,
        tool_calls,
        finish: Finish::ToolCalls,
        usage: Usage {
            input: 100,
            output: 20,
            cached_input: None,
            cache_written: None,
        },
        echo: None,
    })
}

pub fn text(text: &str) -> Reply {
    Ok(CpuResponse {
        text: Some(text.to_owned()),
        tool_calls: Vec::new(),
        finish: Finish::Stop,
        usage: Usage {
            input: 100,
            output: 5,
            cached_input: None,
            cache_written: None,
        },
        echo: None,
    })
}

pub fn cores_of(config: &WalConfig, driver: Arc<dyn CoreDriver>) -> Cores {
    let spec = config.nodes[0].core_spec().unwrap();
    Cores::from([(spec.id.clone(), CoreSlot { spec, driver })])
}

pub fn cores(config: &WalConfig, replies: Vec<Reply>) -> Cores {
    cores_of(
        config,
        Arc::new(Scripted {
            replies: Mutex::new(replies.into()),
        }),
    )
}

pub struct Dead;

impl Driver for Dead {
    fn describe(&self) -> Manifest {
        core_manifest("dead")
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        Box::pin(future::ready(false))
    }
}

impl CoreDriver for Dead {
    fn generate(&self, _request: CpuRequest) -> CoreStream {
        stream_of(Err(CpuError::Unavailable))
    }
}

pub struct Routed {
    routes: Mutex<BTreeMap<String, VecDeque<Reply>>>,
}

impl Driver for Routed {
    fn describe(&self) -> Manifest {
        core_manifest("routed")
    }
}

impl CoreDriver for Routed {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        let prompt = request
            .messages
            .get(1)
            .and_then(|message| message.text.clone())
            .unwrap_or_default();
        let next = self
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter_mut()
            .find(|(instruction, _)| reaches(&prompt, instruction))
            .and_then(|(_, replies)| replies.pop_front());
        stream_from(async move {
            match next {
                Some(reply) => reply,
                None => future::pending().await,
            }
        })
    }
}

pub fn reaches(prompt: &str, title: &str) -> bool {
    match title.split_once(", line ") {
        Some((program, line)) => {
            prompt.starts_with(&format!("{program}.\n"))
                && prompt.contains(&format!("\nLine {line}.\n"))
        }
        None => prompt.contains(title),
    }
}

pub fn routed_cores(config: &WalConfig, routes: Vec<(&str, Vec<Reply>)>) -> Cores {
    let routes = routes
        .into_iter()
        .map(|(instruction, replies)| (instruction.to_owned(), replies.into()))
        .collect();
    cores_of(
        config,
        Arc::new(Routed {
            routes: Mutex::new(routes),
        }),
    )
}

pub fn compile(source: &str) -> Result<Executable, grusmi_lang::CompileError> {
    grusmi_testkit::compile_granting(source, &grusmi_lang::Phrases::builtin())
}
