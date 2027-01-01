use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::mem;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::berths::Berths;
use crate::clock::WallClock;
use crate::commands::Workshop;
use crate::drivers::{Drivers, Link, LinkRequest};
use crate::registry::{
    Demand, Registry as DriverRegistry, RegistryError, is_builtin as is_builtin_driver,
};
use grusmi_abi::bridge::Survey;
use grusmi_abi::command::{Command as NamedCommand, RUN_NODE, command_op};
use grusmi_abi::control::{
    Access, Call, Client, CoreRow, DIGEST_MISMATCH, INTERNAL_ERROR, INVALID_INPUT, Installed,
    JobEvent, JobRow, JobStatus, JobSummary, Launched, NO_NODE, NO_SUCH_JOB, NO_SUCH_NOTE,
    NOT_FOUND, NOT_WAITING, NodeRemoved, OperatorsReport, ProcessRow, ProgramRow, ProgramState,
    PsResult, REJECTED, ResourceRow, RpcError, SHARE_COMMAND, WatchEvent, is_unmapped,
};
use grusmi_abi::device::{OpSpec, name_in};
use grusmi_abi::flows::{OpFacts, node_of, refusal};
use grusmi_abi::gained::{Grant, granted};
use grusmi_abi::inbox::{InboxItem, approval_id, question_text};
use grusmi_abi::operations::{Offer, Worsening};
use grusmi_abi::registry::{Channel, Origin, RegistryView, RequestKind, Status as RegistryStatus};
use grusmi_abi::review::{Review, review};
use grusmi_abi::{
    BlockReason, CLI_USER, Confidentiality, CoreId, CoreSpec, DriverClass, Executable, Input,
    JobId, JobSpec, LineTable, LockMode, LogLine, NodeIdentity, NodeManifest, Note, Pid,
    ProcessState, RunPhase, SYS_MEM_READ, SYS_MEM_WRITE, Schema, TraceEvent, Ts, canonical_json,
    job_events, operation_label, text_reads_as,
};
use grusmi_core::process::{Life, ProcessInfo};
use grusmi_core::{Registry, ToolInfo};
use grusmi_devices::{Copies, Offered};
use grusmi_driver::Launcher;
use grusmi_hal::BoxFuture;
use grusmi_lang::{Compiler, Parts, Phrases, unvisited};
use grusmi_runtime::{
    Cores, DaemonFile, Engine, EngineSettings, External, FILES_DRIVER, Finished, ImageStore, Inbox,
    LostJob, OperatorMode, SecretStore, WalConfig, abandon, build_devices, check_destinations,
    check_images, check_node, check_shared_folders, job_dir, jobs_root, node_commands,
    private_folder, recover, retire_unready, still_pending, sweep_images, wall_ms,
};
use grusmi_store::{Store, open_or_rebuild};
use serde_json::{Value, json};
use tokio::sync::mpsc::{self, Receiver, Sender, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::jobs::{
    JobTrackers, OwnerRecord, closed_jobs, job_lines, lost_jobs, lost_summary, next_job,
    only_person, retired_jobs, write_summary,
};
use crate::observers::{Attached, JobObservers, OBSERVER_QUEUE, Observed};
use crate::operators::Operators;
use crate::programs::{ProgramError, ProgramStore};
use crate::roots::{check_root, declared_root};
use crate::schedules::Schedules;
use crate::sessions::Sessions;
use crate::setup::secret_store;

mod scheduling;
mod signing;

use self::signing::{equip, talks_to_a_server, with_accounts};

#[derive(Clone)]
pub struct DaemonOptions {
    pub state_dir: PathBuf,
    pub private: Vec<PathBuf>,
    pub launcher: PathBuf,
    pub file: DaemonFile,
    pub probe_interval: Duration,
    pub registry: Arc<Registry>,
    pub rotate_at: u64,
    pub compiler: Compiler,
    pub clock: Arc<dyn WallClock>,
}

enum Command {
    Call {
        call: Call,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    },
    Attach {
        job: JobId,
        reply: oneshot::Sender<Result<Attached, RpcError>>,
    },
    Watch {
        reply: oneshot::Sender<Receiver<WatchEvent>>,
    },
    Describe {
        client: Client,
        program: String,
        reply: oneshot::Sender<Result<Described, ApiError>>,
    },
    Launch {
        client: Client,
        launch: Launch,
        reply: oneshot::Sender<Result<JobId, ApiError>>,
    },
    Wait {
        client: Client,
        job: JobId,
        reply: oneshot::Sender<Result<oneshot::Receiver<JobSummary>, ApiError>>,
    },
    Observe {
        client: Client,
        job: JobId,
        reply: oneshot::Sender<Result<Attached, ApiError>>,
    },
    Subscribe {
        client: Client,
        reply: oneshot::Sender<Result<Receiver<Observed>, ApiError>>,
    },
    Cancel {
        client: Client,
        job: JobId,
        reply: oneshot::Sender<Result<(), ApiError>>,
    },
    Status {
        client: Client,
        job: JobId,
        reply: oneshot::Sender<Result<Standing, ApiError>>,
    },
    Registry {
        client: Client,
        call: Call,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    },
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiError {
    NotFound(String),
    PermissionDenied(String),
    FailedPrecondition(String),
    InvalidArgument(String),
    AlreadyExists(String),
    Internal(String),
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arguments {
    Text(BTreeMap<String, String>),
    Json(BTreeMap<String, String>),
}

impl Arguments {
    fn values(&self, executable: &Executable) -> Result<BTreeMap<String, Value>, String> {
        match self {
            Arguments::Text(given) => executable.read_arguments(given),
            Arguments::Json(given) => executable.check_arguments(given),
        }
    }

    fn read_as(&self, known: &BTreeMap<String, Value>) -> bool {
        let (Arguments::Text(given) | Arguments::Json(given)) = self;
        let same = |text: &String, value: &Value| match self {
            Arguments::Text(_) => text_reads_as(text, value),
            Arguments::Json(_) => canonical_json(text).as_ref() == Some(value),
        };
        given.len() == known.len()
            && given
                .iter()
                .all(|(name, text)| known.get(name).is_some_and(|value| same(text, value)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub status: Option<JobStatus>,
    pub program: String,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: String,
    pub digest: String,
    pub arguments: Arguments,
    pub request_id: String,
    pub public: Vec<String>,
    pub confidential: Vec<String>,
}

impl Launch {
    fn normalize(&mut self) {
        for names in [&mut self.public, &mut self.confidential] {
            names.sort();
            names.dedup();
        }
    }

    fn check_levels(&self, executable: &Executable) -> Result<(), String> {
        let input = |name: &String| executable.inputs.iter().find(|input| input.name == *name);
        for (level, names) in [
            ("public", &self.public),
            ("confidential", &self.confidential),
        ] {
            if let Some(name) = names.iter().find(|name| input(name).is_none()) {
                return Err(format!("{level} name `{name}` is not an input"));
            }
        }
        if let Some(name) = self
            .public
            .iter()
            .find(|name| self.confidential.contains(name))
        {
            return Err(format!(
                "input `{name}` cannot be both public and confidential"
            ));
        }
        let relaxed = self
            .public
            .iter()
            .find(|name| input(name).is_some_and(|input| !input.public));
        match relaxed {
            Some(name) => Err(format!(
                "input `{name}` is confidential and a launch cannot make it public: the program says it with Input {name} (public)"
            )),
            None => Ok(()),
        }
    }
}

#[derive(Clone)]
pub struct Handle {
    commands: UnboundedSender<Command>,
    requests: Sender<Command>,
    launcher: Arc<Launcher>,
    workshop: Arc<Workshop>,
}

fn stopped() -> RpcError {
    RpcError::new(INTERNAL_ERROR, "the daemon stopped")
}

impl Handle {
    pub async fn call(&self, call: Call) -> Result<Value, RpcError> {
        if call == Call::Isolation {
            return Ok(json!(self.launcher.probe().await));
        }
        if call == Call::Commands {
            return Ok(json!(self.workshop.report().await));
        }
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Call { call, reply })
            .map_err(|_| stopped())?;
        answer.await.map_err(|_| stopped())?
    }

    pub async fn registry(&self, client: Client, call: Call) -> Result<Value, RpcError> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Registry {
                client,
                call,
                reply,
            })
            .map_err(|_| stopped())?;
        answer.await.map_err(|_| stopped())?
    }

    pub fn stop(&self) {
        let _ = self.commands.send(Command::Stop);
    }

    async fn ask<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<Result<T, ApiError>>) -> Command,
    ) -> Result<T, ApiError> {
        let (reply, answer) = oneshot::channel();
        let unavailable = || ApiError::Unavailable("the daemon stopped".to_owned());
        self.requests
            .send(command(reply))
            .await
            .map_err(|_| unavailable())?;
        answer.await.map_err(|_| unavailable())?
    }

    pub async fn describe(&self, client: Client, program: String) -> Result<Described, ApiError> {
        self.ask(|reply| Command::Describe {
            client,
            program,
            reply,
        })
        .await
    }

    pub async fn launch(&self, client: Client, launch: Launch) -> Result<JobId, ApiError> {
        self.ask(|reply| Command::Launch {
            client,
            launch,
            reply,
        })
        .await
    }

    pub async fn wait(
        &self,
        client: Client,
        job: JobId,
    ) -> Result<oneshot::Receiver<JobSummary>, ApiError> {
        self.ask(|reply| Command::Wait { client, job, reply }).await
    }

    pub async fn observe(&self, client: Client, job: JobId) -> Result<Attached, ApiError> {
        self.ask(|reply| Command::Observe { client, job, reply })
            .await
    }

    pub async fn subscribe(&self, client: Client) -> Result<Receiver<Observed>, ApiError> {
        self.ask(|reply| Command::Subscribe { client, reply }).await
    }

    pub async fn cancel(&self, client: Client, job: JobId) -> Result<(), ApiError> {
        self.ask(|reply| Command::Cancel { client, job, reply })
            .await
    }

    pub async fn status(&self, client: Client, job: JobId) -> Result<Standing, ApiError> {
        self.ask(|reply| Command::Status { client, job, reply })
            .await
    }

    pub fn is_stopped(&self) -> bool {
        self.commands.is_closed()
    }

    pub async fn watch(&self) -> Result<Receiver<WatchEvent>, RpcError> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Watch { reply })
            .map_err(|_| stopped())?;
        answer.await.map_err(|_| stopped())
    }

    pub async fn attach(&self, job: JobId) -> Result<Attached, RpcError> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Attach { job, reply })
            .map_err(|_| stopped())?;
        answer.await.map_err(|_| stopped())?
    }
}

pub struct Started {
    pub handle: Handle,
    pub warnings: Vec<String>,
    pub task: JoinHandle<Result<(), String>>,
}

struct Job {
    title: String,
    dir: PathBuf,
    submitted: Ts,
    summary: Option<JobSummary>,
}

struct Daemon {
    engine: Engine,
    operators: Operators,
    state_dir: PathBuf,
    config: WalConfig,
    jobs: BTreeMap<JobId, Job>,
    cancelled: BTreeSet<JobId>,
    archive: BTreeMap<JobId, JobSummary>,
    observers: JobObservers,
    trackers: JobTrackers,
    watching: Vec<Sender<WatchEvent>>,
    file: DaemonFile,
    secrets: Arc<SecretStore>,
    sessions: Arc<Sessions>,
    commands: UnboundedSender<Command>,
    notes: Store,
    programs: ProgramStore,
    schedules: Schedules,
    clock: Arc<dyn WallClock>,
    owners: BTreeMap<JobId, OwnerRecord>,
    registry: DriverRegistry,
    drivers: Box<dyn Drivers>,
    kernel_registry: Arc<Registry>,
    rotate_at: u64,
    compiler: Compiler,
    linked: Linked,
    changing: BTreeMap<String, Changing>,
    duties: BTreeMap<String, Duty>,
    stopping: Option<BoxFuture<'static, ()>>,
    reload: bool,
    reloading: Option<Reloading>,
    settings: EngineSettings,
    observer: UnboundedSender<JobEvent>,
    tracer: UnboundedSender<TraceEvent>,
    traces: UnboundedReceiver<TraceEvent>,
    events: UnboundedReceiver<JobEvent>,
    denied: BTreeMap<JobId, Vec<String>>,
    workshop: Arc<Workshop>,
    copies: Arc<Copies>,
}

struct Orders {
    control: UnboundedReceiver<Command>,
    api: Receiver<Command>,
}

impl Orders {
    async fn next(&mut self) -> Option<Command> {
        tokio::select! {
            biased;
            command = self.control.recv() => command,
            Some(command) = self.api.recv() => Some(command),
        }
    }
}

fn named(client: &Client) -> String {
    let exe = client.exe.as_ref().map(|exe| format!(" exe {exe}"));
    format!("client uid {}{}", client.uid, exe.unwrap_or_default())
}

