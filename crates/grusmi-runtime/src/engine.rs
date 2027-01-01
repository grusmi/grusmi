use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use grusmi_abi::control::JobEvent;
use grusmi_abi::exe::Scope;
use grusmi_abi::inbox::{approval_id, question_id};
use grusmi_abi::{
    Confidentiality, CoreId, CoreSpec, CpuError, CpuResponse, ExternalEvent, Input, Item, JobId,
    JobSpec, LogLine, Operation, Output, Pid, TimerId, TraceEvent, Ts, normalize_path,
};
use grusmi_core::{Clearance, Kernel, Step};
use grusmi_devices::{Answer, DeviceTable, JobDevices};
use grusmi_hal::{CoreDriver, DeviceCall, fold};
use grusmi_sim::restore;
use serde_json::Value;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tokio::time;
use tracing::{error, info, warn};

use crate::clock::Clock;
use crate::images::ImageStore;
use crate::wal::Journal;

pub use grusmi_core::AUTO_REPLY;

#[derive(Clone)]
pub struct CoreSlot {
    pub spec: CoreSpec,
    pub driver: Arc<dyn CoreDriver>,
}

pub type Cores = BTreeMap<CoreId, CoreSlot>;

pub type Inbox = UnboundedReceiver<Input>;

pub type KernelBuilder = Box<dyn Fn() -> Result<Kernel, String> + Send>;

