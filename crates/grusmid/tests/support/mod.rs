#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use grusmi_abi::PackageContents;
use grusmi_abi::control::{
    Call, Client, Installed, JobEvent, JobSummary, Launched, ProgramState, PsResult,
};
use grusmi_abi::device::Manifest;
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::{
    CoreSpec, CpuError, CpuRequest, CpuResponse, Finish, JobId, LogLine, Pid, Role, ToolCall,
    Usage, from_jsonl,
};
use grusmi_devices::{Fetch, Fetched, HttpDriver};
use grusmi_driver::Launcher;
use grusmi_egress::{Dialer, HostNetwork};
use grusmi_hal::{
    BoxFuture, CoreDriver, CoreStream, DeviceCall, DeviceDriver, Driver, DriverError,
    core_manifest, stream_from,
};
use grusmi_runtime::{CoreSlot, Cores, DaemonFile, External, WalConfig, build_devices};
use grusmi_sched::default_registry;
use grusmi_sim::replay_with;
use grusmi_testkit::{Target, static_binary};
use grusmid::{
    Attached, DaemonOptions, DriverPool, Drivers, Handle, Link, LinkRequest, Started, WallClock,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc::Receiver;
use tokio::sync::{Notify, oneshot, watch};

pub type Reply = Result<CpuResponse, CpuError>;

pub struct FakeClock {
    now: watch::Sender<Timestamp>,
    zone: Result<TimeZone, String>,
    waits: Mutex<Vec<Duration>>,
}

impl FakeClock {
    pub fn at(now: &str) -> FakeClock {
        FakeClock::in_zone(now, Ok(TimeZone::UTC))
    }

    pub fn in_zone(now: &str, zone: Result<TimeZone, String>) -> FakeClock {
        FakeClock {
            now: watch::Sender::new(now.parse().unwrap()),
            zone,
            waits: Mutex::new(Vec::new()),
        }
    }

    pub fn set(&self, now: &str) {
        self.now.send_replace(now.parse().unwrap());
    }

    pub fn waits(&self) -> Vec<Duration> {
        self.waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl WallClock for FakeClock {
    fn now(&self) -> Timestamp {
        *self.now.borrow()
    }

    fn zone(&self) -> Result<TimeZone, String> {
        self.zone.clone()
    }

    fn wait(&self, at_most: Duration) -> BoxFuture<'static, ()> {
        self.waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(at_most);
        let mut changes = self.now.subscribe();
        Box::pin(async move {
            if changes.changed().await.is_err() {
                future::pending().await
            }
        })
    }
}

pub struct Script {
    routes: Mutex<BTreeMap<String, VecDeque<Reply>>>,
    answers: Mutex<BTreeMap<String, Vec<String>>>,
    calls: AtomicUsize,
    down: AtomicBool,
}

impl Script {
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn go_down(&self) {
        self.down.store(true, Ordering::SeqCst);
    }

    pub fn answers(&self, title: &str) -> Vec<String> {
        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(title)
            .cloned()
            .unwrap_or_default()
    }
}

impl Driver for Script {
    fn describe(&self) -> Manifest {
        core_manifest("script")
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        Box::pin(future::ready(!self.down.load(Ordering::SeqCst)))
    }
}

impl CoreDriver for Script {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let prompt = request
            .messages
            .get(1)
            .and_then(|message| message.text.clone())
            .unwrap_or_default();
        let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        let route = routes.iter_mut().find(|(title, _)| reaches(&prompt, title));
        let next = route.map(|(title, replies)| {
            let answers = request
                .messages
                .iter()
                .filter(|message| message.role == Role::Tool)
                .filter_map(|message| message.text.clone())
                .collect();
            self.answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(title.clone(), answers);
            replies.pop_front()
        });
        let next = next.flatten();
        drop(routes);
        stream_from(async move {
            match next {
                Some(reply) => reply,
                None => future::pending().await,
            }
        })
    }
}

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

pub fn reaches(prompt: &str, title: &str) -> bool {
    match title.split_once(", line ") {
        Some((program, line)) => {
            prompt.starts_with(&format!("{program}.\n"))
                && prompt.contains(&format!("\nLine {line}.\n"))
        }
        None => prompt.contains(title),
    }
}

pub fn scripted(routes: Vec<(&str, Vec<Reply>)>) -> (Cores, Arc<Script>) {
    let spec = DaemonFile::parse(LOCAL_CORE).unwrap().nodes[0]
        .core_spec()
        .unwrap();
    let routes = routes
        .into_iter()
        .map(|(title, replies)| (title.to_owned(), replies.into()))
        .collect();
    let script = Arc::new(Script {
        routes: Mutex::new(routes),
        answers: Mutex::new(BTreeMap::new()),
        calls: AtomicUsize::new(0),
        down: AtomicBool::new(false),
    });
    let slot = CoreSlot {
        spec: spec.clone(),
        driver: script.clone(),
    };
    (Cores::from([(spec.id, slot)]), script)
}

pub fn calls(step: usize, calls: Vec<(&str, Value)>) -> Reply {
    let tool_calls = calls
        .into_iter()
        .enumerate()
        .map(|(index, (name, arguments))| ToolCall {
            id: format!("call_{step}_{index}"),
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

pub fn options(state_dir: &Path) -> DaemonOptions {
    DaemonOptions {
        state_dir: state_dir.to_path_buf(),
        private: Vec::new(),
        launcher: "/nonexistent/grusmi-launcher".into(),
        file: parse_file(""),
        probe_interval: Duration::from_millis(50),
        registry: Arc::new(default_registry()),
        rotate_at: grusmi_runtime::ROTATE_AT,
        compiler: grusmi_testkit::compile_granting,
        clock: Arc::new(FakeClock::at("2026-12-29T12:00:00Z")),
    }
}

pub fn task(name: &str, can: &str, instruction: &str) -> String {
    let can = if can.is_empty() {
        String::new()
    } else {
        format!("Can {can}\n")
    };
    format!("Program {name}\n{can}\n{instruction}, into result\nReturn result\n")
}

pub fn operator() -> Client {
    Client {
        uid: rustix::process::geteuid().as_raw(),
        exe: Some("/usr/bin/grusmi".to_owned()),
    }
}

pub async fn run(handle: &Handle, name: &str, source: &str) -> JobId {
    install_program(handle, source).await;
    run_installed(handle, name).await
}

pub async fn run_installed(handle: &Handle, name: &str) -> JobId {
    let call = Call::RunProgram {
        name: name.to_owned(),
        digest: None,
        arguments: BTreeMap::new(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = handle.registry(operator(), call).await.unwrap();
    serde_json::from_value::<Launched>(launched).unwrap().job
}

pub async fn run_task(handle: &Handle, name: &str, can: &str, instruction: &str) -> JobId {
    run(handle, name, &task(name, can, instruction)).await
}

pub fn files_node(root: &Path) -> String {
    format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n\n",
        root.display().to_string()
    )
}

type Ends = (Option<Receiver<JobEvent>>, oneshot::Receiver<JobSummary>);

pub trait Ending {
    fn split(self) -> Ends;
}

impl Ending for Attached {
    fn split(self) -> Ends {
        (Some(self.events), self.done)
    }
}

impl Ending for oneshot::Receiver<JobSummary> {
    fn split(self) -> Ends {
        (None, self)
    }
}

pub async fn finished(ending: impl Ending) -> JobSummary {
    let (_events, done) = ending.split();
    tokio::time::timeout(Duration::from_secs(20), done)
        .await
        .expect("the job did not finish in time")
        .expect("the daemon dropped the job")
}

pub const CORE: &str = "[[nodes]]\nname = \"ollama-small\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"m\"\n[nodes.core]\nconcurrency = 2\n\n";

pub type Decide = fn(usize, usize, &[String]) -> Reply;

pub type Titled = fn(&str, usize, usize, &[String]) -> Reply;

type Plan = Box<dyn Fn(&str, usize, usize, &[String]) -> Reply + Send + Sync>;

struct Gate {
    depth: usize,
    step: usize,
    open: Arc<Notify>,
}

pub struct Actor {
    decide: Plan,
    gate: Option<Gate>,
    seen: Mutex<Vec<(String, usize, Vec<String>)>>,
}

impl Actor {
    pub fn last(&self, depth: usize) -> Vec<String> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(_, seen, _)| *seen == depth)
            .map(|(_, _, answers)| answers.clone())
            .unwrap_or_default()
    }

    pub fn prompts(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(prompt, _, _)| prompt.clone())
            .collect()
    }

    pub fn last_of(&self, title: &str) -> Vec<String> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(prompt, depth, _)| *depth == 0 && reaches(prompt, title))
            .map(|(_, _, answers)| answers.clone())
            .unwrap_or_default()
    }
}