const REQUEST_QUEUE: usize = 64;
const STARTUP_PATIENCE: Duration = Duration::from_millis(500);
const NOTES_FILE: &str = "notes.sqlite";
const PROGRAMS_DIR: &str = "programs";
const SCHEDULES_DIR: &str = "schedules";
const SESSIONS_DIR: &str = "sessions";
const COPIES_DIR: &str = "copies";
const REMOVING_COPIES: Duration = Duration::from_secs(5);
pub(crate) const DRIVERS_DIR: &str = "drivers";

pub fn empty_folder(state_dir: &Path) -> PathBuf {
    state_dir.join(DRIVERS_DIR).join("empty")
}

fn note_id(text: &str) -> &str {
    text.strip_prefix("note:").unwrap_or(text)
}

fn rejected(message: impl Into<String>) -> RpcError {
    RpcError::new(REJECTED, message)
}

fn registry_error(error: RegistryError) -> RpcError {
    match error {
        RegistryError::NotFound(message) => RpcError::new(NOT_FOUND, message),
        RegistryError::DigestMismatch(message) => RpcError::new(DIGEST_MISMATCH, message),
        RegistryError::Refused(message) => rejected(message),
        installed @ RegistryError::Installed { .. } => rejected(installed.to_string()),
    }
}

fn program_error(error: ProgramError) -> RpcError {
    match error {
        ProgramError::Invalid(message) => rejected(message),
        ProgramError::NoNode(message) => RpcError::new(NO_NODE, message),
        ProgramError::NotFound(message) => RpcError::new(NOT_FOUND, message),
    }
}

const NOT_APPROVED: &str = "nothing was approved";
const NOT_RUN: &str = "nothing was run";
const UNRECOVERED: &str = "the kernel could not recover from a rejected input";

fn mismatch(
    digest: &str,
    wanted: &str,
    kind: &str,
    name: &str,
    outcome: &str,
) -> Result<(), RpcError> {
    if digest == wanted {
        return Ok(());
    }
    Err(RpcError::new(
        DIGEST_MISMATCH,
        format!("{kind} `{name}` is at digest {digest}, not {wanted}: {outcome}"),
    ))
}

fn api_rpc_error(error: ApiError) -> RpcError {
    match error {
        ApiError::NotFound(message) => RpcError::new(NOT_FOUND, message),
        ApiError::InvalidArgument(message) => RpcError::new(INVALID_INPUT, message),
        ApiError::FailedPrecondition(message) | ApiError::AlreadyExists(message) => {
            rejected(message)
        }
        ApiError::PermissionDenied(message)
        | ApiError::Internal(message)
        | ApiError::Unavailable(message) => RpcError::new(INTERNAL_ERROR, message),
    }
}

fn request_event(event: &JobEvent) -> Option<WatchEvent> {
    match event {
        JobEvent::Question {
            job,
            pid,
            item,
            question,
            public_only,
        } => Some(WatchEvent::Question {
            job: *job,
            pid: *pid,
            item: *item,
            question: question.clone(),
            public_only: *public_only,
        }),
        JobEvent::Approval {
            job,
            pid,
            item,
            request,
            call,
            ..
        } => Some(WatchEvent::Approval {
            job: *job,
            pid: *pid,
            item: *item,
            request: request.clone(),
            call: call.clone(),
        }),
        _ => None,
    }
}

fn no_such_job(job: JobId) -> RpcError {
    RpcError::new(NO_SUCH_JOB, format!("no job {}", job.0))
}

const NO_CORE: &str = "no core";

const STALLED: &str = "stalled";

fn state_label(state: &ProcessState) -> &'static str {
    match state {
        ProcessState::New => "new",
        ProcessState::Ready => "ready",
        ProcessState::Running(RunPhase::Calling { .. }) => "calling",
        ProcessState::Running(RunPhase::Resolving) | ProcessState::Blocked(BlockReason::Tool) => {
            "tools"
        }
        ProcessState::Blocked(BlockReason::Operator) => "waiting",
        ProcessState::Blocked(BlockReason::Approval)
        | ProcessState::Suspended(BlockReason::Approval) => "approval",
        ProcessState::Blocked(_) => "blocked",
        ProcessState::Suspended(_) => "suspended",
        ProcessState::Done | ProcessState::Failed(_) => "ended",
    }
}

fn status_label(status: JobStatus) -> &'static str {
    match status {
        JobStatus::Done => "done",
        JobStatus::Failed => "failed",
        JobStatus::Killed => "killed",
        JobStatus::Lost => "lost",
    }
}

fn daemon_identity() -> Client {
    Client {
        uid: fs::metadata("/proc/self").map_or(0, |metadata| metadata.uid()),
        exe: std::env::current_exe()
            .map(|path| path.display().to_string())
            .ok(),
    }
}

fn check_shared_folder(node: &NodeManifest) -> Result<(), String> {
    let Some(folder) = declared_root(node) else {
        return Ok(());
    };
    build_devices(std::slice::from_ref(node), &External::default())
        .and_then(|_| fs::read_dir(folder).map_err(|error| error.to_string()))
        .map(drop)
        .map_err(|_| {
            format!(
                "the folder {} is not visible to grusmid (uid {}); share it with: {SHARE_COMMAND}",
                folder.display(),
                rustix::process::geteuid().as_raw()
            )
        })
}

#[derive(Clone, Debug)]
pub struct Described {
    pub executable: Executable,
    pub review: Review,
}

#[derive(PartialEq)]
enum Duty {
    Core(Box<CoreSpec>),
    Device {
        tools: Vec<ToolInfo>,
        identity: Option<Box<NodeIdentity>>,
    },
}

impl Duty {
    fn is_of_the_same_node(&self, other: &Duty) -> bool {
        match (self, other) {
            (
                Duty::Device { identity: one, .. },
                Duty::Device {
                    identity: other, ..
                },
            ) => one.is_some() && one == other,
            _ => false,
        }
    }
}

fn duty(node: &NodeManifest, external: &External) -> Result<Duty, String> {
    if node.class == DriverClass::Core {
        return node.core_spec().map(Box::new).map(Duty::Core);
    }
    build_devices(std::slice::from_ref(node), external).map(|table| Duty::Device {
        tools: table.tool_infos(),
        identity: table.identity_of(&node.name).cloned().map(Box::new),
    })
}

fn turned_confidential(before: &Duty, after: &Duty) -> BTreeSet<String> {
    let (Duty::Device { tools: before, .. }, Duty::Device { tools: after, .. }) = (before, after)
    else {
        return BTreeSet::new();
    };
    let is_open = |info: &ToolInfo| info.confidentiality == Confidentiality::Public;
    let does_the_same =
        |known: &ToolInfo, info: &ToolInfo| name_in(node_of(&info.name), &known.name) == info.name;
    before
        .iter()
        .filter(|known| is_open(known))
        .filter(|known| {
            let mut secret = after.iter().filter(|info| !is_open(info));
            secret.any(|info| does_the_same(known, info))
        })
        .map(|known| node_of(&known.name).to_owned())
        .collect()
}

struct Unplaced {
    reason: String,
    duty: Option<Duty>,
    offer: Vec<Offered>,
}

struct Changing {
    before: Vec<Offered>,
    after: Vec<Offered>,
}

impl Changing {
    fn offers(&self, op: &str) -> bool {
        self.before
            .iter()
            .chain(&self.after)
            .any(|offered| offered.spec.name == op)
    }
}

fn is_changing(node: &str) -> String {
    format!("node {node} is changing; try again when the running jobs end")
}

fn duties(nodes: &[NodeManifest], external: &External) -> BTreeMap<String, Duty> {
    nodes
        .iter()
        .filter_map(|node| Some((node.name.clone(), duty(node, external).ok()?)))
        .collect()
}

struct Supplies<'a> {
    secrets: &'a Arc<SecretStore>,
    berths: &'a Arc<Berths>,
    sessions: &'a Arc<Sessions>,
}

struct Linked {
    demands: Vec<Demand>,
    effective: DaemonFile,
    cores: Cores,
    external: External,
    warnings: Vec<String>,
}

fn check_class(node: &NodeManifest, class: DriverClass) -> Result<(), String> {
    if node.class == class {
        return Ok(());
    }
    Err(format!(
        "driver \"{}\" is of class {} and the node is of class {}",
        node.driver,
        class.label(),
        node.class.label()
    ))
}

impl Linked {
    fn attach(
        &mut self,
        node: &NodeManifest,
        registry: &DriverRegistry,
        drivers: &mut dyn Drivers,
        supplies: &Supplies<'_>,
    ) -> Result<(), String> {
        check_node(node)?;
        if is_builtin_driver(&node.driver) {
            check_class(node, DriverClass::Device)?;
            let is_shared = self.effective.operators.is_some();
            check_root(node, is_shared)?;
            check_shared_folders(node, &self.effective.nodes)?;
            if is_shared {
                check_shared_folder(node)?;
            }
            return Ok(());
        }
        let package = registry.package(&node.driver);
        let digest = package.as_ref().ok().map(|found| found.tree_digest.clone());
        if let Ok(found) = &package {
            check_class(node, found.manifest.class)?;
            check_images(node, &found.manifest)?;
            found.manifest.serving(node)?;
        }
        if node.signed_in.is_none()
            && let Some(problem) = supplies.sessions.problem_of(node)
        {
            return Err(problem);
        }
        let request = LinkRequest {
            node,
            package,
            secrets: supplies.secrets,
            berths: supplies.berths,
            sessions: supplies.sessions,
        };
        match drivers.link(request)? {
            Link::Core(slot) => {
                self.cores.insert(slot.spec.id.clone(), slot);
            }
            Link::Device(driver) => {
                let manifest = driver.describe();
                check_destinations(node, &manifest)?;
                self.effective
                    .check_rule_names(node, &manifest, &registry.offered_ops())?;
                let alone = External {
                    devices: BTreeMap::from([(node.name.clone(), Arc::clone(&driver))]),
                    ..External::default()
                };
                build_devices(std::slice::from_ref(node), &alone)?;
                self.external.devices.insert(node.name.clone(), driver);
            }
        }
        if let Some(digest) = digest {
            self.external.digests.insert(node.driver.clone(), digest);
        }
        Ok(())
    }

    fn is_demanded(&self, node: &NodeManifest, demands: &[Demand]) -> bool {
        let named = |demand: &&Demand| demand.node.name == node.name;
        let known = self.demands.iter().find(named);
        let wanted = demands.iter().find(named);
        known.zip(wanted).is_some_and(|(known, wanted)| {
            known.node == wanted.node && known.driver.as_ref().ok() == wanted.driver.as_ref().ok()
        })
    }

    fn put_in_place(
        &mut self,
        demand: &Demand,
        expected: Option<&Duty>,
        registry: &DriverRegistry,
        drivers: &mut dyn Drivers,
        supplies: &Supplies<'_>,
    ) -> Result<(), Unplaced> {
        let node = &demand.node;
        let outcome = self
            .attach(node, registry, drivers, supplies)
            .and_then(|()| duty(node, &self.external))
            .map_err(|reason| Unplaced {
                reason,
                duty: None,
                offer: Vec::new(),
            })
            .and_then(|duty| {
                let reason = match expected {
                    Some(expected) if duty == *expected => return Ok(()),
                    Some(_) => "it changes what the running jobs count on",
                    None => "it is new",
                };
                Err(Unplaced {
                    reason: reason.to_owned(),
                    duty: Some(duty),
                    offer: self.offer_of(node),
                })
            });
        if outcome.is_err() {
            self.detach(&node.name);
            return outcome;
        }
        self.demands.push(demand.clone());
        self.demands.sort_by(|a, b| a.node.name.cmp(&b.node.name));
        self.effective.nodes.push(node.clone());
        self.effective.nodes.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(())
    }

    fn offer_of(&self, node: &NodeManifest) -> Vec<Offered> {
        build_devices(std::slice::from_ref(node), &self.external)
            .map(|table| table.offered_by(&node.name))
            .unwrap_or_default()
    }

    fn detach(&mut self, name: &str) {
        self.demands.retain(|demand| demand.node.name != name);
        self.effective.nodes.retain(|node| node.name != name);
        self.cores.remove(&CoreId::new(name));
        self.external.devices.remove(name);
    }

    fn names(&self) -> BTreeSet<String> {
        self.effective
            .nodes
            .iter()
            .map(|node| node.name.clone())
            .collect()
    }
}