const STARTUP_PROBE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperatorMode {
    Auto,
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineSettings {
    pub operator: OperatorMode,
    pub probe_interval: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub reason: String,
    pub confidentiality: Confidentiality,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finished {
    pub job: JobId,
    pub ok: bool,
}

struct ToolRun {
    pid: Pid,
    call_id: String,
    call_seq: u64,
    tool: String,
    arguments: Value,
    confidentiality: Confidentiality,
    scope: Vec<Scope>,
    resolved: Option<String>,
    image: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub pid: Pid,
    pub item: Option<Item>,
    pub call_id: String,
    pub request: String,
    pub operation: String,
    pub confidentiality: Confidentiality,
}

impl Pending {
    pub fn is(&self, pid: Pid, call_id: &str, request: &str) -> bool {
        self.pid == pid && self.call_id == call_id && self.request == request
    }

    fn shown(&self) -> &str {
        match self.confidentiality {
            Confidentiality::Public => &self.request,
            Confidentiality::Confidential => &self.operation,
        }
    }

    pub fn event(&self, job: JobId) -> JobEvent {
        JobEvent::Approval {
            job,
            pid: self.pid,
            item: self.item,
            request: self.request.clone(),
            call: self.call_id.clone(),
            operation: self.operation.clone(),
            confidentiality: self.confidentiality,
        }
    }
}

fn request_text(operation: &Operation, rule: Option<&str>, interrupted: bool) -> String {
    match rule {
        _ if interrupted && operation.message.is_some() => format!(
            "repeat {}, which a restart interrupted: it may have arrived already",
            operation.describe()
        ),
        _ if interrupted => format!(
            "repeat {}, which a restart interrupted",
            operation.describe()
        ),
        Some(rule) => format!("{} (rule {rule})", operation.describe()),
        None => operation.describe(),
    }
}

#[derive(Default)]
struct Work {
    is_cut: Arc<AtomicBool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Work {
    fn add(&mut self, task: JoinHandle<()>) {
        self.tasks.retain(|task| !task.is_finished());
        self.tasks.push(task);
    }

    fn cut(self) {
        self.is_cut.store(true, Ordering::SeqCst);
        for task in self.tasks {
            task.abort();
        }
    }
}

pub struct Engine {
    kernel: Kernel,
    cores: Cores,
    journal: Journal,
    run: String,
    clock: Clock,
    handled: Ts,
    settings: EngineSettings,
    sender: UnboundedSender<Input>,
    observer: Option<UnboundedSender<JobEvent>>,
    tracer: Option<UnboundedSender<TraceEvent>>,
    work: BTreeMap<Pid, Work>,
    processes: BTreeMap<Pid, JobId>,
    questions: BTreeMap<Pid, (JobId, String)>,
    approvals: BTreeMap<JobId, Vec<Pending>>,
    timers: HashMap<TimerId, JoinHandle<()>>,
    probes: HashMap<CoreId, JoinHandle<()>>,
    checks: HashMap<CoreId, JoinHandle<()>>,
    devices: Arc<DeviceTable>,
    images: Arc<ImageStore>,
    rebuild: Option<KernelBuilder>,
    rejections: BTreeMap<JobId, Rejection>,
    broken: Option<String>,
}

fn not_asked(op: &str) -> String {
    format!(
        "`{op}` was not asked where the path leads: something before it in this answer may bring confidential data; repeat the call on its own"
    )
}

pub type Resolutions = (BTreeMap<u32, String>, BTreeMap<u32, String>);

pub async fn resolved_action(
    devices: JobDevices<'_>,
    tool: &str,
    arguments: &Value,
) -> (Option<String>, Option<String>) {
    let written = arguments.get("path").and_then(Value::as_str);
    match devices.resolve(tool, arguments).await {
        Some(Ok(path)) if written.and_then(normalize_path).as_ref() != Some(&path) => {
            (Some(path), None)
        }
        Some(Ok(_)) | None => (None, None),
        Some(Err(reason)) => (None, Some(reason)),
    }
}

pub async fn resolved_paths(
    devices: JobDevices<'_>,
    clearance: &Clearance,
    response: &CpuResponse,
) -> Resolutions {
    let mut resolved = BTreeMap::new();
    let mut unresolved = BTreeMap::new();
    let cleared = clearance.of_answer(&response.tool_calls);
    for ((index, call), is_cleared) in (0u32..).zip(&response.tool_calls).zip(cleared) {
        if !call.arguments.get("path").is_some_and(Value::is_string) {
            continue;
        }
        if !is_cleared {
            if devices.table().knows(&call.name) {
                unresolved.insert(index, not_asked(&call.name));
            }
            continue;
        }
        let (path, reason) = resolved_action(devices, &call.name, &call.arguments).await;
        resolved.extend(path.map(|path| (index, path)));
        unresolved.extend(reason.map(|reason| (index, reason)));
    }
    (resolved, unresolved)
}

fn decided_path(call: &ToolRun) -> Option<String> {
    call.resolved.clone().or_else(|| {
        call.arguments
            .get("path")
            .and_then(Value::as_str)
            .and_then(normalize_path)
    })
}

fn without_details(reason: &str) -> &str {
    reason.split_once(": ").map_or(reason, |(cause, _)| cause)
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .map(|text| format!("the kernel panicked: {text}"))
        .unwrap_or_else(|| "the kernel panicked".to_owned())
}

impl Engine {
    pub fn new(
        kernel: Kernel,
        cores: Cores,
        journal: Journal,
        clock: Clock,
        settings: EngineSettings,
        observer: Option<UnboundedSender<JobEvent>>,
    ) -> (Engine, Inbox) {
        let (sender, inbox) = mpsc::unbounded_channel();
        let mut processes = BTreeMap::new();
        for line in journal.lines() {
            match line {
                LogLine::Trace {
                    event:
                        TraceEvent::Admitted { job, pid }
                        | TraceEvent::InstructionStarted { job, pid, .. },
                    ..
                } => {
                    processes.insert(*pid, *job);
                }
                LogLine::Trace {
                    event: TraceEvent::Cloned { parent, child, .. },
                    ..
                } => {
                    if let Some(job) = processes.get(parent).copied() {
                        processes.insert(*child, job);
                    }
                }
                _ => {}
            }
        }
        let run = match journal.lines().first() {
            Some(LogLine::Header { run, .. }) => run.clone(),
            _ => String::new(),
        };
        let engine = Engine {
            kernel,
            cores,
            journal,
            run,
            clock,
            handled: Ts::ZERO,
            settings,
            sender,
            observer,
            tracer: None,
            work: BTreeMap::new(),
            processes,
            questions: BTreeMap::new(),
            approvals: BTreeMap::new(),
            timers: HashMap::new(),
            probes: HashMap::new(),
            checks: HashMap::new(),
            devices: Arc::new(DeviceTable::new()),
            images: Arc::default(),
            rebuild: None,
            rejections: BTreeMap::new(),
            broken: None,
        };
        (engine, inbox)
    }

    pub fn with_tracer(mut self, tracer: UnboundedSender<TraceEvent>) -> Engine {
        self.tracer = Some(tracer);
        self
    }

    pub fn inputs(&self) -> UnboundedSender<Input> {
        self.sender.clone()
    }

    pub fn with_devices(mut self, devices: Arc<DeviceTable>) -> Engine {
        self.devices = devices;
        self
    }

    pub fn with_images(mut self, images: ImageStore) -> Engine {
        self.images = Arc::new(images);
        self
    }

    pub fn withdraw_core(&mut self, core: &CoreId) -> Result<Vec<Finished>, String> {
        self.cores.remove(core);
        for handle in [self.probes.remove(core), self.checks.remove(core)]
            .into_iter()
            .flatten()
        {
            handle.abort();
        }
        self.report_core(core, false)
    }

    pub fn put_core(&mut self, slot: CoreSlot) -> Result<Vec<Finished>, String> {
        let core = slot.spec.id.clone();
        self.cores.insert(core.clone(), slot);
        self.report_core(&core, true)
    }

    fn report_core(&mut self, core: &CoreId, online: bool) -> Result<Vec<Finished>, String> {
        if self.kernel.core_online(core) != Some(!online) {
            return Ok(Vec::new());
        }
        self.step(Input::CoreStatus {
            core: core.clone(),
            online,
        })
    }

    pub fn seal_node(&mut self, node: &str) -> Result<Vec<Finished>, String> {
        if self.kernel.is_sealed(node) {
            return Ok(Vec::new());
        }
        self.step(Input::NodeSealed {
            node: node.to_owned(),
        })
    }

    pub fn stranded_jobs(&self) -> BTreeSet<JobId> {
        self.kernel
            .stranded(self.handled, |core| self.cores.contains_key(core))
            .into_iter()
            .filter_map(|pid| self.job_of(pid))
            .collect()
    }

    pub fn fail(&mut self, job: JobId, reason: String) -> Result<Vec<Finished>, String> {
        let rejection = Rejection {
            reason,
            confidentiality: Confidentiality::Public,
        };
        self.rejections.insert(job, rejection);
        self.kill(job)
    }

    pub fn devices(&self) -> &DeviceTable {
        &self.devices
    }

    pub fn set_devices(&mut self, devices: Arc<DeviceTable>) {
        self.devices = devices;
    }

    pub fn with_rebuild(
        mut self,
        rebuild: impl Fn() -> Result<Kernel, String> + Send + 'static,
    ) -> Engine {
        self.rebuild = Some(Box::new(rebuild));
        self
    }

    pub fn rejection(&self, job: JobId) -> Option<&Rejection> {
        self.rejections.get(&job)
    }

    pub fn broken(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    pub fn kernel(&self) -> &Kernel {
        &self.kernel
    }

    pub fn now(&mut self) -> Ts {
        self.clock.now()
    }

    pub fn lines(&self) -> &[LogLine] {
        self.journal.lines()
    }

    pub fn into_lines(mut self) -> Vec<LogLine> {
        self.shutdown();
        self.journal.into_lines()
    }

    pub fn job_of(&self, pid: Pid) -> Option<JobId> {
        self.processes.get(&pid).copied()
    }

    pub fn process_of(&self, job: JobId) -> Option<Pid> {
        self.processes
            .iter()
            .find(|(_, owner)| **owner == job)
            .map(|(pid, _)| *pid)
    }

    fn question_event(&self, job: JobId, pid: Pid, question: &str) -> JobEvent {
        JobEvent::Question {
            job,
            pid,
            item: self.kernel.item_of(pid),
            question: question.to_owned(),
            public_only: self
                .kernel
                .has_only_public_cores(pid, |core| self.cores.contains_key(core)),
        }
    }

    pub fn question_events(&self, job: JobId) -> impl Iterator<Item = JobEvent> {
        self.questions
            .iter()
            .filter(move |(_, (owner, _))| *owner == job)
            .map(move |(pid, (_, question))| self.question_event(job, *pid, question))
    }

    pub fn asker(&self, job: JobId, pid: Option<Pid>, question: Option<&str>) -> Option<Pid> {
        let mut questions = self.questions.iter();
        questions
            .find(|(asker, (owner, asked))| {
                *owner == job
                    && pid.is_none_or(|pid| pid == **asker)
                    && question.is_none_or(|question| question == asked)
            })
            .map(|(asker, _)| *asker)
    }

    pub fn approvals(&self, job: JobId) -> &[Pending] {
        self.approvals.get(&job).map_or(&[], Vec::as_slice)
    }

    pub fn approve(
        &mut self,
        job: JobId,
        wanted: &Pending,
        allow: bool,
    ) -> Result<Vec<Finished>, String> {
        if !self.approvals(job).contains(wanted) {
            return Err(format!("job {} has no approval to answer", job.0));
        }
        self.step(Input::Approval {
            pid: wanted.pid,
            call_id: wanted.call_id.clone(),
            allow,
        })
    }

    fn forget_answered(&mut self) {
        let kernel = &self.kernel;
        let mut resolved = Vec::new();
        self.questions.retain(|pid, (job, question)| {
            let waits = kernel.awaits_operator(*pid);
            if !waits {
                resolved.push((*job, question_id(*job, *pid, question)));
            }
            waits
        });
        for (job, pending) in &mut self.approvals {
            pending.retain(|entry| {
                let waits = kernel.awaits_approval(entry.pid, &entry.call_id);
                if !waits {
                    let id = approval_id(*job, entry.pid, &entry.request, &entry.call_id);
                    resolved.push((*job, id));
                }
                waits
            });
        }
        self.approvals.retain(|_, pending| !pending.is_empty());
        for (job, id) in resolved {
            self.notify(JobEvent::Resolved { job, id });
        }
    }

    pub fn submit(&mut self, job: JobId, job_spec: JobSpec) -> Result<Vec<Finished>, String> {
        self.step(Input::JobSubmitted {
            job,
            job_spec: Box::new(job_spec),
        })
    }

    pub fn kill(&mut self, job: JobId) -> Result<Vec<Finished>, String> {
        let owners = &self.processes;
        for (_, work) in self
            .work
            .extract_if(.., |pid, _| owners.get(pid) == Some(&job))
        {
            work.cut();
        }
        self.step(Input::KillJob { job })
    }

    pub fn reply(
        &mut self,
        pid: Pid,
        text: String,
        confidentiality: Confidentiality,
    ) -> Result<Vec<Finished>, String> {
        if !self.questions.contains_key(&pid) {
            return Err(format!("process {} is not waiting for a reply", pid.0));
        }
        self.step(Input::External {
            pid,
            event: ExternalEvent::OperatorReply {
                text,
                confidentiality,
            },
        })
    }

    pub async fn probe_cores(&mut self) -> Result<Vec<Finished>, String> {
        self.probe_cores_within(STARTUP_PROBE * 2).await
    }

    pub async fn probe_cores_within(
        &mut self,
        patience: Duration,
    ) -> Result<Vec<Finished>, String> {
        let deadline = time::Instant::now() + patience;
        let checks: Vec<(CoreId, JoinHandle<bool>)> = self
            .cores
            .iter()
            .map(|(core, slot)| {
                let driver = Arc::clone(&slot.driver);
                let check = tokio::spawn(async move {
                    time::timeout(STARTUP_PROBE, driver.probe())
                        .await
                        .unwrap_or(false)
                });
                (core.clone(), check)
            })
            .collect();
        let mut finished = Vec::new();
        for (core, mut check) in checks {
            let Ok(answered) = time::timeout_at(deadline, &mut check).await else {
                self.report_later(core, check);
                continue;
            };
            let answered = answered.unwrap_or(false);
            if self.kernel.core_online(&core) == Some(answered) {
                continue;
            }
            finished.extend(self.step(Input::CoreStatus {
                core,
                online: answered,
            })?);
        }
        Ok(finished)
    }

    fn report_later(&mut self, core: CoreId, check: JoinHandle<bool>) {
        let known = self.kernel.core_online(&core);
        let sender = self.sender.clone();
        let checked = core.clone();
        let report = tokio::spawn(async move {
            let online = check.await.unwrap_or(false);
            if known != Some(online) {
                let _ = sender.send(Input::CoreStatus {
                    core: checked,
                    online,
                });
            }
        });
        self.checks.insert(core, report);
    }

    pub fn resume(&mut self, pending: Vec<Output>) -> Result<Vec<Finished>, String> {
        let offline: Vec<CoreId> = self
            .cores
            .keys()
            .filter(|core| self.kernel.core_online(core) == Some(false))
            .cloned()
            .collect();
        for core in offline {
            self.probe(core);
        }
        let mut now = Vec::new();
        let mut interrupted = Vec::new();
        for output in pending {
            match output {
                Output::RunTool {
                    pid,
                    call_id,
                    call_seq,
                    tool,
                    resolved,
                    ..
                } if !self.kernel.repeats(&tool) => interrupted.push(Input::ToolInterrupted {
                    pid,
                    call_id,
                    call_seq,
                    resolved,
                }),
                output => now.push(output),
            }
        }
        self.execute_all(now);
        let mut finished = Vec::new();
        for input in interrupted {
            finished.extend(self.step(input)?);
        }
        Ok(finished)
    }

    pub fn step(&mut self, input: Input) -> Result<Vec<Finished>, String> {
        let ts = self.clock.now();
        let owners = self.owners(&input);
        let step = match self.try_handle(ts, &input) {
            Ok(step) => step,
            Err(reason) => return self.reject(&input, owners, reason),
        };
        self.handled = ts;
        self.journal.append(
            LogLine::Input {
                ts,
                input: input.clone(),
            },
            true,
        )?;
        let mut finished = Vec::new();
        for event in step.trace {
            match &event {
                TraceEvent::Admitted { job, pid }
                | TraceEvent::InstructionStarted { job, pid, .. } => {
                    self.processes.insert(*pid, *job);
                }
                TraceEvent::Cloned { parent, child, .. } => {
                    if let Some(job) = self.processes.get(parent).copied() {
                        self.processes.insert(*child, job);
                    }
                }
                TraceEvent::StateChanged { pid, to, .. } if to.is_final() => {
                    if let Some(work) = self.work.remove(pid) {
                        work.cut();
                    }
                }
                TraceEvent::JobFinished { job, ok, .. } => {
                    finished.push(Finished { job: *job, ok: *ok });
                    self.questions.retain(|_, (owner, _)| owner != job);
                    if let Err(problem) = self.images.forget(*job) {
                        warn!(job = job.0, "{problem}");
                    }
                }
                TraceEvent::JobCancelled { job } => {
                    finished.push(Finished {
                        job: *job,
                        ok: false,
                    });
                }
                TraceEvent::CoreChanged {
                    core,
                    online: false,
                } => self.probe(core.clone()),
                _ => {}
            }
            if let Some(tracer) = &self.tracer {
                let _ = tracer.send(event.clone());
            }
            self.journal.append(LogLine::Trace { ts, event }, false)?;
        }
        for output in &step.outputs {
            self.journal
                .append(LogLine::recorded(ts, output.clone()), false)?;
        }
        self.execute_all(step.outputs);
        self.forget_answered();
        Ok(finished)
    }

    fn try_handle(&mut self, ts: Ts, input: &Input) -> Result<Step, String> {
        let kernel = &mut self.kernel;
        let step = panic::catch_unwind(AssertUnwindSafe(|| kernel.handle(ts, input.clone())))
            .map_err(|payload| panic_message(payload.as_ref()))?;
        self.kernel
            .check_invariants()
            .map_err(|error| format!("invariant violated: {error}"))?;
        Ok(step)
    }

    pub fn owners(&self, input: &Input) -> Vec<JobId> {
        let jobs: Vec<JobId> = match input {
            Input::JobSubmitted { job, .. }
            | Input::KillJob { job }
            | Input::ServerStarted { job, .. } => vec![*job],
            Input::TurnCompleted { pid, .. }
            | Input::TurnFailed { pid, .. }
            | Input::ActionResolved { pid, .. }
            | Input::ToolCompleted { pid, .. }
            | Input::ToolOutOfScope { pid, .. }
            | Input::ToolInterrupted { pid, .. }
            | Input::External { pid, .. }
            | Input::Approval { pid, .. }
            | Input::NoteWritten { pid, .. } => self.job_of(*pid).into_iter().collect(),
            Input::TimerFired { timer } => self
                .kernel
                .timer_process(*timer)
                .and_then(|pid| self.job_of(pid))
                .into_iter()
                .collect(),
            Input::CoreStatus { .. } | Input::NodeSealed { .. } => Vec::new(),
        };
        let mut unique = Vec::new();
        for job in jobs {
            if !unique.contains(&job) {
                unique.push(job);
            }
        }
        unique
    }

    fn reject(
        &mut self,
        input: &Input,
        owners: Vec<JobId>,
        reason: String,
    ) -> Result<Vec<Finished>, String> {
        error!(
            input = input.kind(),
            jobs = ?owners.iter().map(|job| job.0).collect::<Vec<_>>(),
            cause = without_details(&reason),
            "the kernel rejected an input"
        );
        match self.rebuilt() {
            Ok(kernel) => self.kernel = kernel,
            Err(error) => {
                return Err(self.break_down(format!(
                    "the kernel rejected an input ({reason}) and cannot be rebuilt: {error}"
                )));
            }
        }
        if let Input::CoreStatus { core, online: true } = input {
            self.probe(core.clone());
        }
        if let Input::KillJob { job } = input {
            return Err(self.break_down(format!(
                "the kernel rejected the kill of job {}: {reason}",
                job.0
            )));
        }
        let mut finished = Vec::new();
        for job in owners {
            let rejection = Rejection {
                reason: format!("the kernel rejected an input: {reason}"),
                confidentiality: Confidentiality::Confidential,
            };
            self.rejections.insert(job, rejection);
            if matches!(input, Input::JobSubmitted { .. }) {
                finished.push(Finished { job, ok: false });
            } else {
                finished.extend(self.kill(job)?);
            }
        }
        Ok(finished)
    }

    fn break_down(&mut self, error: String) -> String {
        self.broken = Some(error.clone());
        error
    }

    fn rebuilt(&self) -> Result<Kernel, String> {
        let rebuild = self
            .rebuild
            .as_ref()
            .ok_or_else(|| "no kernel builder is configured".to_owned())?;
        restore(self.journal.lines(), rebuild()?).map(|(kernel, _)| kernel)
    }

    pub fn retire(&mut self) {
        self.shutdown();
        self.journal.release();
    }

    pub fn shutdown(&mut self) {
        for (_, handle) in self.timers.drain() {
            handle.abort();
        }
        for (_, handle) in self.probes.drain().chain(self.checks.drain()) {
            handle.abort();
        }
        for work in mem::take(&mut self.work).into_values() {
            work.cut();
        }
    }

    fn notify(&self, event: JobEvent) {
        if let Some(observer) = &self.observer {
            let _ = observer.send(event);
        }
    }

    fn spawn(&mut self, pid: Pid, future: impl Future<Output = ()> + Send + 'static) {
        self.work.entry(pid).or_default().add(tokio::spawn(future));
    }

    fn job_at_work(&self, pid: Pid) -> Option<JobId> {
        self.kernel
            .process_state(pid)
            .filter(|state| !state.is_final())
            .and_then(|_| self.job_of(pid))
    }

    fn execute_all(&mut self, outputs: Vec<Output>) {
        let mut calls = Vec::new();
        for output in outputs {
            match output {
                Output::RunTool {
                    pid,
                    call_id,
                    call_seq,
                    tool,
                    arguments,
                    confidentiality,
                    scope,
                    resolved,
                    image,
                } => calls.push(ToolRun {
                    pid,
                    call_id,
                    call_seq,
                    tool,
                    arguments,
                    confidentiality,
                    scope,
                    resolved,
                    image,
                }),
                other => self.execute(other),
            }
        }
        let mut by_process: BTreeMap<Pid, Vec<ToolRun>> = BTreeMap::new();
        for call in calls {
            by_process.entry(call.pid).or_default().push(call);
        }
        for (pid, calls) in by_process {
            self.run_tools(pid, calls);
        }
    }

    fn run_tools(&mut self, pid: Pid, calls: Vec<ToolRun>) {
        let Some(job) = self.job_at_work(pid) else {
            return;
        };
        let is_cut = Arc::clone(&self.work.entry(pid).or_default().is_cut);
        let sender = self.sender.clone();
        let observer = self.observer.clone().filter(|_| !self.kernel.is_agent(pid));
        let devices = Arc::clone(&self.devices);
        let images = Arc::clone(&self.images);
        let run = self.run.clone();
        self.spawn(pid, async move {
            let notify = |event: JobEvent| {
                if let Some(observer) = &observer {
                    let _ = observer.send(event);
                }
            };
            for call in calls {
                if is_cut.load(Ordering::SeqCst) {
                    return;
                }
                info!(job = job.0, tool = %call.tool, "tool started");
                notify(JobEvent::ToolStarted {
                    job,
                    tool: call.tool.clone(),
                });
                let idempotency_key = devices
                    .has_effects(&call.tool)
                    .then(|| format!("{run}:{}:{}:{}", job.0, call.pid.0, call.call_seq));
                let device_call = DeviceCall {
                    op: call.tool.clone(),
                    arguments: call.arguments.clone(),
                    idempotency_key,
                    confidentiality: call.confidentiality,
                    scope: call.scope.clone(),
                    resolved: decided_path(&call),
                };
                let answer = if call.image {
                    images.take(devices.of_job(job), job, &device_call).await
                } else {
                    devices.of_job(job).answer(&device_call).await
                };
                notify(JobEvent::ToolFinished {
                    job,
                    tool: call.tool.clone(),
                });
                let completed = match answer {
                    Answer::Text(output) => Input::ToolCompleted {
                        pid: call.pid,
                        call_id: call.call_id,
                        output,
                        failed: false,
                    },
                    Answer::Failed(output) => Input::ToolCompleted {
                        pid: call.pid,
                        call_id: call.call_id,
                        output,
                        failed: true,
                    },
                    Answer::OutOfScope { op, target } => Input::ToolOutOfScope {
                        pid: call.pid,
                        call_id: call.call_id,
                        op,
                        target,
                    },
                };
                if sender.send(completed).is_err() {
                    return;
                }
            }
        });
    }

    fn probe(&mut self, core: CoreId) {
        if self
            .probes
            .get(&core)
            .is_some_and(|handle| !handle.is_finished())
        {
            return;
        }
        let Some(driver) = self.cores.get(&core).map(|slot| Arc::clone(&slot.driver)) else {
            return;
        };
        let sender = self.sender.clone();
        let interval = self.settings.probe_interval;
        warn!(core = %core.0, "core unreachable, probing until it answers");
        let probed = core.clone();
        let handle = tokio::spawn(async move {
            loop {
                time::sleep(interval).await;
                if driver.probe().await {
                    info!(core = %probed.0, "core is back");
                    let _ = sender.send(Input::CoreStatus {
                        core: probed,
                        online: true,
                    });
                    return;
                }
                warn!(core = %probed.0, "core still unreachable");
            }
        });
        self.probes.insert(core, handle);
    }

    fn execute(&mut self, output: Output) {
        let sender = self.sender.clone();
        match output {
            Output::InvokeCpu {
                pid,
                turn,
                core,
                request,
            } => {
                let Some(job) = self.job_at_work(pid) else {
                    return;
                };
                let Some(driver) = self.cores.get(&core).map(|slot| Arc::clone(&slot.driver))
                else {
                    warn!(core = %core.0, "the core has no driver");
                    let _ = sender.send(Input::TurnFailed {
                        pid,
                        turn,
                        error: CpuError::Unavailable,
                    });
                    return;
                };
                info!(job = job.0, turn = turn.0, core = %core.0, "turn started");
                self.notify(JobEvent::TurnStarted {
                    job,
                    core: core.clone(),
                });
                let devices = Arc::clone(&self.devices);
                let images = Arc::clone(&self.images);
                let clearance = self.kernel.clearance(pid);
                self.spawn(pid, async move {
                    let filled = images
                        .fill(job, &core, driver.as_ref(), request)
                        .map_err(|reason| CpuError::ImageLost { reason });
                    let answered = match filled {
                        Ok(request) => fold(driver.generate(request)).await,
                        Err(error) => Err(error),
                    };
                    let input = match answered {
                        Ok(response) => {
                            let (resolved, unresolved) =
                                resolved_paths(devices.of_job(job), &clearance, &response).await;
                            Input::TurnCompleted {
                                pid,
                                turn,
                                response,
                                resolved,
                                unresolved,
                            }
                        }
                        Err(error) => Input::TurnFailed { pid, turn, error },
                    };
                    let _ = sender.send(input);
                });
            }
            Output::ResolveAction {
                pid,
                call_id,
                tool,
                arguments,
            } => {
                let Some(job) = self.job_at_work(pid) else {
                    return;
                };
                let devices = Arc::clone(&self.devices);
                self.spawn(pid, async move {
                    let (resolved, unresolved) =
                        resolved_action(devices.of_job(job), &tool, &arguments).await;
                    let _ = sender.send(Input::ActionResolved {
                        pid,
                        call_id,
                        resolved,
                        unresolved,
                    });
                });
            }
            Output::RunTool {
                pid,
                call_id,
                call_seq,
                tool,
                arguments,
                confidentiality,
                scope,
                resolved,
                image,
            } => self.run_tools(
                pid,
                vec![ToolRun {
                    pid,
                    call_id,
                    call_seq,
                    tool,
                    arguments,
                    confidentiality,
                    scope,
                    resolved,
                    image,
                }],
            ),
            Output::AskApproval {
                pid,
                call_id,
                operation,
                rule,
                interrupted,
                confidentiality,
            } => {
                let Some(job) = self.processes.get(&pid).copied() else {
                    return;
                };
                let pending = Pending {
                    pid,
                    item: self.kernel.item_of(pid),
                    request: request_text(&operation, rule.as_deref(), interrupted),
                    operation: operation.op,
                    call_id: call_id.clone(),
                    confidentiality,
                };
                info!(
                    job = job.0,
                    request = pending.shown(),
                    "process needs an approval"
                );
                self.notify(pending.event(job));
                match self.settings.operator {
                    OperatorMode::Pending => {
                        self.approvals.entry(job).or_default().push(pending);
                    }
                    OperatorMode::Auto => {
                        let _ = sender.send(Input::Approval {
                            pid,
                            call_id,
                            allow: false,
                        });
                    }
                }
            }
            Output::WriteNote {
                pid, call_id, note, ..
            } => {
                let _ = sender.send(Input::NoteWritten { pid, call_id, note });
            }
            Output::AskOperator { pid, question } => {
                let Some(job) = self.processes.get(&pid).copied() else {
                    return;
                };
                info!(job = job.0, "process asks a operator");
                self.notify(self.question_event(job, pid, &question));
                match self.settings.operator {
                    OperatorMode::Pending => {
                        self.questions.insert(pid, (job, question));
                    }
                    OperatorMode::Auto => {
                        let _ = sender.send(Input::External {
                            pid,
                            event: ExternalEvent::OperatorReply {
                                text: AUTO_REPLY.to_owned(),
                                confidentiality: Confidentiality::Public,
                            },
                        });
                    }
                }
            }
            Output::SetTimer { timer, at } => {
                let delay = Duration::from_millis(at.0.saturating_sub(self.clock.now().0));
                let handle = tokio::spawn(async move {
                    time::sleep(delay).await;
                    let _ = sender.send(Input::TimerFired { timer });
                });
                self.timers.insert(timer, handle);
            }
            Output::CancelTimer { timer } => {
                if let Some(handle) = self.timers.remove(&timer) {
                    handle.abort();
                }
            }
        }
    }
}