impl Driver for Actor {
    fn describe(&self) -> Manifest {
        core_manifest("actor")
    }
}

impl CoreDriver for Actor {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        let answers: Vec<String> = request
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .filter_map(|message| message.text.clone())
            .collect();
        let depth = answers
            .iter()
            .filter(|answer| answer.starts_with("clone returned 0"))
            .count();
        let step = answers.len();
        let prompt = request
            .messages
            .get(1)
            .and_then(|message| message.text.clone())
            .unwrap_or_default();
        let reply = (self.decide)(&prompt, depth, step, &answers);
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((prompt, depth, answers));
        let open = self
            .gate
            .as_ref()
            .filter(|gate| gate.depth == depth && gate.step == step)
            .map(|gate| gate.open.clone());
        stream_from(async move {
            if let Some(open) = open {
                open.notified().await;
            }
            reply
        })
    }
}

pub fn actor(decide: Decide, gate: Option<(usize, usize)>) -> (Cores, Arc<Actor>, Arc<Notify>) {
    titled_actor(
        Box::new(move |_, depth, step, answers| decide(depth, step, answers)),
        gate,
    )
}

pub fn titled(decide: Titled) -> (Cores, Arc<Actor>, Arc<Notify>) {
    titled_actor(Box::new(decide), None)
}