fn link(
    file: &DaemonFile,
    registry: &mut DriverRegistry,
    drivers: &mut dyn Drivers,
    supplies: &Supplies<'_>,
    workshop: &Workshop,
    copies: &Arc<Copies>,
) -> (Linked, BoxFuture<'static, ()>) {
    registry.clear_degraded();
    let demands = registry.demands();
    let nodes: Vec<NodeManifest> = demands.iter().map(|demand| demand.node.clone()).collect();
    let mut linked = Linked {
        demands,
        effective: DaemonFile {
            nodes: Vec::new(),
            ..file.clone()
        },
        cores: Cores::new(),
        external: External {
            boxes: workshop.runner(),
            copies: Some(Arc::clone(copies)),
            ..External::default()
        },
        warnings: Vec::new(),
    };
    for node in nodes {
        match linked.attach(&node, registry, drivers, supplies) {
            Ok(()) => linked.effective.nodes.push(node),
            Err(error) => {
                linked.warnings.push(format!(
                    "node `{}` cannot connect and is degraded: {error}",
                    node.name
                ));
                registry.mark_degraded(&node.name, &error);
            }
        }
    }
    let stopping = drivers.retain(&linked.names());
    (linked, stopping)
}

struct Assembled {
    engine: Engine,
    inbox: Inbox,
    config: WalConfig,
    warnings: Vec<String>,
}

struct Wiring {
    state_dir: PathBuf,
    kernel_registry: Arc<Registry>,
    rotate_at: u64,
    settings: EngineSettings,
    observer: UnboundedSender<JobEvent>,
    tracer: UnboundedSender<TraceEvent>,
}

fn assemble(
    wiring: &Wiring,
    effective: &DaemonFile,
    external: &External,
    mut cores: Cores,
) -> Result<Assembled, String> {
    let recovered = recover(
        &wiring.state_dir,
        effective,
        external,
        wall_ms(),
        &wiring.kernel_registry,
        wiring.rotate_at,
    )?;
    cores.retain(|id, _| recovered.config.nodes.iter().any(|node| node.name == id.0));
    let (engine, inbox) = Engine::new(
        recovered.kernel,
        cores,
        recovered.journal,
        recovered.clock,
        wiring.settings,
        Some(wiring.observer.clone()),
    );
    let rebuild = {
        let config = recovered.config.clone();
        let registry = Arc::clone(&wiring.kernel_registry);
        let devices = Arc::clone(&recovered.devices);
        move || config.build_kernel_with_devices(&registry, &devices)
    };
    let engine = engine
        .with_devices(recovered.devices)
        .with_images(ImageStore::new(&wiring.state_dir))
        .with_rebuild(rebuild)
        .with_tracer(wiring.tracer.clone());
    Ok(Assembled {
        engine,
        inbox,
        config: recovered.config,
        warnings: recovered.warnings,
    })
}

async fn reload(
    wiring: Wiring,
    effective: DaemonFile,
    external: External,
    cores: Cores,
) -> Result<Assembled, String> {
    tokio::task::spawn_blocking(move || {
        let retired = retire_unready(&wiring.state_dir, &effective.nodes, &external, wall_ms())?;
        let mut assembled = assemble(&wiring, &effective, &external, cores)?;
        assembled.warnings.extend(retired);
        if assembled.config.nodes != effective.nodes {
            return Err("the log could not be rotated for the new nodes".to_owned());
        }
        Ok(assembled)
    })
    .await
    .map_err(|error| format!("the reload failed: {error}"))?
}

type Answer = (
    oneshot::Sender<Result<Value, RpcError>>,
    Result<Value, RpcError>,
);

struct Reloading {
    task: JoinHandle<Result<Assembled, String>>,
    answers: Vec<Answer>,
    deferred: Vec<Command>,
}

async fn reloaded(reloading: &mut Option<Reloading>) -> Result<Assembled, String> {
    match reloading {
        Some(reloading) => (&mut reloading.task)
            .await
            .map_err(|error| format!("the reload failed: {error}"))?,
        None => std::future::pending().await,
    }
}

fn only_reads(call: &Call) -> bool {
    matches!(
        call,
        Call::Ps
            | Call::Notes
            | Call::Note { .. }
            | Call::Trace { .. }
            | Call::Programs
            | Call::Registry
            | Call::NodeSurvey { .. }
            | Call::Requests
            | Call::Inbox
            | Call::Schedules
            | Call::Sessions
    )
}

fn waits_for_the_reload(command: &Command) -> bool {
    match command {
        Command::Call { call, .. } | Command::Registry { call, .. } => {
            !only_reads(call) && !talks_to_a_server(call)
        }
        Command::Launch { .. } | Command::Cancel { .. } => true,
        Command::Attach { .. }
        | Command::Watch { .. }
        | Command::Describe { .. }
        | Command::Wait { .. }
        | Command::Observe { .. }
        | Command::Subscribe { .. }
        | Command::Status { .. }
        | Command::Stop => false,
    }
}

pub async fn start(mut options: DaemonOptions, drivers: impl Drivers) -> Result<Started, String> {
    options.state_dir = std::path::absolute(&options.state_dir).map_err(|error| {
        format!(
            "cannot resolve the state directory `{}`: {error}",
            options.state_dir.display()
        )
    })?;
    let mut drivers: Box<dyn Drivers> = Box::new(drivers);
    let mut registry = DriverRegistry::open(&options.state_dir.join(DRIVERS_DIR))?
        .with_policy(options.file.approval.clone())
        .with_permissive(options.file.registry.permissive)
        .with_secrets(options.file.secrets.keys().cloned().collect());
    let workshop = Arc::new(Workshop::new(
        &options.file,
        &options.state_dir,
        &options.private,
    ));
    let copies = Arc::new(Copies::new(
        &options.state_dir.join(COPIES_DIR),
        options.file.copies.limits(),
    ));
    let left_boxes = workshop.clear_leftovers(registry.list().nodes).await;
    let secrets = Arc::new(secret_store(&options.file));
    let clock = Arc::clone(&options.clock);
    let (sessions, unread) = Sessions::open(
        &options.state_dir.join(SESSIONS_DIR),
        Arc::new(move || u64::try_from(clock.now().as_millisecond()).unwrap_or(0)),
        &secrets,
        drivers.errands(),
    )?;
    if !sessions.is_empty() {
        equip(&sessions, &registry);
    }
    let declared = with_accounts(&options.file.nodes, &sessions, &registry);
    registry.sync_config_nodes(&declared, daemon_identity())?;
    let (linked, stopping) = link(
        &options.file,
        &mut registry,
        drivers.as_mut(),
        &Supplies {
            secrets: &secrets,
            berths: workshop.berths(),
            sessions: &sessions,
        },
        &workshop,
        &copies,
    );
    stopping.await;
    let settings = EngineSettings {
        operator: OperatorMode::Pending,
        probe_interval: options.probe_interval,
    };
    let (observer, events) = mpsc::unbounded_channel();
    let (tracer, traces) = mpsc::unbounded_channel();
    let retired = retire_unready(
        &options.state_dir,
        &linked.effective.nodes,
        &linked.external,
        wall_ms(),
    )?;
    let wiring = Wiring {
        state_dir: options.state_dir.clone(),
        kernel_registry: Arc::clone(&options.registry),
        rotate_at: options.rotate_at,
        settings,
        observer: observer.clone(),
        tracer: tracer.clone(),
    };
    let Assembled {
        engine,
        inbox,
        config,
        warnings: recovery_warnings,
    } = assemble(
        &wiring,
        &linked.effective,
        &linked.external,
        linked.cores.clone(),
    )?;
    let mut warnings = options.file.rule_warnings(&registry.offered_ops());
    warnings.extend(secrets.credential_problems());
    warnings.extend(left_boxes);
    warnings.extend(unread);
    warnings.extend(linked.warnings.iter().cloned());
    warnings.extend(retired);
    warnings.extend(recovery_warnings);
    if options.file.registry.permissive {
        warnings.push(
            "permissive mode: nodes load without approval and this daemon is tainted".to_owned(),
        );
    }
    let operators = Operators::configured(options.file.operators.as_ref())?;
    let jobs = jobs_root(&options.state_dir);
    if jobs.exists() {
        private_folder(&jobs)?;
    }
    let sole_person = match options.file.operators {
        Some(_) => None,
        None => only_person(&options.state_dir, rustix::process::geteuid().as_raw()),
    };
    let (notes, rebuilt) = open_or_rebuild(
        &options.state_dir.join(NOTES_FILE),
        &options.state_dir,
        &|job| {
            OwnerRecord::read(&job_dir(&options.state_dir, job))
                .map(|owner| owner.client.uid)
                .ok()
                .or(sole_person)
        },
    )?;
    warnings.extend(rebuilt);
    let ownerless = notes.ownerless()?;
    if ownerless > 0 {
        warnings.push(format!(
            "{ownerless} notes have no known owner and no program receives them; see them with: grusmi memory list"
        ));
    }
    let programs = ProgramStore::open(&options.state_dir.join(PROGRAMS_DIR))?;
    registry.retain_program_requests(|name, digest| {
        programs.staged_digest(name).as_deref() == Some(digest)
    })?;
    warnings.extend(programs.problems().map(str::to_owned));
    let schedules = Schedules::open(&options.state_dir.join(SCHEDULES_DIR))?;
    warnings.extend(schedules.problems().cloned());
    warnings.extend(
        registry
            .list()
            .drivers
            .iter()
            .filter(|driver| driver.state == RegistryStatus::Tampered)
            .map(|driver| {
                format!(
                    "driver `{}` no longer matches its pinned files and cannot be used",
                    driver.name
                )
            }),
    );
    let ignored = retired_jobs(&options.state_dir);
    if ignored > 0 {
        warnings.push(format!(
            "{ignored} job folders come from a version that ran jobs in TOML and are ignored"
        ));
    }
    let (commands, received) = mpsc::unbounded_channel();
    let (requests, requested) = mpsc::channel(REQUEST_QUEUE);
    let mut daemon = Daemon {
        engine,
        operators,
        notes,
        programs,
        schedules,
        clock: options.clock,
        owners: BTreeMap::new(),
        state_dir: options.state_dir.clone(),
        jobs: BTreeMap::new(),
        cancelled: BTreeSet::new(),
        archive: BTreeMap::new(),
        observers: JobObservers::default(),
        trackers: JobTrackers::default(),
        watching: Vec::new(),
        file: options.file.clone(),
        secrets,
        sessions,
        commands: commands.clone(),
        registry,
        drivers,
        kernel_registry: Arc::clone(&options.registry),
        rotate_at: options.rotate_at,
        compiler: options.compiler,
        duties: duties(&config.nodes, &linked.external),
        config,
        linked,
        changing: BTreeMap::new(),
        stopping: None,
        reload: false,
        reloading: None,
        settings,
        observer,
        tracer,
        traces,
        events,
        denied: BTreeMap::new(),
        workshop: Arc::clone(&workshop),
        copies,
    };
    daemon.workshop.berths().report_to(daemon.engine.inputs());
    match daemon.restore(STARTUP_PATIENCE).await {
        Ok(restored) => {
            warnings.extend(restored);
            daemon.load_archive();
            warnings.extend(daemon.renew_programs()?);
            daemon.restore_schedules();
        }
        Err(failure) => {
            daemon.engine.shutdown();
            let leaving = daemon.drivers.retain(&BTreeSet::new());
            tokio::join!(leaving, daemon.settle_boxes());
            return Err(daemon.abandoned(failure));
        }
    }
    for warning in &warnings {
        warn!("{warning}");
    }
    let orders = Orders {
        control: received,
        api: requested,
    };
    let task = tokio::spawn(daemon.run(inbox, orders));
    Ok(Started {
        handle: Handle {
            commands,
            requests,
            launcher: Arc::new(Launcher::new(
                options.launcher,
                empty_folder(&options.state_dir),
            )),
            workshop,
        },
        warnings,
        task,
    })
}

fn pinned_commands(executable: &Executable) -> Vec<OpSpec> {
    let commands = executable.commands.iter();
    commands
        .map(|(name, command)| command_op(name, command))
        .collect()
}