fn titled_actor(decide: Plan, gate: Option<(usize, usize)>) -> (Cores, Arc<Actor>, Arc<Notify>) {
    let spec = DaemonFile::parse(CORE).unwrap().nodes[0]
        .core_spec()
        .unwrap();
    let open = Arc::new(Notify::new());
    let actor = Arc::new(Actor {
        decide,
        gate: gate.map(|(depth, step)| Gate {
            depth,
            step,
            open: open.clone(),
        }),
        seen: Mutex::new(Vec::new()),
    });
    let slot = CoreSlot {
        spec: spec.clone(),
        driver: actor.clone(),
    };
    (Cores::from([(spec.id, slot)]), actor, open)
}

pub struct Pool {
    served: Mutex<Vec<(String, String, usize)>>,
    online: Mutex<BTreeMap<String, bool>>,
    held: Mutex<BTreeMap<String, Arc<Notify>>>,
}

impl Pool {
    pub fn served(&self, title: &str) -> Vec<(String, usize)> {
        self.served
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, prompt, _)| reaches(prompt, title))
            .map(|(core, _, step)| (core.clone(), *step))
            .collect()
    }

    pub fn cores_serving(&self, matches: impl Fn(&str) -> bool) -> Vec<String> {
        self.served
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, prompt, _)| matches(prompt))
            .map(|(core, _, _)| core.clone())
            .collect()
    }

    pub fn set_online(&self, core: &str, online: bool) {
        self.online
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(core.to_owned(), online);
    }

    pub fn hold(&self, title: &str) {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(title.to_owned(), Arc::new(Notify::new()));
    }

    pub fn release(&self, title: &str) {
        let gate = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(title);
        if let Some(gate) = gate {
            gate.notify_one();
        }
    }

    fn gate(&self, prompt: &str) -> Option<Arc<Notify>> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(title, _)| reaches(prompt, title))
            .map(|(_, gate)| Arc::clone(gate))
    }
}

pub struct Seat {
    spec: CoreSpec,
    pool: Arc<Pool>,
    decide: Titled,
}

impl Driver for Seat {
    fn describe(&self) -> Manifest {
        core_manifest("seat")
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        let online = self
            .pool
            .online
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&self.spec.id.0)
            .copied()
            .unwrap_or(true);
        Box::pin(future::ready(online))
    }
}

impl CoreDriver for Seat {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        let answers: Vec<String> = request
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .filter_map(|message| message.text.clone())
            .collect();
        let prompt = request
            .messages
            .get(1)
            .and_then(|message| message.text.clone())
            .unwrap_or_default();
        let step = answers.len();
        let reply = (self.decide)(&prompt, 0, step, &answers);
        let gate = self.pool.gate(&prompt);
        self.pool
            .served
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((self.spec.id.0.clone(), prompt, step));
        stream_from(async move {
            if let Some(gate) = gate {
                gate.notified().await;
            }
            reply
        })
    }
}

pub fn pool(file: &str, decide: Titled) -> (Cores, Arc<Pool>) {
    let pool = Arc::new(Pool {
        served: Mutex::new(Vec::new()),
        online: Mutex::new(BTreeMap::new()),
        held: Mutex::new(BTreeMap::new()),
    });
    let cores = parse_file(file)
        .nodes
        .iter()
        .filter(|node| node.class == grusmi_abi::DriverClass::Core)
        .map(|node| {
            let spec = node.core_spec().unwrap();
            let seat = Arc::new(Seat {
                spec: spec.clone(),
                pool: Arc::clone(&pool),
                decide,
            });
            (spec.id.clone(), CoreSlot { spec, driver: seat })
        })
        .collect();
    (cores, pool)
}

pub fn local_core() -> String {
    LOCAL_CORE.to_owned()
}

pub fn parse_file(file: &str) -> DaemonFile {
    let text = if file.contains("class = \"core\"") {
        file.to_owned()
    } else {
        format!("{file}\n{}", local_core())
    };
    DaemonFile::parse(&text).unwrap()
}

pub fn with_file(state: &TempDir, file: &str) -> DaemonOptions {
    let mut options = options(state.path());
    options.file = parse_file(file);
    options
}

pub fn files_root(state: &TempDir) -> PathBuf {
    state.path().join("files")
}

pub fn with_files(state: &TempDir, file: &str) -> DaemonOptions {
    let root = files_root(state);
    std::fs::create_dir_all(&root).unwrap();
    with_file(state, &format!("{file}\n{}", files_node(&root)))
}

pub fn call(step: usize, name: &str, arguments: Value) -> Reply {
    calls(step, vec![(name, arguments)])
}

pub fn write(step: usize, path: &str, content: &str) -> Reply {
    call(
        step,
        "fs.write",
        json!({ "path": path, "content": content }),
    )
}

pub fn exit(step: usize, result: &str) -> Reply {
    call(
        step,
        "sys_exit",
        json!({ "outcome": "done", "result": result }),
    )
}

pub fn fork(step: usize, arguments: Value) -> Reply {
    let mut arguments = arguments;
    arguments["mode"] = json!("fork");
    call(step, "sys_clone", arguments)
}

pub fn configured(state: &TempDir, file: &str) -> DaemonOptions {
    let mut options = options(state.path());
    options.file = DaemonFile::parse(&format!("{CORE}{file}")).unwrap();
    options
}

pub async fn ps(handle: &Handle) -> PsResult {
    serde_json::from_value(handle.call(Call::Ps).await.unwrap()).unwrap()
}