impl Daemon {
    async fn restore(&mut self, patience: Duration) -> Result<Vec<String>, String> {
        let recovered = self.engine.lines().len();
        let mut warnings = Vec::new();
        let mut arrivals = Vec::new();
        for line in self.engine.lines() {
            match line {
                LogLine::Input {
                    ts,
                    input: Input::JobSubmitted { job, job_spec },
                } => arrivals.push((*job, job_spec.executable.name.clone(), *ts)),
                LogLine::Trace {
                    event: TraceEvent::JobCancelled { job },
                    ..
                } => {
                    self.cancelled.insert(*job);
                }
                _ => {}
            }
        }
        let mut orphans = Vec::new();
        let mut recorded = Vec::new();
        for (job, title, submitted) in arrivals {
            let dir = job_dir(&self.state_dir, job);
            match OwnerRecord::read(&dir) {
                Ok(owner) => {
                    self.owners.insert(job, owner);
                }
                Err(error) => {
                    warnings.push(format!("job {}: {error}", job.0));
                    orphans.push(job);
                }
            }
            recorded.push(job);
            self.jobs.insert(
                job,
                Job {
                    title,
                    dir,
                    submitted,
                    summary: None,
                },
            );
        }
        let engine = &self.engine;
        let past = self
            .trackers
            .resume(recorded, engine.lines(), |pid| engine.job_of(pid));
        for event in past {
            if let JobEvent::ScopeDenied {
                job, op, target, ..
            } = event
            {
                let denied = self.denied.entry(job).or_default();
                denied.push(operation_label(&op, &target));
            }
        }
        for (job, lost) in lost_jobs(&self.state_dir) {
            if self.jobs.contains_key(&job) {
                continue;
            }
            let dir = job_dir(&self.state_dir, job);
            let owner = OwnerRecord::read(&dir).ok();
            let title = owner
                .as_ref()
                .map(|owner| owner.program.clone())
                .unwrap_or_default();
            if let Some(owner) = owner {
                self.owners.insert(job, owner);
            }
            let summary = lost_summary(job, &dir, lost);
            self.jobs.insert(
                job,
                Job {
                    title,
                    dir,
                    submitted: Ts::ZERO,
                    summary: Some(summary),
                },
            );
        }
        if self.workshop.has_cleared() {
            self.remove_abandoned_copies().await;
        }
        let probed = self.engine.probe_cores_within(patience).await?;
        self.on_finished(probed);
        let open = still_pending(self.engine.lines(), recovered, self.engine.kernel());
        let resumed = self.engine.resume(open)?;
        self.on_finished(resumed);
        let finished: Vec<JobId> = self
            .jobs
            .keys()
            .copied()
            .filter(|job| self.status(*job).is_some())
            .collect();
        for job in finished {
            self.settle(job);
        }
        for job in orphans {
            if self.status(job).is_none() {
                let finished = self.engine.kill(job)?;
                self.on_finished(finished);
            }
        }
        warnings.extend(sweep_images(&self.state_dir, |job| {
            self.jobs.contains_key(&job) && self.settled(job).is_none()
        }));
        Ok(warnings)
    }

    async fn remove_abandoned_copies(&mut self) {
        let live = self.jobs.keys().copied();
        let live: BTreeSet<JobId> = live.filter(|job| self.status(*job).is_none()).collect();
        let copies = Arc::clone(&self.copies);
        let removed =
            tokio::task::spawn_blocking(move || copies.remove_abandoned(&copies.abandoned(&live)));
        let removed = removed.await.unwrap_or_else(|error| Err(error.to_string()));
        if let Err(problem) = removed {
            warn!(%problem, "the copies of an earlier run could not be removed");
        }
    }

    fn remove_copies(&self, job: JobId) {
        if self.copies.end(job) {
            self.copies.remove_later(job, move |problem| {
                warn!(job = job.0, %problem, "the copies of a job could not be removed");
            });
        }
    }

    async fn settle_boxes(&mut self) {
        self.workshop.settle().await;
        if !self.copies.settled(REMOVING_COPIES).await {
            warn!("some copies are still being removed; the next start removes what is left");
        }
    }

    fn archive_jobs(&mut self) {
        for (job, entry) in mem::take(&mut self.jobs) {
            if let Some(summary) = entry.summary
                && self.owners.contains_key(&job)
            {
                self.archive.insert(job, summary);
            }
        }
        self.cancelled.clear();
        self.denied.clear();
        self.trackers = JobTrackers::default();
    }

    fn load_archive(&mut self) {
        for (job, owner, summary) in closed_jobs(&self.state_dir) {
            if !self.jobs.contains_key(&job) {
                self.owners.insert(job, owner);
                self.archive.insert(job, summary);
            }
        }
    }

    async fn run(mut self, inbox: Inbox, commands: Orders) -> Result<(), String> {
        let served = self.serve(inbox, commands).await;
        if let Some(reloading) = self.reloading.take()
            && !reloading.task.is_finished()
        {
            reloading.task.abort();
            let _ = reloading.task.await;
        }
        self.engine.shutdown();
        let leaving = self.drivers.retain(&BTreeSet::new());
        tokio::join!(leaving, self.settle_boxes());
        if let Some(stopping) = self.stopping.take() {
            stopping.await;
        }
        served.map_err(|failure| self.abandoned(failure))
    }

    fn abandoned(&self, failure: String) -> String {
        let Some(broken) = self.engine.broken() else {
            return failure;
        };
        let reason = format!("{UNRECOVERED}: {broken}");
        let lost = LostJob::new(reason, Confidentiality::Confidential);
        match abandon(&self.state_dir, self.engine.lines(), &lost, wall_ms()) {
            Ok(warning) => {
                error!("{warning}");
                format!("{UNRECOVERED}: {warning}")
            }
            Err(problem) => format!("{UNRECOVERED}: {problem}"),
        }
    }

    async fn serve(&mut self, mut inbox: Inbox, mut commands: Orders) -> Result<(), String> {
        loop {
            let mut changed = None;
            let look_again = self.look_again();
            tokio::select! {
                Some(input) = inbox.recv(), if self.reloading.is_none() => {
                    self.forward_queued();
                    let finished = self.engine.step(input)?;
                    self.on_finished(finished);
                }
                () = look_again, if self.reloading.is_none() => {}
                Some(event) = self.events.recv() => self.forward(event),
                Some(event) = self.traces.recv() => self.on_trace(&event),
                fresh = reloaded(&mut self.reloading) => {
                    inbox = self.finish_reload(fresh?).await?;
                }
                command = commands.next() => match command {
                    None | Some(Command::Stop) => break,
                    Some(command)
                        if self.reloading.is_some() && waits_for_the_reload(&command) =>
                    {
                        self.defer(command);
                    }
                    Some(Command::Call { call, reply }) => {
                        let answer = self.call(call)?;
                        let _ = reply.send(answer);
                    }
                    Some(Command::Registry { client, call: call @ Call::RunProgram { .. }, reply }) => {
                        let answer = self.run_program(client, call)?;
                        let _ = reply.send(answer);
                    }
                    Some(Command::Registry { client, call: Call::NodeSurvey { manifest, approve }, reply }) => {
                        let origin = Origin { channel: Channel::Grusmi, client };
                        let survey = self.survey(&manifest, approve.as_deref(), &origin);
                        tokio::spawn(async move {
                            let answer = match survey {
                                Ok(survey) => survey.await,
                                Err(refused) => Err(refused),
                            };
                            let _ = reply.send(answer);
                        });
                    }
                    Some(Command::Registry { client, call, reply }) if talks_to_a_server(&call) => {
                        let origin = Origin { channel: Channel::Grusmi, client };
                        let errand = self.session_errand(call, &origin);
                        tokio::spawn(async move {
                            let answer = match errand {
                                Ok(errand) => errand.await,
                                Err(refused) => Err(refused),
                            };
                            let _ = reply.send(answer);
                        });
                    }
                    Some(Command::Registry { client, call, reply }) if only_reads(&call) => {
                        let _ = reply.send(self.registry_call(client, call));
                    }
                    Some(Command::Registry { client, call, reply }) => {
                        let earlier = mem::take(&mut self.reload);
                        changed = Some((reply, self.registry_call(client, call)));
                        if self.reload {
                            self.equip_sessions();
                            self.reconcile()?;
                        }
                        self.reload |= earlier;
                        self.review_schedules();
                    }
                    Some(Command::Attach { job, reply }) => {
                        self.forward_queued();
                        let _ = reply.send(self.attach(job));
                    }
                    Some(Command::Describe { client, program, reply }) => {
                        let _ = reply.send(self.describe(&client, &program));
                    }
                    Some(Command::Launch { client, launch, reply }) => {
                        let answer = self.launch(client, launch)?;
                        let _ = reply.send(answer);
                    }
                    Some(Command::Wait { client, job, reply }) => {
                        let _ = reply.send(self.owned(&client, job).map(drop).map(|()| self.wait(job)));
                    }
                    Some(Command::Observe { client, job, reply }) => {
                        self.forward_queued();
                        let _ = reply.send(self.owned(&client, job).map(drop).map(|()| self.observe(job)));
                    }
                    Some(Command::Subscribe { client, reply }) => {
                        self.forward_queued();
                        self.drain_traces();
                        let _ = reply.send(self.subscribe(client));
                    }
                    Some(Command::Cancel { client, job, reply }) => {
                        let answer = match self.owned(&client, job) {
                            Ok(_) => self.cancel(job)?,
                            Err(error) => Err(error),
                        };
                        let _ = reply.send(answer);
                    }
                    Some(Command::Status { client, job, reply }) => {
                        let _ = reply.send(self.owned(&client, job).map(|owner| Standing {
                            status: self.settled(job).map(|summary| summary.status),
                            program: owner.program.clone(),
                            digest: owner.digest.clone(),
                        }));
                    }
                    Some(Command::Watch { reply }) => {
                        self.forward_queued();
                        let pending = self.pending_requests();
                        let (sender, receiver) = mpsc::channel(pending.len() + OBSERVER_QUEUE);
                        for event in pending {
                            let _ = sender.try_send(event);
                        }
                        self.watching.push(sender);
                        let _ = reply.send(receiver);
                    }
                },
            }
            self.drain_traces();
            if self.reloading.is_none() {
                self.launch_due()?;
                self.check_scheduled_sessions();
                self.fail_stranded()?;
                self.start_reload();
            }
            self.answer_change(changed);
        }
        Ok(())
    }

    fn authorized(
        &self,
        client: &Client,
        program: &str,
        access: Access,
    ) -> Result<Executable, ApiError> {
        if !self.programs.permits(program, client, access) {
            let action = match access {
                Access::Describe => "describe",
                Access::Launch => "run",
            };
            return Err(ApiError::PermissionDenied(format!(
                "{} is not allowed to {action} `{program}`",
                named(client)
            )));
        }
        if let Some(problem) = self.programs.problem(program) {
            return Err(ApiError::FailedPrecondition(problem.to_owned()));
        }
        let executable = self
            .programs
            .get(program)
            .ok_or_else(|| ApiError::NotFound(format!("program `{program}` is not installed")))?;
        let digest = executable.digest();
        if self.registry.is_revoked(&digest) {
            return Err(ApiError::FailedPrecondition(format!(
                "program `{program}` at digest {digest} is revoked; install and approve a new version to run it"
            )));
        }
        if let Some(problem) = self.outdated_as(executable, |worse| worse.told) {
            return Err(ApiError::FailedPrecondition(problem));
        }
        Ok(executable.clone())
    }

    fn owned(&self, client: &Client, job: JobId) -> Result<&OwnerRecord, ApiError> {
        match self.owners.get(&job) {
            Some(owner) if owner.client.is_same_owner(client) => Ok(owner),
            _ => Err(ApiError::NotFound(format!("no job {}", job.0))),
        }
    }

    fn subscribe(&mut self, client: Client) -> Result<Receiver<Observed>, ApiError> {
        if self.programs.has_permit(&client) {
            return Ok(self.observers.subscribe(client));
        }
        Err(ApiError::PermissionDenied(format!(
            "{} is not allowed to use any program",
            named(&client)
        )))
    }

    fn cancel(&mut self, job: JobId) -> Result<Result<(), ApiError>, String> {
        if self.settled(job).is_some() {
            return Ok(Ok(()));
        }
        self.forward_queued();
        let finished = self.engine.kill(job)?;
        self.on_finished(finished);
        Ok(Ok(()))
    }

    fn requested(&self, client: &Client, request_id: &str) -> Option<(JobId, &OwnerRecord)> {
        if request_id.is_empty() {
            return None;
        }
        self.owners
            .iter()
            .find(|(_, owner)| owner.client.is_same_owner(client) && owner.request_id == request_id)
            .map(|(job, owner)| (*job, owner))
    }

    fn repeated(&self, client: &Client, launch: &Launch) -> Option<Result<JobId, ApiError>> {
        let (job, owner) = self.requested(client, &launch.request_id)?;
        let same = owner.program == launch.program
            && owner.digest == launch.digest
            && owner.public == launch.public
            && owner.confidential == launch.confidential
            && launch.arguments.read_as(&owner.arguments);
        Some(if same {
            Ok(job)
        } else {
            Err(ApiError::AlreadyExists(format!(
                "request id `{}` was already used for another launch",
                launch.request_id
            )))
        })
    }

    fn launch(
        &mut self,
        client: Client,
        mut launch: Launch,
    ) -> Result<Result<JobId, ApiError>, String> {
        launch.normalize();
        if let Some(repeated) = self.repeated(&client, &launch) {
            return Ok(repeated);
        }
        let executable = match self.authorized(&client, &launch.program, Access::Launch) {
            Ok(executable) => executable,
            Err(error) => return Ok(Err(error)),
        };
        if launch.digest != executable.digest() {
            return Ok(Err(ApiError::FailedPrecondition(format!(
                "`{}` changed: regenerate the stub or install it again",
                launch.program
            ))));
        }
        self.start_executable(client, executable, launch)
    }

    fn operator_executable(
        &self,
        name: &str,
        digest: Option<&str>,
    ) -> Result<Executable, RpcError> {
        if let Some(problem) = self.programs.problem(name) {
            return Err(rejected(problem));
        }
        let executable = self.programs.get(name).ok_or_else(|| {
            RpcError::new(
                NOT_FOUND,
                format!("program `{name}` is not installed or not approved"),
            )
        })?;
        let installed = executable.digest();
        if self.registry.is_revoked(&installed) {
            return Err(rejected(format!(
                "program `{name}` at digest {installed} is revoked; install and approve a new version to run it"
            )));
        }
        if let Some(problem) = self.outdated(executable) {
            return Err(rejected(problem));
        }
        if let Some(digest) = digest {
            mismatch(&installed, digest, "program", name, NOT_RUN)?;
        }
        Ok(executable.clone())
    }

    fn run_program(
        &mut self,
        client: Client,
        call: Call,
    ) -> Result<Result<Value, RpcError>, String> {
        let Call::RunProgram {
            name,
            digest,
            arguments,
            confidential,
            request_id,
        } = call
        else {
            return Ok(Err(rejected("this is not a run_program call")));
        };
        let request_id = request_id.unwrap_or_default();
        let known = self
            .requested(&client, &request_id)
            .map(|(_, owner)| owner.digest.clone());
        let mut launch = Launch {
            program: name.clone(),
            digest: digest.clone().or(known).unwrap_or_default(),
            arguments: Arguments::Text(arguments),
            request_id,
            public: Vec::new(),
            confidential,
        };
        launch.normalize();
        let started = match self.repeated(&client, &launch) {
            Some(repeated) => repeated,
            None => {
                let executable = match self.operator_executable(&name, digest.as_deref()) {
                    Ok(executable) => executable,
                    Err(error) => return Ok(Err(error)),
                };
                launch.digest = executable.digest();
                self.start_executable(client, executable, launch.clone())?
            }
        };
        let digest = launch.digest;
        Ok(match started {
            Ok(job) => Ok(json!(Launched {
                job,
                program: name,
                digest,
            })),
            Err(error) => Err(api_rpc_error(error)),
        })
    }

    fn remembered(&self, executable: &Executable, owner: u32) -> Result<Vec<Note>, String> {
        let uses_the_store = executable
            .can
            .iter()
            .any(|capability| [SYS_MEM_READ, SYS_MEM_WRITE].contains(&capability.op.as_str()));
        if uses_the_store {
            let devices = self.engine.devices();
            let name_now = |recorded: &NodeManifest| devices.prefix_now(recorded);
            self.notes.live(&executable.name, owner, &name_now)
        } else {
            Ok(Vec::new())
        }
    }

    fn start_executable(
        &mut self,
        client: Client,
        executable: Executable,
        launch: Launch,
    ) -> Result<Result<JobId, ApiError>, String> {
        let arguments = match launch.arguments.values(&executable) {
            Ok(arguments) => arguments,
            Err(problem) => return Ok(Err(ApiError::InvalidArgument(problem))),
        };
        if let Err(problem) = launch.check_levels(&executable) {
            return Ok(Err(ApiError::InvalidArgument(problem)));
        }
        if let Err(ended) = self.check_sessions(&executable) {
            return Ok(Err(ended));
        }
        let policy = match self.file.user_policy(CLI_USER) {
            Ok(policy) => policy,
            Err(error) => return Ok(Err(ApiError::Internal(error))),
        };
        let job = next_job(&self.state_dir, self.jobs.keys().copied());
        let dir = job_dir(&self.state_dir, job);
        let owner = OwnerRecord {
            client,
            request_id: launch.request_id,
            program: launch.program,
            digest: launch.digest,
            arguments,
            public: launch.public,
            confidential: launch.confidential.clone(),
        };
        let prepared = private_folder(&dir).and_then(|()| owner.write(&dir));
        if let Err(error) = prepared {
            return Ok(Err(ApiError::Internal(error)));
        }
        let notes = match self.remembered(&executable, owner.client.uid) {
            Ok(notes) => notes,
            Err(error) => return Ok(Err(ApiError::Internal(error))),
        };
        let title = executable.name.clone();
        let spec = JobSpec {
            arguments: owner
                .arguments
                .iter()
                .map(|(name, value)| (name.clone(), Schema::render(value)))
                .collect(),
            confidential: launch.confidential,
            notes,
            policy: Some(policy),
            owner: Some(owner.client.uid),
            ..JobSpec::new(executable)
        };
        let submitted = self.engine.now();
        self.jobs.insert(
            job,
            Job {
                title,
                dir,
                submitted,
                summary: None,
            },
        );
        self.owners.insert(job, owner);
        self.trackers.start(job);
        info!(job = job.0, "executable job submitted");
        let finished = self.engine.submit(job, spec)?;
        self.on_finished(finished);
        Ok(Ok(job))
    }

    fn status(&self, job: JobId) -> Option<JobStatus> {
        if self.engine.rejection(job).is_some() {
            return Some(JobStatus::Failed);
        }
        if self.engine.process_of(job).is_none() {
            return self.cancelled.contains(&job).then_some(JobStatus::Killed);
        }
        let end = self.engine.kernel().job_end(job)?;
        Some(if end.killed {
            JobStatus::Killed
        } else if end.ok {
            JobStatus::Done
        } else {
            JobStatus::Failed
        })
    }

    fn drain_traces(&mut self) {
        while let Ok(event) = self.traces.try_recv() {
            self.on_trace(&event);
        }
    }

    fn on_finished(&mut self, finished: Vec<Finished>) {
        self.drain_traces();
        self.forward_queued();
        for entry in finished {
            if self.engine.process_of(entry.job).is_none() {
                self.cancelled.insert(entry.job);
            }
            if self.status(entry.job).is_some() {
                self.settle(entry.job);
            }
        }
    }

    fn settle(&mut self, job: JobId) {
        let status = self.status(job).unwrap_or(JobStatus::Failed);
        let rejection = self.engine.rejection(job).cloned();
        let ended = self.engine.kernel().job_output(job);
        let (output, value, detail) = match status {
            JobStatus::Done => (ended, self.engine.kernel().job_value(job), None),
            _ => (None, None, ended),
        };
        let cancelled = self
            .cancelled
            .contains(&job)
            .then(|| "the job was killed before it started".to_owned());
        let denied = self.denied.remove(&job).unwrap_or_default();
        self.trackers.stop(job);
        self.remove_copies(job);
        self.drivers.end_job(job);
        let Some(entry) = self.jobs.get_mut(&job) else {
            return;
        };
        let confidential_failure = match &rejection {
            Some(rejection) => rejection.confidentiality == Confidentiality::Confidential,
            None => detail.is_some() && self.engine.kernel().has_confidential_failure(job),
        };
        let failure = rejection
            .map(|rejection| rejection.reason)
            .or(detail)
            .or(cancelled);
        let summary = JobSummary {
            job,
            status,
            failure,
            dir: entry.dir.display().to_string(),
            output,
            value,
            denied,
            blocked: self.engine.kernel().settled_blocks(job),
            confidential_failure,
        };
        info!(job = job.0, status = status_label(status), "job settled");
        if let Err(error) = write_summary(&entry.dir, &summary) {
            warn!(job = job.0, %error, "cannot record the closed job");
        }
        let owner = self.owners.get(&job).map(|owner| &owner.client);
        self.observers.settle(&summary, owner);
        entry.summary = Some(summary);
        self.record_run_end(job, status);
    }