pub async fn wait_until(handle: &Handle, done: impl Fn(&PsResult) -> bool) -> PsResult {
    for _ in 0..500 {
        let result = ps(handle).await;
        if done(&result) {
            return result;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "ps never reached the expected state: {:?}",
        ps(handle).await
    );
}

pub async fn decide(handle: &Handle, job: JobId, deny: bool) {
    let inbox = handle.registry(operator(), Call::Inbox).await.unwrap();
    let items: Vec<InboxItem> = serde_json::from_value(inbox).unwrap();
    let approve = items
        .into_iter()
        .find_map(|item| match item {
            InboxItem::Approval {
                job: owner,
                pid,
                request,
                call,
                ..
            } if owner == job => Some(Call::Approve {
                job,
                pid,
                request,
                call,
                deny,
            }),
            _ => None,
        })
        .expect("no approval is waiting");
    handle.call(approve).await.unwrap();
}

pub fn process_is(pid: u64, state: &'static str) -> impl Fn(&PsResult) -> bool {
    move |result| {
        result
            .processes
            .iter()
            .any(|row| row.pid == Pid(pid) && row.state == state)
    }
}

pub async fn crash(daemon: Started) {
    daemon.task.abort();
    let _ = daemon.task.await;
}

pub fn wal(state: &TempDir) -> Vec<LogLine> {
    from_jsonl(&std::fs::read_to_string(state.path().join("wal.jsonl")).unwrap()).unwrap()
}

pub fn assert_replays(state: &TempDir) {
    assert_replays_with(state, &External::default());
}

pub fn assert_replays_with(state: &TempDir, external: &External) {
    let log = wal(state);
    let Some(LogLine::Header { workload, .. }) = log.first() else {
        panic!("no header");
    };
    let config = WalConfig::from_toml(workload).unwrap();
    let devices = build_devices(&config.nodes, external).unwrap();
    let kernel = config
        .build_kernel_with_devices(&default_registry(), &devices)
        .unwrap();
    let inputs = log
        .iter()
        .filter(|line| matches!(line, LogLine::Input { .. }))
        .count();
    assert_eq!(replay_with(&log, kernel), Ok(inputs));
}

pub async fn install_program(handle: &Handle, source: &str) -> Installed {
    let staged: Installed = serde_json::from_value(
        handle
            .registry(
                operator(),
                Call::ProgramInstall {
                    source: source.to_owned(),
                    approve: None,
                    parts: BTreeMap::new(),
                },
            )
            .await
            .unwrap(),
    )
    .unwrap();
    if staged.state != ProgramState::Pending {
        return staged;
    }
    handle
        .registry(
            operator(),
            Call::RequestApprove {
                id: staged.request.clone().unwrap(),
                digest: staged.digest.clone(),
            },
        )
        .await
        .unwrap();
    Installed {
        state: ProgramState::Approved,
        request: None,
        previous_can: None,
        pending_digest: None,
        ..staged
    }
}

const PROGRAM_HEADER: usize = 56;

fn elf_with(segments: &[u32], tag: &str) -> Vec<u8> {
    let mut image = vec![0; 64];
    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    image[16] = 3;
    image[18] = 62;
    image[32] = 64;
    image[52] = 64;
    image[54] = PROGRAM_HEADER as u8;
    image[56] = segments.len() as u8;
    for kind in segments {
        let mut header = [0; PROGRAM_HEADER];
        header[..4].copy_from_slice(&kind.to_le_bytes());
        image.extend(header);
    }
    image.extend(tag.as_bytes());
    image
}

pub fn elf(tag: &str) -> Vec<u8> {
    elf_with(&[6], tag)
}

pub fn dynamic_elf() -> Vec<u8> {
    elf_with(&[3], "")
}

struct Offline;

impl Fetch for Offline {
    fn fetch<'a>(&'a self, _: url::Url, _: usize) -> BoxFuture<'a, Result<Fetched, DriverError>> {
        Box::pin(future::ready(Err(DriverError::Unavailable)))
    }
}