    fn forward_queued(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.forward(event);
        }
    }

    fn forward(&mut self, event: JobEvent) {
        if let Some(request) = request_event(&event) {
            self.broadcast(request);
        }
        let owner = self.owners.get(&event.job()).map(|owner| &owner.client);
        self.observers.forward(&event, owner);
    }

    fn pending_of(&self, job: JobId) -> Vec<JobEvent> {
        let questions = self.engine.question_events(job);
        let approvals = self
            .engine
            .approvals(job)
            .iter()
            .map(|pending| pending.event(job));
        questions.chain(approvals).collect()
    }

    fn inbox(&self) -> Vec<InboxItem> {
        let mut items: Vec<InboxItem> = self
            .jobs
            .iter()
            .flat_map(|(job, entry)| {
                self.pending_of(*job)
                    .into_iter()
                    .filter_map(|event| InboxItem::of_event(&event, &entry.title))
            })
            .collect();
        let programs = self.program_rows();
        let mut requests = self.registry.list().requests;
        requests.sort_by_key(|request| request.created_ms);
        items.extend(requests.into_iter().map(|request| {
            let (can, permissions, review, pauses) = programs
                .iter()
                .find(|row| {
                    request.kind == RequestKind::Program
                        && row.name == request.name
                        && row.digest == request.digest
                })
                .map(|row| {
                    let (review, pauses) = (row.review.clone(), row.pauses.clone());
                    (row.can.clone(), row.permissions.clone(), review, pauses)
                })
                .unwrap_or_default();
            let approved = programs.iter().find(|row| {
                request.kind == RequestKind::Program
                    && row.name == request.name
                    && row.state == ProgramState::Approved
            });
            InboxItem::Install {
                previous_can: approved.map(|row| row.can.clone()),
                previous_review: approved.and_then(|row| row.review.clone()).map(Box::new),
                id: request.id,
                request: request.kind,
                name: request.name,
                digest: request.digest,
                can,
                permissions,
                review: review.map(Box::new),
                requested_by: request.requested_by,
                created_ms: request.created_ms,
                pauses,
            }
        }));
        items.extend(self.session_notices());
        items
    }

    fn pending_requests(&self) -> Vec<WatchEvent> {
        self.jobs
            .keys()
            .flat_map(|job| self.pending_of(*job))
            .filter_map(|event| request_event(&event))
            .collect()
    }

    fn broadcast(&mut self, event: WatchEvent) {
        self.watching
            .retain(|events| events.try_send(event.clone()).is_ok());
    }

    fn on_trace(&mut self, event: &TraceEvent) {
        if let Err(error) = self.notes.apply(event, &self.config.nodes) {
            warn!(%error, "the notes index missed an event");
        }
        if let TraceEvent::ScopeDenied {
            pid, op, target, ..
        } = event
            && let Some(job) = self.engine.job_of(*pid)
            && self
                .jobs
                .get(&job)
                .is_some_and(|entry| entry.summary.is_none())
        {
            self.denied
                .entry(job)
                .or_default()
                .push(operation_label(op, target));
        }
        let engine = &self.engine;
        if let Some(job_event) = self.trackers.event(event, |pid| engine.job_of(pid)) {
            self.forward(job_event);
        }
        if self.watching.is_empty() {
            return;
        }
        let job_of = |pid: Pid| self.engine.job_of(pid);
        let watched = match event {
            TraceEvent::Admitted { job, .. } => Some(WatchEvent::Admitted {
                job: *job,
                title: self
                    .jobs
                    .get(job)
                    .map(|entry| entry.title.clone())
                    .unwrap_or_default(),
            }),
            TraceEvent::SwappedOut { pid } => {
                job_of(*pid).map(|job| WatchEvent::Suspended { job, pid: *pid })
            }
            TraceEvent::SwappedIn { pid } => {
                job_of(*pid).map(|job| WatchEvent::Resumed { job, pid: *pid })
            }
            TraceEvent::BudgetWarned { job } => Some(WatchEvent::BudgetWarned { job: *job }),
            TraceEvent::LeakBlocked { pid, tool, .. } => job_of(*pid).map(|job| WatchEvent::Leak {
                job,
                tool: tool.clone(),
            }),
            TraceEvent::Stalled { pid } => {
                job_of(*pid).map(|job| WatchEvent::Stalled { job, pid: *pid })
            }
            TraceEvent::JobAccounted {
                job,
                tokens,
                calls,
                cost_micros,
                ..
            } => Some(WatchEvent::Finished {
                job: *job,
                ok: self.engine.kernel().job_end(*job).is_some_and(|end| end.ok),
                tokens: *tokens,
                calls: *calls,
                cost_micros: *cost_micros,
            }),
            _ => None,
        };
        if let Some(event) = watched {
            self.broadcast(event);
        }
    }

    fn settled(&self, job: JobId) -> Option<&JobSummary> {
        match self.jobs.get(&job) {
            Some(entry) => entry.summary.as_ref(),
            None => self.archive.get(&job),
        }
    }

    fn wait(&mut self, job: JobId) -> oneshot::Receiver<JobSummary> {
        let Some(summary) = self.settled(job).cloned() else {
            return self.observers.wait(job);
        };
        let (done, ended) = oneshot::channel();
        let _ = done.send(summary);
        ended
    }

    fn attach(&mut self, job: JobId) -> Result<Attached, RpcError> {
        if !self.jobs.contains_key(&job) {
            return Err(no_such_job(job));
        }
        Ok(self.observe(job))
    }

    fn observe(&mut self, job: JobId) -> Attached {
        self.drain_traces();
        let log = self.engine.lines();
        let mut past = job_events(log, job);
        let line_table = LineTable::of_job(log, job);
        past.extend(self.pending_of(job));
        let summary = self.settled(job).cloned();
        let mut attached = self.observers.observe(job, past, summary);
        attached.line_table = line_table;
        attached
    }

    fn call(&mut self, call: Call) -> Result<Result<Value, RpcError>, String> {
        self.forward_queued();
        match call {
            Call::Ps => Ok(Ok(json!(self.ps()))),
            Call::Notes => Ok(self
                .notes
                .notes()
                .map(|rows| json!(rows))
                .map_err(|error| RpcError::new(INTERNAL_ERROR, error))),
            Call::Note { id } => Ok(match self.notes.note(note_id(&id)) {
                Ok(Some(row)) => Ok(json!(row)),
                Ok(None) => Err(RpcError::new(
                    NO_SUCH_NOTE,
                    format!("there is no note `{}`", note_id(&id)),
                )),
                Err(error) => Err(RpcError::new(INTERNAL_ERROR, error)),
            }),
            Call::Reply {
                job,
                text,
                question,
                pid,
                public,
            } => {
                if !self.jobs.contains_key(&job) {
                    return Ok(Err(no_such_job(job)));
                }
                let Some(asker) = self.engine.asker(job, pid, question.as_deref()) else {
                    return Ok(Err(RpcError::new(
                        NOT_WAITING,
                        format!("job {} is not waiting for that reply", job.0),
                    )));
                };
                let level = if public {
                    Confidentiality::Public
                } else {
                    Confidentiality::Confidential
                };
                let finished = self.engine.reply(asker, text, level)?;
                self.on_finished(finished);
                Ok(Ok(json!({})))
            }
            Call::Kill { job } => {
                if !self.jobs.contains_key(&job) {
                    return Ok(Err(no_such_job(job)));
                }
                let finished = self.engine.kill(job)?;
                self.on_finished(finished);
                Ok(Ok(json!({})))
            }
            Call::Trace { job } => {
                if !self.jobs.contains_key(&job) {
                    return Ok(Err(no_such_job(job)));
                }
                Ok(Ok(json!(job_lines(self.engine.lines(), job))))
            }
            Call::Attach { .. } => Ok(Err(RpcError::new(
                INTERNAL_ERROR,
                "attach is streamed by the server",
            ))),
            Call::Isolation => Ok(Err(RpcError::new(
                INTERNAL_ERROR,
                "isolation is measured by the handle",
            ))),
            Call::Commands => Ok(Err(RpcError::new(
                INTERNAL_ERROR,
                "commands are examined by the handle",
            ))),
            Call::Watch => Ok(Err(RpcError::new(
                INTERNAL_ERROR,
                "watch is streamed by the server",
            ))),
            Call::Approve {
                job,
                pid,
                request,
                call,
                deny,
            } => {
                if !self.jobs.contains_key(&job) {
                    return Ok(Err(no_such_job(job)));
                }
                let wanted = self
                    .engine
                    .approvals(job)
                    .iter()
                    .find(|pending| pending.is(pid, &call, &request))
                    .cloned();
                let Some(wanted) = wanted else {
                    return Ok(Err(RpcError::new(
                        NOT_WAITING,
                        format!("job {} is not waiting for that approval", job.0),
                    )));
                };
                let finished = self.engine.approve(job, &wanted, !deny)?;
                self.on_finished(finished);
                Ok(Ok(json!({})))
            }
            Call::Allow { uid, .. } if is_unmapped(uid) => Ok(Err(rejected(format!(
                "uid {uid} stands for every uid this system cannot translate, so it cannot be allowed"
            )))),
            Call::Allow {
                program,
                uid,
                exe,
                access,
            } => Ok(self
                .programs
                .allow(&program, Client { uid, exe }, access)
                .map(|()| json!({}))
                .map_err(program_error)),
            Call::Programs => Ok(Ok(json!(self.program_rows()))),
            Call::ProgramInstall { .. }
            | Call::ProgramCheck { .. }
            | Call::ProgramRemove { .. }
            | Call::DriverInstall { .. }
            | Call::DriverRemove { .. }
            | Call::NodeAdd { .. }
            | Call::NodeSurvey { .. }
            | Call::NodeRemove { .. }
            | Call::Requests
            | Call::RequestApprove { .. }
            | Call::RequestDeny { .. }
            | Call::Revoke { .. }
            | Call::Registry
            | Call::Inbox
            | Call::RunProgram { .. }
            | Call::ScheduleAdd { .. }
            | Call::Schedules
            | Call::SchedulePause { .. }
            | Call::ScheduleResume { .. }
            | Call::ScheduleRemove { .. }
            | Call::SessionLook { .. }
            | Call::SessionBegin { .. }
            | Call::SessionFinish { .. }
            | Call::SessionKeep { .. }
            | Call::SessionRenew { .. }
            | Call::SessionEnd { .. }
            | Call::Sessions => Ok(Err(rejected(
                "registry calls need the identity of the client",
            ))),
        }
    }

    fn survey(
        &self,
        manifest: &NodeManifest,
        approve: Option<&str>,
        origin: &Origin,
    ) -> Result<BoxFuture<'static, Result<Value, RpcError>>, RpcError> {
        let bare = NodeManifest {
            signed_in: None,
            ..manifest.clone()
        };
        let package = self
            .registry
            .package_to_survey(&bare, approve, origin)
            .map_err(registry_error)?;
        let request = LinkRequest {
            node: &self.signed_node(bare)?,
            package: Ok(package),
            secrets: &self.secrets,
            berths: self.workshop.berths(),
            sessions: &self.sessions,
        };
        let survey = self.drivers.survey(request).map_err(rejected)?;
        Ok(Box::pin(async move {
            let text = survey.await.map_err(rejected)?;
            let survey: Survey = serde_json::from_str(&text)
                .map_err(|_| rejected("the driver gave a survey that cannot be read"))?;
            Ok(json!(survey))
        }))
    }

    fn registry_call(&mut self, client: Client, call: Call) -> Result<Value, RpcError> {
        let origin = Origin {
            channel: Channel::Grusmi,
            client,
        };
        match call {
            Call::ProgramInstall {
                source,
                parts,
                approve,
            } => self.install_program(&source, &parts, approve.as_deref(), &origin),
            Call::ProgramCheck { source, parts } => {
                let (executable, unoffered) = self.admissible_program(&source, &parts, None)?;
                let review = Some(self.told(&executable, self.phrases().ok().as_ref()));
                let pauses = self.paused_by(&executable);
                Ok(json!(Installed {
                    unoffered,
                    review,
                    pauses,
                    ..self.with_previous(self.programs.preview(&executable))
                }))
            }
            Call::ProgramRemove { name } => {
                let digest = self
                    .programs
                    .approved_digest(&name)
                    .or_else(|| self.programs.staged_digest(&name))
                    .unwrap_or_default();
                self.programs.remove(&name).map_err(program_error)?;
                self.registry
                    .forget_program(&name, &digest, &origin)
                    .map_err(registry_error)?;
                Ok(json!({}))
            }
            Call::DriverInstall { package, approve } => {
                let request = match (self.registry.install(&package, origin.clone()), &approve) {
                    (Ok(request), _) => request,
                    (Err(RegistryError::Installed { name, digest }), Some(approve)) => {
                        mismatch(&digest, approve, "driver", &name, NOT_APPROVED)?;
                        return Ok(json!({ "name": name, "digest": digest, "state": "approved" }));
                    }
                    (Err(error), _) => return Err(registry_error(error)),
                };
                if let Some(approve) = approve {
                    mismatch(
                        &request.digest,
                        &approve,
                        "driver",
                        &request.name,
                        NOT_APPROVED,
                    )?;
                    self.approve_request(&request.id, &approve, &origin)?;
                }
                self.reload = true;
                Ok(json!(request))
            }
            Call::DriverRemove { name } => {
                self.registry
                    .remove_driver(&name, &origin)
                    .map_err(registry_error)?;
                Ok(json!({}))
            }
            Call::NodeAdd { manifest, approve } => {
                let manifest = self.signed_node(*manifest)?;
                let entry = self
                    .registry
                    .add_node(manifest, origin.clone())
                    .map_err(registry_error)?;
                self.reload = true;
                let Some(approve) = approve else {
                    return Ok(json!(entry));
                };
                let name = entry.manifest.name.clone();
                mismatch(&entry.digest, &approve, "node", &name, NOT_APPROVED)?;
                if let Some(request) = self.registry.request_of(RequestKind::Node, &name) {
                    let id = request.id.clone();
                    self.approve_request(&id, &approve, &origin)?;
                }
                let view = self.registry.list();
                let approved = view
                    .nodes
                    .into_iter()
                    .find(|node| node.manifest.name == name)
                    .unwrap_or(entry);
                Ok(json!(approved))
            }
            Call::NodeRemove { name } => {
                let before = self.file.rule_warnings(&self.registry.offered_ops());
                self.registry
                    .remove_node(&name, &origin)
                    .map_err(registry_error)?;
                let mut warnings = self.file.rule_warnings(&self.registry.offered_ops());
                warnings.retain(|warning| !before.contains(warning));
                self.reload = true;
                Ok(json!(NodeRemoved { warnings }))
            }
            Call::Requests => Ok(json!(self.registry.list().requests)),
            Call::RequestApprove { id, digest } => {
                self.approve_request(&id, &digest, &origin)?;
                Ok(json!({}))
            }
            Call::RequestDeny { id } => {
                let program = self
                    .registry
                    .pending_request(&id)
                    .filter(|request| request.kind == RequestKind::Program)
                    .map(|request| request.name.clone());
                self.registry.deny(&id, &origin).map_err(registry_error)?;
                if let Some(name) = program {
                    self.programs.discard(&name).map_err(rejected)?;
                }
                Ok(json!({}))
            }
            Call::Revoke { digest } => {
                self.registry
                    .revoke(&digest, &origin)
                    .map_err(registry_error)?;
                self.reload = true;
                Ok(json!({}))
            }
            Call::Registry => Ok(json!(self.view())),
            Call::Inbox => Ok(json!(self.inbox())),
            Call::ScheduleAdd { .. }
            | Call::Schedules
            | Call::SchedulePause { .. }
            | Call::ScheduleResume { .. }
            | Call::ScheduleRemove { .. } => self.schedule_call(origin.client, call),
            Call::SessionBegin { .. } | Call::SessionKeep { .. } | Call::Sessions => {
                self.session_call(call, &origin)
            }
            _ => Err(rejected("this is not a registry call")),
        }
    }

    fn admissible_program(
        &self,
        source: &str,
        parts: &Parts,
        approve: Option<&str>,
    ) -> Result<(Executable, Vec<String>), RpcError> {
        let phrases = self.phrases()?.with_parts(parts.clone());
        self.check_changing(source, parts, &phrases)?;
        let mut executable = ProgramStore::build(
            self.compiler,
            source,
            &phrases,
            |op| self.is_of_files(op),
            |name| self.is_a_lock(name),
        )
        .and_then(|executable| self.check_leave(&executable).map(|()| executable))
        .map_err(program_error)?;
        executable.pin_commands(&self.commands());
        executable.pin_operations(&|op| self.offer(op));
        let digest = executable.digest();
        if let Some(approve) = approve {
            mismatch(&digest, approve, "program", &executable.name, NOT_APPROVED)?;
        }
        if self.registry.is_revoked(&digest) {
            return Err(rejected(format!(
                "program `{}` at this digest is revoked",
                executable.name
            )));
        }
        let unoffered = ProgramStore::unoffered(&executable, |op| self.engine.devices().knows(op));
        Ok((executable, unoffered))
    }

    fn changing_node(&self, executable: &Executable) -> Option<&str> {
        let ops = || executable.can.iter().map(|held| held.op.as_str());
        let mut nodes = self.changing.iter();
        let (name, _) = nodes.find(|(_, node)| ops().any(|op| node.offers(op)))?;
        Some(name)
    }

    fn check_changing(
        &self,
        source: &str,
        parts: &Parts,
        phrases: &Phrases,
    ) -> Result<(), RpcError> {
        if self.changing.is_empty() {
            return Ok(());
        }
        let compiled = (self.compiler)(source, phrases);
        if let Some(node) = compiled.as_ref().ok().and_then(|it| self.changing_node(it)) {
            return Err(rejected(is_changing(node)));
        }
        for offer in [
            |node: &Changing| node.before.clone(),
            |node: &Changing| node.after.clone(),
        ] {
            let differs = |changing: Vec<Offered>| {
                let phrases = self.phrases_with(changing).ok()?.with_parts(parts.clone());
                let compiled_then = (self.compiler)(source, &phrases);
                (compiled_then != compiled).then_some(compiled_then)
            };
            let all = self.changing.values().flat_map(offer).collect();
            let Some(compiled_then) = differs(all) else {
                continue;
            };
            let used = compiled_then.as_ref().ok();
            let used = used.and_then(|it| self.changing_node(it));
            let alone = || {
                let mut nodes = self.changing.iter();
                nodes.find(|(_, node)| differs(offer(node)).is_some())
            };
            let any = || self.changing.iter().next();
            let node = used.or_else(|| alone().or_else(any).map(|(name, _)| name.as_str()));
            return Err(rejected(is_changing(node.unwrap_or_default())));
        }
        Ok(())
    }

    fn offer(&self, op: &str) -> Option<Offer<'_>> {
        self.engine.devices().offer_of(op)
    }

    fn offered(&self, op: &str) -> Option<&OpSpec> {
        self.offer(op).map(|offer| offer.spec)
    }

    fn phrases(&self) -> Result<Phrases, RpcError> {
        self.phrases_with(Vec::new()).map_err(rejected)
    }

    fn phrases_with(&self, changing: Vec<Offered>) -> Result<Phrases, String> {
        let offered = [self.engine.devices().offered(), changing].concat();
        let known = |op: &str| offered.iter().find(|offered| offered.spec.name == op);
        let phrases = Phrases::new(offered.iter().map(|offered| &offered.spec))?
            .limited(|op| known(op).map(|offered| offered.ceiling))
            .reaching(|op| known(op).map(|offered| offered.places.clone()))
            .with_nodes(self.registry.node_names());
        Ok(phrases)
    }

    fn facts(&self, op: &str) -> Option<OpFacts> {
        let facts = self.offered(op)?.facts();
        let ceiling = self.engine.devices().ceiling_of(op);
        Some(OpFacts {
            ceiling: ceiling.unwrap_or(facts.ceiling),
            ..facts
        })
    }

    fn is_of_files(&self, op: &str) -> bool {
        self.engine.devices().driver_of(op) == Some(FILES_DRIVER)
    }

    fn is_a_lock(&self, name: &str) -> bool {
        self.config.classes.iter().any(|class| class.name == name)
    }

    fn check_leave(&self, executable: &Executable) -> Result<(), ProgramError> {
        let devices = self.engine.devices();
        ProgramStore::check_commits(executable, |op| devices.refuses(op))?;
        let facts = |op: &str| self.facts(op);
        ProgramStore::check_destinations(executable, facts, |written| {
            devices.refuses_destination(&written.op, &written.parameter, &written.address)
        })
    }

    fn check_program(&self, executable: &Executable) -> Result<(), ProgramError> {
        ProgramStore::check(
            executable,
            |op| self.facts(op),
            |op| self.is_of_files(op),
            |name| self.is_a_lock(name),
        )?;
        self.check_leave(executable)
    }

    fn install_program(
        &mut self,
        source: &str,
        parts: &Parts,
        approve: Option<&str>,
        origin: &Origin,
    ) -> Result<Value, RpcError> {
        let (executable, unoffered) = self.admissible_program(source, parts, approve)?;
        let review = Some(self.told(&executable, self.phrases().ok().as_ref()));
        let pauses = self.paused_by(&executable);
        let staged = self.programs.stage(executable).map_err(rejected)?;
        let mut installed = Installed {
            review,
            pauses,
            ..self.with_previous(staged)
        };
        installed.unoffered = unoffered;
        if installed.state == ProgramState::Approved {
            if installed.pending_digest.is_none() {
                self.registry
                    .drop_requests(RequestKind::Program, &installed.name)
                    .map_err(rejected)?;
            }
            return Ok(json!(installed));
        }
        let previous = self.programs.approved_digest(&installed.name);
        let request = match self.registry.request_program(
            &installed.name,
            &installed.digest,
            previous,
            origin,
        ) {
            Ok(request) => request,
            Err(error) => {
                self.programs.discard(&installed.name).map_err(rejected)?;
                return Err(registry_error(error));
            }
        };
        installed.request = Some(request.id.clone());
        let Some(approve) = approve else {
            return Ok(json!(installed));
        };
        self.approve_request(&request.id, approve, origin)?;
        Ok(json!(Installed {
            state: ProgramState::Approved,
            request: None,
            previous_can: None,
            previous_review: None,
            pending_digest: None,
            ..installed
        }))
    }

    fn is_as_shown(&self, executable: &Executable) -> bool {
        executable.outdated_command(&self.commands()).is_none()
            && executable.has_the_operations(&|op| self.offer(op))
    }

    fn renewed(&self, executable: &Executable) -> Option<Executable> {
        let mut renewed = executable.with_current_commands(&self.commands())?;
        renewed.pin_operations(&|op| self.offer(op));
        self.check_program(&renewed).ok()?;
        Some(renewed)
    }

    fn check_staged(&mut self, name: &str, origin: &Origin) -> Result<(), RpcError> {
        let Some(staged) = self.programs.staged(name) else {
            return Ok(());
        };
        if let Some(problem) = self.unready(staged) {
            let renewed = match self.changing_node(staged) {
                Some(_) => None,
                None => self.renewed(staged),
            };
            if let Some(renewed) = renewed {
                self.ask_again(renewed, origin).map_err(rejected)?;
            }
            return Err(problem);
        }
        Ok(())
    }

    fn unready(&self, staged: &Executable) -> Option<RpcError> {
        if let Some(node) = self.changing_node(staged) {
            return Some(rejected(is_changing(node)));
        }
        if let Err(problem) = self.check_program(staged) {
            return Some(program_error(problem));
        }
        (!self.is_as_shown(staged)).then(|| {
            rejected(format!(
                "program `{}` does something else since it was shown: look at it again and approve it in grusmi inbox",
                staged.name
            ))
        })
    }

    fn approve_request(&mut self, id: &str, digest: &str, origin: &Origin) -> Result<(), RpcError> {
        let request = self.registry.pending_request(id).cloned();
        if let Some(request) = request
            .as_ref()
            .filter(|request| request.kind == RequestKind::Program)
            && self.programs.staged_digest(&request.name).as_deref()
                != Some(request.digest.as_str())
        {
            return Err(RpcError::new(
                NOT_FOUND,
                format!(
                    "program `{}` has no staged version at the digest of request `{id}`",
                    request.name
                ),
            ));
        }
        if let Some(request) = &request
            && request.kind == RequestKind::Program
            && request.digest == digest
        {
            self.check_staged(&request.name, origin)?;
        }
        self.registry
            .approve(id, digest, origin)
            .map_err(registry_error)?;
        if let Some(request) = request.filter(|request| request.kind == RequestKind::Program) {
            self.programs
                .activate(&request.name, digest)
                .map_err(rejected)?;
            return Ok(());
        }
        self.reload = true;
        Ok(())
    }

    fn commands(&self) -> BTreeMap<String, NamedCommand> {
        let node = self.config.nodes.iter().find(|node| node.name == RUN_NODE);
        node.and_then(|node| node_commands(node).ok())
            .unwrap_or_default()
    }

    fn changed_since(&self, executable: &Executable) -> Option<Worsening> {
        executable
            .outdated_command(&self.commands())
            .map(|told| Worsening { told, values: None })
            .or_else(|| executable.worse_operation(&|op| self.offer(op)))
    }

    fn forbidden(&self, executable: &Executable) -> Option<String> {
        if let Err(problem) = self.check_leave(executable) {
            return Some(problem.to_string());
        }
        let facts = |op: &str| self.facts(op).or_else(|| executable.approved_facts(op));
        refusal(executable, &facts)
    }

    fn outdated(&self, executable: &Executable) -> Option<String> {
        self.outdated_as(executable, |worse| worse.to_string())
    }

    fn outdated_as(
        &self,
        executable: &Executable,
        told: impl Fn(Worsening) -> String,
    ) -> Option<String> {
        let name = &executable.name;
        let is_command = executable.outdated_command(&self.commands()).is_some();
        if !is_command && let Some(problem) = self.forbidden(executable) {
            return Some(format!("program `{name}`: {problem}"));
        }
        let problem = told(self.changed_since(executable)?);
        let remedy = if self.programs.staged(name).is_some() {
            "see the change and approve it in grusmi inbox"
        } else {
            "install it again to approve the change"
        };
        Some(format!("program `{name}`: {problem}; {remedy}"))
    }

    fn renew_programs(&mut self) -> Result<Vec<String>, String> {
        let origin = Origin {
            channel: Channel::Config,
            client: daemon_identity(),
        };
        let mut told = Vec::new();
        for name in self.programs.names() {
            let staged = self.programs.staged(&name);
            let approved = self.programs.get(&name);
            let changed = match staged {
                Some(staged) => Some(staged).filter(|staged| !self.is_as_shown(staged)),
                None => approved.filter(|approved| self.changed_since(approved).is_some()),
            };
            let is_lost = changed
                .is_some_and(|program| program.with_current_commands(&self.commands()).is_none());
            match changed.and_then(|program| self.renewed(program)) {
                Some(renewed) => self.ask_again(renewed, &origin)?,
                None if is_lost && staged.is_some() => {
                    let lost = staged.cloned();
                    self.forget_staged(&name)?;
                    if self.programs.get(&name).is_none() {
                        told.extend(lost.and_then(|lost| self.outdated(&lost)));
                    }
                }
                None => {}
            }
            let approved = self.programs.get(&name);
            told.extend(approved.and_then(|program| self.outdated(program)));
        }
        Ok(told)
    }

    fn ask_again(&mut self, renewed: Executable, origin: &Origin) -> Result<(), String> {
        let staged = self.programs.stage(renewed)?;
        let previous = self.programs.approved_digest(&staged.name);
        let is_new = staged.state == ProgramState::Pending;
        let is_asked = is_new
            && self
                .registry
                .request_program(&staged.name, &staged.digest, previous, origin)
                .is_ok();
        if !is_asked {
            self.forget_staged(&staged.name)?;
        }
        Ok(())
    }

    fn forget_staged(&mut self, name: &str) -> Result<(), String> {
        self.programs.discard(name)?;
        self.registry.drop_requests(RequestKind::Program, name)
    }

    fn program_rows(&self) -> Vec<ProgramRow> {
        let mut rows = self.programs.rows();
        let phrases = self.phrases().ok();
        for row in &mut rows {
            let executable = match row.state {
                ProgramState::Approved => self.programs.get(&row.name),
                ProgramState::Pending => self.programs.staged(&row.name),
                ProgramState::Stale => None,
            };
            row.review = executable.map(|known| self.told(known, phrases.as_ref()));
            if row.state == ProgramState::Pending {
                row.pauses = executable.map_or_else(Vec::new, |waits| self.paused_by(waits));
            }
            row.problem = match row.state {
                ProgramState::Approved => executable.and_then(|known| self.outdated(known)),
                ProgramState::Pending => executable
                    .and_then(|known| self.unready(known))
                    .map(|problem| problem.message),
                ProgramState::Stale => continue,
            };
        }
        rows
    }

    fn known<'o>(&'o self, pinned: &'o [OpSpec]) -> impl Fn(&str) -> Option<&'o OpSpec> {
        |op| {
            let pinned = pinned.iter().find(|spec| spec.name == op);
            pinned.or_else(|| self.offered(op))
        }
    }

    fn reviewed(&self, executable: &Executable) -> Review {
        review(executable, &self.known(&pinned_commands(executable)))
    }

    fn told(&self, executable: &Executable, phrases: Option<&Phrases>) -> Review {
        let found = phrases.map(|phrases| unvisited(executable, phrases));
        Review {
            unvisited: found.unwrap_or_default(),
            ..self.reviewed(executable)
        }
    }

    fn granted(&self, executable: &Executable) -> Vec<Grant> {
        granted(executable, &self.known(&pinned_commands(executable)))
    }

    fn with_previous(&self, installed: Installed) -> Installed {
        let previous = installed
            .previous_can
            .as_ref()
            .and_then(|_| self.programs.get(&installed.name));
        Installed {
            previous_review: previous.map(|known| self.reviewed(known)),
            ..installed
        }
    }

    fn describe(&self, client: &Client, program: &str) -> Result<Described, ApiError> {
        let executable = self.authorized(client, program, Access::Describe)?;
        Ok(Described {
            review: self.reviewed(&executable),
            executable,
        })
    }

    fn view(&self) -> RegistryView {
        let mut view = self.registry.list();
        let mut processes = self.drivers.views();
        for entry in &mut view.nodes {
            entry.process = processes.remove(&entry.manifest.name);
        }
        self.mark_sessions(&mut view);
        view
    }

    fn reconcile(&mut self) -> Result<(), String> {
        let demands = self.registry.demands();
        let gone: Vec<NodeManifest> = self
            .linked
            .effective
            .nodes
            .iter()
            .filter(|node| !self.linked.is_demanded(node, &demands))
            .cloned()
            .collect();
        for node in &gone {
            self.linked.detach(&node.name);
        }
        let (back, sealed) = self.put_in_place(&demands);
        for node in &sealed {
            let finished = self.engine.seal_node(node)?;
            self.on_finished(finished);
        }
        let changed = || gone.iter().chain(&back);
        if changed().next().is_none() {
            return Ok(());
        }
        if changed().any(|node| node.class == DriverClass::Device) {
            self.renew_devices();
        }
        let stopping = self.drivers.retain(&self.linked.names());
        self.keep(stopping);
        let cores = |nodes: &[NodeManifest]| -> Vec<CoreId> {
            nodes
                .iter()
                .filter(|node| node.class == DriverClass::Core)
                .map(|node| CoreId::new(node.name.clone()))
                .collect()
        };
        for core in cores(&gone) {
            let finished = self.engine.withdraw_core(&core)?;
            self.on_finished(finished);
        }
        for core in cores(&back) {
            if let Some(slot) = self.linked.cores.get(&core).cloned() {
                let finished = self.engine.put_core(slot)?;
                self.on_finished(finished);
            }
        }
        Ok(())
    }

    fn put_in_place(&mut self, demands: &[Demand]) -> (Vec<NodeManifest>, BTreeSet<String>) {
        let linked = self.linked.names();
        let mut back = Vec::new();
        let mut sealed = BTreeSet::new();
        let mut earlier = mem::take(&mut self.changing);
        for demand in demands {
            let node = &demand.node;
            let expected = self.duties.get(&node.name);
            let is_new_core = expected.is_none() && node.class == DriverClass::Core;
            if linked.contains(&node.name) || is_new_core {
                continue;
            }
            let placed = self.linked.put_in_place(
                demand,
                expected,
                &self.registry,
                self.drivers.as_mut(),
                &Supplies {
                    secrets: &self.secrets,
                    berths: self.workshop.berths(),
                    sessions: &self.sessions,
                },
            );
            match placed {
                Ok(()) => back.push(node.clone()),
                Err(Unplaced {
                    reason,
                    duty,
                    offer,
                }) => {
                    info!(
                        node = node.name,
                        "the node waits for the running jobs: {reason}"
                    );
                    let before = earlier.remove(&node.name).map_or_else(
                        || self.engine.devices().offered_by(&node.name),
                        |known| known.before,
                    );
                    let changing = Changing {
                        before,
                        after: offer,
                    };
                    self.changing.insert(node.name.clone(), changing);
                    if let Some(after) = &duty {
                        let renamed = |before: &&Duty| before.is_of_the_same_node(after);
                        let before = self.duties.values().filter(renamed).chain(expected);
                        sealed.extend(before.flat_map(|before| turned_confidential(before, after)));
                    }
                }
            }
        }
        (back, sealed)
    }

    fn fail_stranded(&mut self) -> Result<(), String> {
        let away: Vec<String> = self
            .config
            .nodes
            .iter()
            .filter(|node| {
                let core = CoreId::new(node.name.clone());
                node.class == DriverClass::Core && !self.linked.cores.contains_key(&core)
            })
            .map(|node| format!("`{}`", node.name))
            .collect();
        if away.is_empty() {
            return Ok(());
        }
        let reason = format!(
            "no core can run the job: node {} was withdrawn or changed while it ran",
            away.join(", ")
        );
        for job in self.engine.stranded_jobs() {
            let finished = self.engine.fail(job, reason.clone())?;
            self.on_finished(finished);
        }
        Ok(())
    }

    fn renew_devices(&mut self) {
        let recorded = &self.config.nodes;
        let nodes: Vec<NodeManifest> = self
            .linked
            .effective
            .nodes
            .iter()
            .filter(|node| recorded.iter().any(|known| known.name == node.name))
            .cloned()
            .collect();
        match build_devices(&nodes, &self.linked.external) {
            Ok(table) => self.engine.set_devices(Arc::new(table)),
            Err(error) => warn!("cannot rebuild the device table: {error}"),
        }
    }

    fn keep(&mut self, stopping: BoxFuture<'static, ()>) {
        let earlier = self.stopping.take();
        self.stopping = Some(Box::pin(async move {
            if let Some(earlier) = earlier {
                earlier.await;
            }
            stopping.await;
        }));
    }

    fn after_the_stop(&mut self, answer: Answer) -> Answer {
        let Some(stopping) = self.stopping.take() else {
            return answer;
        };
        let (reply, answer) = answer;
        let (early, answered) = oneshot::channel();
        tokio::spawn(async move {
            stopping.await;
            if let Ok(answer) = answered.await {
                let _ = reply.send(answer);
            }
        });
        (early, answer)
    }

    fn idle(&self) -> bool {
        let kernel = self.engine.kernel();
        kernel.live_processes() == 0
            && kernel.queued_jobs() == 0
            && self.jobs.values().all(|job| job.summary.is_some())
    }

    fn defer(&mut self, command: Command) {
        if let Some(reloading) = &mut self.reloading {
            reloading.deferred.push(command);
        }
    }

    fn answer_change(&mut self, changed: Option<Answer>) {
        let Some((reply, answer)) = changed.map(|changed| self.after_the_stop(changed)) else {
            return;
        };
        match &mut self.reloading {
            Some(reloading) => reloading.answers.push((reply, answer)),
            None => {
                let _ = reply.send(answer);
            }
        }
    }

    fn start_reload(&mut self) {
        if !self.reload || !self.idle() {
            return;
        }
        if self.linked.effective.nodes == self.config.nodes
            && self.linked.demands == self.registry.demands()
        {
            self.reload = false;
            self.review_schedules();
            return;
        }
        self.reload = false;
        let (linked, stopping) = link(
            &self.file,
            &mut self.registry,
            self.drivers.as_mut(),
            &Supplies {
                secrets: &self.secrets,
                berths: self.workshop.berths(),
                sessions: &self.sessions,
            },
            &self.workshop,
            &self.copies,
        );
        self.linked = linked;
        self.keep(stopping);
        for warning in &self.linked.warnings {
            warn!("{warning}");
        }
        self.engine.retire();
        let wiring = Wiring {
            state_dir: self.state_dir.clone(),
            kernel_registry: Arc::clone(&self.kernel_registry),
            rotate_at: self.rotate_at,
            settings: self.settings,
            observer: self.observer.clone(),
            tracer: self.tracer.clone(),
        };
        let task = tokio::spawn(reload(
            wiring,
            self.linked.effective.clone(),
            self.linked.external.clone(),
            self.linked.cores.clone(),
        ));
        self.reloading = Some(Reloading {
            task,
            answers: Vec::new(),
            deferred: Vec::new(),
        });
    }

    async fn finish_reload(&mut self, assembled: Assembled) -> Result<Inbox, String> {
        let Assembled {
            engine,
            inbox,
            config,
            warnings,
        } = assembled;
        for warning in &warnings {
            warn!("{warning}");
        }
        self.engine = engine;
        self.workshop.berths().report_to(self.engine.inputs());
        self.duties = duties(&config.nodes, &self.linked.external);
        self.config = config;
        self.changing.clear();
        self.archive_jobs();
        let mut told = self.restore(Duration::ZERO).await?;
        told.extend(self.renew_programs()?);
        for warning in told {
            warn!("{warning}");
        }
        self.review_schedules();
        if let Some(reloading) = self.reloading.take() {
            for (reply, answer) in reloading.answers {
                let _ = reply.send(answer);
            }
            for command in reloading.deferred {
                let _ = self.commands.send(command);
            }
        }
        Ok(inbox)
    }

    fn ps(&mut self) -> PsResult {
        let kernel = self.engine.kernel();
        let jobs = |processes: &[(Pid, LockMode)]| -> Vec<JobId> {
            processes
                .iter()
                .filter_map(|(pid, _)| self.engine.job_of(*pid))
                .collect()
        };
        let resources = kernel
            .locks()
            .into_iter()
            .map(|lock| ResourceRow {
                class: lock.name,
                holders: jobs(&lock.holders),
                waiters: jobs(&lock.waiters),
            })
            .collect();
        let cores = kernel
            .cores()
            .into_iter()
            .map(|core| CoreRow {
                id: core.id,
                size: core.size,
                online: core.online,
                in_flight: core.in_flight,
                concurrency: core.concurrency,
                context_window: core.context_window,
                input_cost: core.input_cost,
            })
            .collect();
        PsResult {
            jobs: self.rows(),
            resources,
            processes: self.process_rows(),
            cores,
            taint: self.registry.taint(),
            uid: Some(rustix::process::geteuid().as_raw()),
            operators: self
                .file
                .operators
                .as_ref()
                .map(|operators| OperatorsReport {
                    uids: operators.uids.clone(),
                    group: operators.group.clone(),
                }),
        }
    }

    fn process_rows(&self) -> Vec<ProcessRow> {
        let kernel = self.engine.kernel();
        let processes = kernel.processes();
        let shared = |info: &ProcessInfo| {
            processes
                .iter()
                .filter(|other| other.job == info.job)
                .count()
                > 1
        };
        processes
            .iter()
            .filter(|info| info.life != Life::Reaped && shared(info))
            .map(|info| ProcessRow {
                pid: info.pid,
                ppid: info.ppid,
                job: info.job,
                kind: if info.tgid == info.pid {
                    "process"
                } else {
                    "thread"
                }
                .to_owned(),
                state: match (&info.life, kernel.process_state(info.pid)) {
                    (Life::Zombie, _) => "zombie",
                    (_, Some(_)) if kernel.lacks_core(info.pid) => NO_CORE,
                    (_, Some(_)) if kernel.process_stalled(info.pid) => STALLED,
                    (_, Some(state)) => state_label(&state),
                    (_, None) => "new",
                }
                .to_owned(),
                tokens: kernel.process_tokens(info.pid).unwrap_or(0),
                program: kernel.process_program(info.pid),
            })
            .collect()
    }

    fn children_alive(&self, job: JobId, root: Pid) -> bool {
        self.engine
            .kernel()
            .processes()
            .iter()
            .any(|info| info.job == job && info.pid != root && info.life == Life::Alive)
    }

    fn rows(&mut self) -> Vec<JobRow> {
        let now = self.engine.now();
        self.jobs
            .iter()
            .map(|(job, entry)| {
                let pid = self
                    .engine
                    .kernel()
                    .job_leader(*job)
                    .or_else(|| self.engine.process_of(*job));
                let state = pid.and_then(|pid| self.engine.kernel().process_state(pid));
                let stalled = self.engine.kernel().job_stalled(*job);
                let orphaned = matches!(state, Some(ProcessState::Done | ProcessState::Failed(_)))
                    && pid.is_some_and(|pid| self.children_alive(*job, pid));
                let label = match (&entry.summary, &state) {
                    (Some(summary), _) => status_label(summary.status),
                    (None, Some(_)) if stalled => STALLED,
                    (None, Some(_)) if orphaned => "children",
                    (None, Some(_))
                        if pid.is_some_and(|pid| self.engine.kernel().lacks_core(pid)) =>
                    {
                        NO_CORE
                    }
                    (None, Some(state)) => state_label(state),
                    (None, None) => "queued",
                };
                let core = match &state {
                    Some(ProcessState::Running(RunPhase::Calling { core })) => Some(core.clone()),
                    _ => None,
                };
                let (budget, warned) = self
                    .engine
                    .kernel()
                    .job_budget(*job)
                    .map_or((None, false), |(budget, warned)| (Some(budget), warned));
                let usage = self.engine.kernel().job_usage(*job);
                JobRow {
                    job: *job,
                    title: entry.title.clone(),
                    state: label.to_owned(),
                    core,
                    tokens: self.engine.kernel().job_tokens(*job),
                    age_ms: now.since(entry.submitted).0,
                    question: self
                        .engine
                        .question_events(*job)
                        .find_map(|event| match event {
                            JobEvent::Question {
                                question,
                                public_only,
                                ..
                            } => Some(question_text(&question, public_only)),
                            _ => None,
                        })
                        .or_else(|| {
                            self.engine.approvals(*job).first().map(|pending| {
                                let id = approval_id(
                                    *job,
                                    pending.pid,
                                    &pending.request,
                                    &pending.call_id,
                                );
                                format!(
                                    "approve {}? (grusmi inbox answer {id} --approve)",
                                    pending.request
                                )
                            })
                        }),
                    budget,
                    warned,
                    calls: usage.calls,
                    cost_micros: usage.cost_micros,
                    stalled,
                    faults: usage.faults,
                    turns: usage.turns,
                }
            })
            .collect()
    }
}