pub struct WithHttp(pub Cores);

impl Drivers for WithHttp {
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String> {
        if request.node.driver != "http" {
            return self.0.link(request);
        }
        let hosts = request.node.settings.get("hosts").map(String::as_str);
        let http = HttpDriver::with_fetch(hosts, Arc::new(Offline))?;
        Ok(Link::Device(Arc::new(http)))
    }
}

#[derive(Default)]
pub struct Mail {
    sent: Mutex<Vec<DeviceCall>>,
}

impl Mail {
    pub fn sent(&self) -> Vec<DeviceCall> {
        self.sent.lock().unwrap().clone()
    }
}

impl Driver for Mail {
    fn describe(&self) -> Manifest {
        grusmi_testkit::mail_manifest()
    }
}

impl DeviceDriver for Mail {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        self.sent.lock().unwrap().push(call.clone());
        Box::pin(future::ready(Ok("done".to_owned())))
    }
}

pub struct WithMail(pub Cores, pub Arc<Mail>);

impl Drivers for WithMail {
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String> {
        match request.node.driver.as_str() {
            "mail" => Ok(Link::Device(self.1.clone())),
            _ => WithHttp(self.0.clone()).link(request),
        }
    }
}

pub fn mail_node(level: &str, commit: &[&str]) -> String {
    let is_secret = level == "confidential";
    format!(
        "[[nodes]]\nname = \"mail\"\ndriver = \"mail\"\nclass = \"device\"\nmax_confidentiality = \"{level}\"\ncommit = {commit:?}\n[nodes.settings]\nto = \"team@example.com, ana@example.com\"\nconfidential = \"{is_secret}\"\n"
    )
}

pub fn static_launcher() -> PathBuf {
    static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"))
}

pub fn driver_pool(state: &TempDir) -> DriverPool {
    DriverPool::new(
        Launcher::new(static_launcher(), state.path().join("empty")),
        Dialer::new(Arc::new(HostNetwork)),
    )
}

pub fn packaged(package: &str, driver: &'static str) -> PackageContents {
    let binary = static_binary(package, Target::Bin(driver));
    let listing = std::process::Command::new(&binary)
        .arg("--manifest")
        .output()
        .unwrap();
    assert!(listing.status.success(), "{listing:?}");
    let mut contents = PackageContents::default();
    contents.add("driver.toml", listing.stdout).unwrap();
    contents
        .add(driver, std::fs::read(&binary).unwrap())
        .unwrap();
    contents
}

pub fn openai() -> PackageContents {
    packaged("grusmi-driver-openai", "openai")
}

pub async fn install_driver(handle: &Handle, package: PackageContents) -> String {
    let staged = Call::DriverInstall {
        package,
        approve: None,
    };
    let staged = handle.registry(operator(), staged).await.unwrap();
    let digest = staged["digest"].as_str().unwrap().to_owned();
    let approve = Call::RequestApprove {
        id: staged["id"].as_str().unwrap().to_owned(),
        digest: digest.clone(),
    };
    handle.registry(operator(), approve).await.unwrap();
    digest
}

pub fn installed(with_launcher: bool) -> (TempDir, PathBuf) {
    let folder = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let daemon = folder.path().join("grusmid");
    std::fs::hard_link(env!("CARGO_BIN_EXE_grusmid"), &daemon).unwrap();
    if with_launcher {
        let launcher = folder.path().join("grusmi-launcher");
        std::fs::hard_link(static_launcher(), launcher).unwrap();
    }
    (folder, daemon)
}

pub fn unpacked(package: &PackageContents, folder: &Path) {
    std::fs::create_dir_all(folder).unwrap();
    for path in package.paths() {
        std::fs::write(folder.join(path), package.get(path).unwrap()).unwrap();
    }
}

pub fn compile(source: &str) -> Result<grusmi_abi::Executable, grusmi_lang::CompileError> {
    grusmi_testkit::compile_granting(source, &grusmi_lang::Phrases::builtin())
}
