use std::collections::BTreeMap;
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use grusmi_abi::device::{DriverClass, Manifest, OpSpec};
use grusmi_abi::registry::{DriverState, ProcessView};
use grusmi_abi::{Confidentiality, CpuError, CpuRequest, FileFence};
use grusmi_hal::{
    Allowance, BoxFuture, CoreDriver, CoreEvent, CoreStream, DeviceCall, DeviceDriver, Driver,
    DriverError, RESOLVE_FLAG, lexical_path,
};
use serde_json::Value;
use tokio::io::AsyncRead;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, interval_at, sleep, timeout};
use tokio_stream::StreamExt;
use tonic::transport::Channel;

use crate::client::{OPEN_DEADLINE, RemoteCore, RemoteDevice, connect_announced, handshake};
use crate::error::Failure;
use crate::redact::{self, Late, Redactor};
use crate::restarts::{Next, Window};
use crate::stream::{Produced, produce};

pub const DEVICE_DEADLINE: Duration = Duration::from_secs(120);
const START_DEADLINE: Duration = Duration::from_secs(20);
const CONFIGURE_DEADLINE: Duration = Duration::from_secs(10);
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(5);
const PROBE_DEADLINE: Duration = Duration::from_secs(10);
const HEARTBEAT: Duration = Duration::from_secs(15);
const EXIT_GRACE: Duration = Duration::from_millis(200);
const KILL_DEADLINE: Duration = Duration::from_secs(5);
const COLLECT_DEADLINE: Duration = Duration::from_secs(6);
const SILENT_HEARTBEATS: u32 = 3;
const HIDDEN_LOG: &str = "the driver writes to its error output, which is hidden because the node takes confidential data";
const CHANNEL_CLOSED: &str = "the driver closed its channel";
const TRANSIENT: DriverError = DriverError::Transient { retry_after: None };

pub type Secrets = BTreeMap<String, Vec<u8>>;
pub type SecretReader = Arc<dyn Fn() -> Result<Secrets, String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    Permanent(String),
    Transient(String),
}

pub struct Running {
    pub channel: UnixStream,
    pub log: Option<Box<dyn AsyncRead + Send + Unpin>>,
    pub pid: Option<u32>,
    pub fence: Option<FileFence>,
    pub memory: Result<(), String>,
    pub exit: BoxFuture<'static, String>,
    pub guard: Box<dyn Send>,
}

pub trait Starter: Send + Sync {
    fn start(&self) -> BoxFuture<'_, Result<Running, StartError>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub silence: Duration,
    pub total: Duration,
}

#[derive(Clone)]
pub struct Supervised {
    pub node: String,
    pub manifest: Manifest,
    pub ops: Vec<OpSpec>,
    pub settings: BTreeMap<String, String>,
    pub secrets: SecretReader,
    pub late: Late,
    pub limits: Limits,
    pub confidentiality: Confidentiality,
}

enum Remote {
    Core(RemoteCore),
    Device(RemoteDevice),
}

impl Remote {
    fn driver(&self) -> &dyn Driver {
        match self {
            Remote::Core(core) => core,
            Remote::Device(device) => device,
        }
    }

    async fn open(class: DriverClass, channel: Channel) -> Result<Remote, DriverError> {
        match class {
            DriverClass::Core => RemoteCore::open(channel).await.map(Remote::Core),
            DriverClass::Device => RemoteDevice::open(channel).await.map(Remote::Device),
            DriverClass::Accelerator => Err(DriverError::Permanent {
                reason: "accelerators cannot be supervised yet".to_owned(),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd)]
enum Stage {
    Alive,
    Fallen,
    Collected,
}

fn advance(stage: &watch::Sender<Stage>, next: Stage) {
    stage.send_if_modified(|stage| {
        let moves = *stage < next;
        if moves {
            *stage = next;
        }
        moves
    });
}

struct Incarnation {
    generation: u64,
    pid: Option<u32>,
    fence: Option<FileFence>,
    remote: Remote,
    channel: Channel,
    redactor: Redactor,
    stage: Arc<watch::Sender<Stage>>,
}

enum Outcome<T> {
    Answered(Result<T, DriverError>),
    Lost,
}

trait Question: Sync {
    type Reply: Send;

    fn put(
        &self,
        device: &RemoteDevice,
    ) -> impl Future<Output = Result<Self::Reply, Failure>> + Send;
}

struct Call<'c>(&'c DeviceCall);

struct Look<'c>(&'c DeviceCall);

struct Resolve<'c>(&'c str, &'c Value);

impl Question for Call<'_> {
    type Reply = String;

    async fn put(&self, device: &RemoteDevice) -> Result<String, Failure> {
        device.put_call(self.0).await
    }
}

impl Question for Look<'_> {
    type Reply = Vec<u8>;

    async fn put(&self, device: &RemoteDevice) -> Result<Vec<u8>, Failure> {
        device.put_look(self.0).await
    }
}

impl Question for Resolve<'_> {
    type Reply = Option<String>;

    async fn put(&self, device: &RemoteDevice) -> Result<Option<String>, Failure> {
        device.put_resolve(self.0, self.1).await
    }
}

impl Incarnation {
    async fn reached(&self, awaited: Stage) {
        let mut stage = self.stage.subscribe();
        let _ = stage.wait_for(|stage| *stage >= awaited).await;
    }

    async fn watch<T>(&self, call: impl Future<Output = Result<T, Failure>>) -> Outcome<T> {
        let answer = tokio::select! {
            biased;
            answer = call => answer,
            () = self.reached(Stage::Fallen) => return Outcome::Lost,
        };
        match answer {
            Err(Failure::Broken) => Outcome::Lost,
            Err(Failure::Answered(error)) => Outcome::Answered(Err(self.redactor.error(error))),
            Ok(answer) => Outcome::Answered(Ok(answer)),
        }
    }
}

type Attempt = watch::Receiver<Option<Result<Arc<Incarnation>, DriverError>>>;

#[derive(Default)]
struct State {
    live: Option<Arc<Incarnation>>,
    last: Option<Arc<watch::Sender<Stage>>>,
    tasks: Vec<JoinHandle<()>>,
    attempt: Option<Attempt>,
    launching: bool,
    generation: u64,
    window: Window,
    refused: Option<String>,
    reason: Option<String>,
    stopped: bool,
}

impl State {
    fn keep(&mut self, task: JoinHandle<()>) {
        self.tasks.retain(|task| !task.is_finished());
        self.tasks.push(task);
    }
}

struct Shared {
    plan: Supervised,
    starter: Arc<dyn Starter>,
    state: Mutex<State>,
    closing: watch::Sender<bool>,
    stopping: tokio::sync::Mutex<Vec<JoinHandle<()>>>,
}

pub struct Supervisor {
    shared: Arc<Shared>,
}

struct Launched {
    incarnation: Incarnation,
    watched: Watched,
}

struct Watched {
    stage: Arc<watch::Sender<Stage>>,
    exit: BoxFuture<'static, String>,
    exited: Option<String>,
    gone: oneshot::Receiver<()>,
    closed: bool,
    guard: Option<Box<dyn Send>>,
}

impl Watched {
    async fn exit(&mut self) -> String {
        if let Some(reason) = &self.exited {
            return reason.clone();
        }
        let reason = (&mut self.exit).await;
        self.exited = Some(reason.clone());
        reason
    }

    async fn broken(&mut self) {
        if !self.closed {
            tokio::select! {
                biased;
                reason = &mut self.exit, if self.exited.is_none() => self.exited = Some(reason),
                _ = &mut self.gone => self.closed = true,
            }
        }
    }

    async fn last_words(&mut self) -> Option<String> {
        let reason = timeout(EXIT_GRACE, self.exit()).await.ok()?;
        Some(format!("the driver ended: {reason}"))
    }

    async fn ended(&mut self) -> String {
        self.broken().await;
        let reason = self.last_words().await;
        reason.unwrap_or_else(|| CHANNEL_CLOSED.to_owned())
    }

    async fn kill(mut self) {
        drop(self.guard.take());
        if timeout(KILL_DEADLINE, self.exit()).await.is_ok() {
            return;
        }
        tracing::error!(target: "driver", "a killed driver has not ended yet");
        tokio::spawn(async move {
            self.exit().await;
        });
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        advance(&self.stage, Stage::Collected);
    }
}

struct Clearing(Weak<Shared>);

impl Drop for Clearing {
    fn drop(&mut self) {
        let Some(shared) = self.0.upgrade() else {
            return;
        };
        let mut state = shared.state();
        state.attempt = None;
        state.launching = false;
        if std::thread::panicking() {
            state.reason = Some("the start broke off".to_owned());
        }
    }
}

async fn collected(stage: &watch::Sender<Stage>) -> bool {
    let mut stage = stage.subscribe();
    let collected = stage.wait_for(|stage| *stage == Stage::Collected);
    timeout(COLLECT_DEADLINE, collected).await.is_ok()
}

async fn last_one_collected(
    shared: &Weak<Shared>,
    closing: &mut watch::Receiver<bool>,
) -> Result<(), DriverError> {
    let last = {
        let shared = shared.upgrade().ok_or(DriverError::Unavailable)?;
        shared.state().last.clone()
    };
    let Some(last) = last else {
        return Ok(());
    };
    tokio::select! {
        collected = collected(&last) => collected.then_some(()).ok_or(DriverError::Unavailable),
        _ = closing.wait_for(|closing| *closing) => Err(DriverError::Unavailable),
    }
}

async fn turn(
    shared: &Weak<Shared>,
    closing: &mut watch::Receiver<bool>,
) -> Result<Arc<Shared>, DriverError> {
    loop {
        let wait = {
            let shared = shared.upgrade().ok_or(DriverError::Unavailable)?;
            let next = shared.state().window.next(Instant::now());
            match next {
                Next::Now => return Ok(shared),
                Next::After(wait) => wait,
                Next::Exhausted { .. } => return Err(DriverError::Unavailable),
            }
        };
        tokio::select! {
            () = sleep(wait) => {}
            _ = closing.wait_for(|closing| *closing) => return Err(DriverError::Unavailable),
        }
    }
}

async fn begin(
    shared: Weak<Shared>,
    mut closing: watch::Receiver<bool>,
    finished: watch::Sender<Option<Result<Arc<Incarnation>, DriverError>>>,
) {
    let clearing = Clearing(Weak::clone(&shared));
    let result = async {
        last_one_collected(&shared, &mut closing).await?;
        let shared = turn(&shared, &mut closing).await?;
        shared.start(&mut closing).await
    }
    .await;
    drop(clearing);
    finished.send_replace(Some(result));
}

fn silent(what: &str) -> StartError {
    StartError::Transient(format!("the driver did not {what} in time"))
}

fn refusal_of(error: DriverError) -> StartError {
    match error {
        DriverError::Unavailable | DriverError::Transient { .. } => {
            StartError::Transient("the driver did not answer".to_owned())
        }
        error => match CpuError::from(error) {
            CpuError::Permanent { reason } | CpuError::PromptTooLong { reason } => {
                StartError::Permanent(reason)
            }
            _ => StartError::Transient("the driver did not answer".to_owned()),
        },
    }
}

async fn three_silences(channel: &Channel) {
    let mut ticks = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    let mut silent = 0;
    while silent < SILENT_HEARTBEATS {
        ticks.tick().await;
        silent = match handshake(channel).await {
            Ok(_) => 0,
            Err(_) => silent + 1,
        };
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn attempt(self: &Arc<Self>) -> Result<Attempt, DriverError> {
        let mut state = self.state();
        if state.stopped {
            return Err(DriverError::Unavailable);
        }
        if let Some(reason) = &state.refused {
            return Err(DriverError::Permanent {
                reason: reason.clone(),
            });
        }
        if let Some(live) = &state.live {
            return Ok(watch::channel(Some(Ok(Arc::clone(live)))).1);
        }
        if let Some(attempt) = &state.attempt
            && attempt.has_changed().is_ok()
        {
            return Ok(attempt.clone());
        }
        let (finished, attempt) = watch::channel(None);
        state.attempt = Some(attempt.clone());
        let task = tokio::spawn(begin(
            Arc::downgrade(self),
            self.closing.subscribe(),
            finished,
        ));
        state.keep(task);
        Ok(attempt)
    }

    async fn ready(self: &Arc<Self>) -> Result<Arc<Incarnation>, DriverError> {
        let mut attempt = self.attempt()?;
        match attempt.wait_for(Option::is_some).await.as_deref() {
            Ok(Some(result)) => result.clone(),
            _ => Err(DriverError::Unavailable),
        }
    }

    async fn start(
        self: &Arc<Self>,
        closing: &mut watch::Receiver<bool>,
    ) -> Result<Arc<Incarnation>, DriverError> {
        let generation = {
            let mut state = self.state();
            if state.stopped {
                return Err(DriverError::Unavailable);
            }
            state.launching = true;
            state.generation += 1;
            state.generation
        };
        match self.launch(generation, closing).await {
            Ok(launched) => self.adopt(launched).await,
            Err(StartError::Permanent(reason)) => {
                self.state().refused = Some(reason.clone());
                Err(DriverError::Permanent { reason })
            }
            Err(StartError::Transient(reason)) => {
                self.state().reason = Some(reason);
                Err(DriverError::Unavailable)
            }
        }
    }

    async fn launch(
        &self,
        generation: u64,
        closing: &mut watch::Receiver<bool>,
    ) -> Result<Launched, StartError> {
        let secrets = (self.plan.secrets)().map_err(StartError::Permanent)?;
        let redactor = Redactor::new(&secrets).with_late(self.plan.late.clone());
        let clean = |error| match error {
            StartError::Permanent(reason) => StartError::Permanent(redactor.text(&reason)),
            StartError::Transient(reason) => StartError::Transient(redactor.text(&reason)),
        };
        let running = timeout(START_DEADLINE, self.starter.start())
            .await
            .unwrap_or_else(|_| Err(silent("start")))
            .map_err(clean)?;
        if let Some(log) = running.log {
            self.follow(log, generation, redactor.clone());
        }
        let (announced, gone) = connect_announced(running.channel);
        let stage = Arc::new(watch::Sender::new(Stage::Alive));
        self.state().last = Some(Arc::clone(&stage));
        let mut watched = Watched {
            stage: Arc::clone(&stage),
            exit: running.exit,
            exited: None,
            gone,
            closed: false,
            guard: Some(running.guard),
        };
        if !secrets.is_empty()
            && let Err(reason) = running.memory
        {
            watched.kill().await;
            return Err(clean(StartError::Permanent(format!(
                "the driver got no secret: {reason}"
            ))));
        }
        let mut opened = tokio::select! {
            biased;
            _ = closing.wait_for(|closing| *closing) => {
                Err(StartError::Transient("the driver was stopped".to_owned()))
            }
            opened = self.open(announced, &secrets) => opened,
            reason = watched.ended() => Err(StartError::Transient(reason)),
        };
        if matches!(opened, Err(StartError::Transient(_)))
            && !*closing.borrow()
            && let Ok(reason) = timeout(EXIT_GRACE, watched.ended()).await
        {
            opened = Err(StartError::Transient(reason));
        }
        let (remote, channel) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                watched.kill().await;
                return Err(clean(error));
            }
        };
        Ok(Launched {
            incarnation: Incarnation {
                generation,
                pid: running.pid,
                fence: running.fence,
                remote,
                channel,
                redactor,
                stage,
            },
            watched,
        })
    }

    async fn open(
        &self,
        connecting: impl Future<Output = Result<Channel, String>>,
        secrets: &Secrets,
    ) -> Result<(Remote, Channel), StartError> {
        let channel = timeout(OPEN_DEADLINE, connecting)
            .await
            .map_err(|_| silent("open its channel"))?
            .map_err(StartError::Transient)?;
        let remote = Remote::open(self.plan.manifest.class, channel.clone())
            .await
            .map_err(refusal_of)?;
        if remote.driver().describe() != self.plan.manifest {
            return Err(StartError::Permanent(
                "the driver describes another manifest than the approved one".to_owned(),
            ));
        }
        timeout(
            CONFIGURE_DEADLINE,
            remote.driver().configure(&self.plan.settings, secrets),
        )
        .await
        .map_err(|_| silent("take its configuration"))?
        .map_err(refusal_of)?;
        Ok((remote, channel))
    }

    fn follow(&self, log: Box<dyn AsyncRead + Send + Unpin>, generation: u64, redactor: Redactor) {
        let node = self.plan.node.clone();
        let is_shown = self.plan.confidentiality == Confidentiality::Public;
        tokio::spawn(async move {
            let mut is_noticed = false;
            redact::lines(log, &redactor, |line| {
                if is_shown {
                    tracing::info!(target: "driver", node, generation, "{line}");
                } else if !mem::replace(&mut is_noticed, true) {
                    tracing::info!(target: "driver", node, generation, "{HIDDEN_LOG}");
                }
            })
            .await;
        });
    }

    async fn adopt(self: &Arc<Self>, launched: Launched) -> Result<Arc<Incarnation>, DriverError> {
        let Launched {
            incarnation,
            watched,
        } = launched;
        let incarnation = Arc::new(incarnation);
        let refused = {
            let mut state = self.state();
            if state.stopped {
                watched
            } else {
                state.reason = None;
                state.live = Some(Arc::clone(&incarnation));
                state.keep(tokio::spawn(monitor(
                    Arc::downgrade(self),
                    Seat {
                        generation: incarnation.generation,
                        channel: incarnation.channel.clone(),
                        redactor: incarnation.redactor.clone(),
                        stage: Arc::clone(&incarnation.stage),
                    },
                    watched,
                    self.closing.subscribe(),
                )));
                return Ok(incarnation);
            }
        };
        refused.kill().await;
        Err(DriverError::Unavailable)
    }

    fn fall(&self, generation: u64, reason: &str) {
        let mut state = self.state();
        if state
            .live
            .as_ref()
            .is_some_and(|live| live.generation == generation)
        {
            if let Some(live) = state.live.take() {
                advance(&live.stage, Stage::Fallen);
            }
            state.reason = Some(reason.to_owned());
        }
    }

    fn explain(&self, generation: u64, reason: Option<String>) {
        let mut state = self.state();
        if state.generation != generation || state.stopped {
            return;
        }
        if reason.is_some() {
            state.reason = reason;
        }
        let reason = state.reason.as_deref().unwrap_or_default();
        tracing::warn!(target: "driver", node = self.plan.node, generation, "{reason}");
    }

    async fn lose(&self, incarnation: &Incarnation) {
        self.fall(incarnation.generation, CHANNEL_CLOSED);
        collected(&incarnation.stage).await;
    }

    fn view(&self) -> ProcessView {
        let state = self.state();
        let exhausted = state.window.exhausted(Instant::now()).is_some();
        let (name, reason) = if state.stopped {
            (DriverState::Stopped, None)
        } else if state.refused.is_some() {
            (DriverState::Degraded, state.refused.clone())
        } else if state.live.is_some() {
            (DriverState::Ready, None)
        } else if state.launching {
            (DriverState::Starting, state.reason.clone())
        } else if exhausted {
            let last = state.reason.as_deref().unwrap_or("no reason");
            let reason = format!("it was started too many times: {last}");
            (DriverState::Degraded, Some(reason))
        } else if state.attempt.is_some() || state.reason.is_some() {
            (DriverState::Waiting, state.reason.clone())
        } else {
            (DriverState::Idle, None)
        };
        ProcessView {
            state: name,
            generation: state.generation,
            pid: state.live.as_ref().and_then(|live| live.pid),
            fence: state.live.as_ref().and_then(|live| live.fence),
            reason,
        }
    }

    async fn probe(&self) -> bool {
        let live = self.state().live.clone();
        match live {
            Some(live) => timeout(PROBE_DEADLINE, live.remote.driver().probe())
                .await
                .unwrap_or(false),
            None => !matches!(
                self.view().state,
                DriverState::Degraded | DriverState::Stopped
            ),
        }
    }

    async fn stop(&self) {
        let mut tasks = self.stopping.lock().await;
        let live = {
            let mut state = self.state();
            state.stopped = true;
            state.live.take()
        };
        if let Some(live) = live {
            let _ = timeout(SHUTDOWN_DEADLINE, live.remote.driver().shutdown()).await;
        }
        self.closing.send_replace(true);
        loop {
            tasks.append(&mut self.state().tasks);
            let Some(task) = tasks.last_mut() else {
                return;
            };
            let _ = task.await;
            tasks.pop();
        }
    }

    async fn generate(
        &self,
        incarnation: &Incarnation,
        request: CpuRequest,
        sender: &mpsc::Sender<Produced>,
    ) -> Result<(), DriverError> {
        let Remote::Core(core) = &incarnation.remote else {
            return Err(DriverError::Unavailable);
        };
        let mut events = core.events(request);
        let mut allowance = Allowance::default();
        loop {
            let event = tokio::select! {
                biased;
                event = timeout(self.plan.limits.silence, events.next()) => {
                    event.map_err(|_| TRANSIENT)?
                }
                () = incarnation.reached(Stage::Fallen) => Some(Err(Failure::Broken)),
            };
            let event = match event {
                None => return Ok(()),
                Some(Ok(event)) => event,
                Some(Err(Failure::Answered(error))) => {
                    return Err(incarnation.redactor.error(error));
                }
                Some(Err(Failure::Broken)) => {
                    self.lose(incarnation).await;
                    return Err(DriverError::Unavailable);
                }
            };
            allowance.admit(&event)?;
            if matches!(&event, CoreEvent::Text(text) if text.is_empty()) {
                continue;
            }
            let finished = matches!(event, CoreEvent::Finish(_));
            if sender.send(Ok(event)).await.is_err() || finished {
                return Ok(());
            }
        }
    }

    fn has_effects(&self, op: &str) -> bool {
        let mut ops = self.plan.manifest.ops.iter().chain(&self.plan.ops);
        let known = ops.find(|spec| spec.name == op);
        known.is_none_or(|spec| spec.effects)
    }

    fn out_of_time(&self, effects: bool) -> DriverError {
        let seconds = self.plan.limits.total.as_secs();
        let doubt = if effects {
            "; it may have taken effect"
        } else {
            ""
        };
        DriverError::Permanent {
            reason: format!("ETIMEDOUT: the driver did not answer in {seconds} s{doubt}"),
        }
    }

    async fn ask<Q: Question>(
        self: &Arc<Self>,
        effects: bool,
        question: Q,
    ) -> Result<Q::Reply, DriverError> {
        let attempts = if effects { 1 } else { 2 };
        let mut left = self.plan.limits.total;
        for _ in 0..attempts {
            let incarnation = self.ready().await?;
            let Remote::Device(device) = &incarnation.remote else {
                return Err(DriverError::Unavailable);
            };
            let asked = Instant::now();
            let outcome = timeout(left, incarnation.watch(question.put(device)))
                .await
                .map_err(|_| self.out_of_time(effects))?;
            if let Outcome::Answered(answer) = outcome {
                return answer;
            }
            left = left.saturating_sub(asked.elapsed());
            self.lose(&incarnation).await;
        }
        if effects {
            return Err(DriverError::Permanent {
                reason: "EINTR: the driver stopped during the call; it may have taken effect"
                    .to_owned(),
            });
        }
        Err(DriverError::Unavailable)
    }

    fn resolves(&self) -> bool {
        let flags = &self.plan.manifest.flags;
        flags.iter().any(|flag| flag == RESOLVE_FLAG)
    }
}

struct Seat {
    generation: u64,
    channel: Channel,
    redactor: Redactor,
    stage: Arc<watch::Sender<Stage>>,
}

async fn monitor(
    shared: Weak<Shared>,
    seat: Seat,
    mut watched: Watched,
    mut closing: watch::Receiver<bool>,
) {
    let mut stage = seat.stage.subscribe();
    let reason = tokio::select! {
        () = watched.broken() => Some(CHANNEL_CLOSED.to_owned()),
        () = three_silences(&seat.channel) => {
            Some(format!("the driver missed {SILENT_HEARTBEATS} heartbeats"))
        }
        _ = stage.wait_for(|stage| *stage != Stage::Alive) => Some(CHANNEL_CLOSED.to_owned()),
        _ = closing.wait_for(|closing| *closing) => None,
    };
    if let Some(reason) = reason {
        if let Some(shared) = shared.upgrade() {
            shared.fall(seat.generation, &reason);
        }
        let words = watched.last_words().await;
        if let Some(shared) = shared.upgrade() {
            shared.explain(
                seat.generation,
                words.map(|words| seat.redactor.text(&words)),
            );
        }
    }
    watched.kill().await;
}

impl Supervisor {
    pub fn new(plan: Supervised, starter: Arc<dyn Starter>) -> Arc<Supervisor> {
        Arc::new(Supervisor {
            shared: Arc::new(Shared {
                plan,
                starter,
                state: Mutex::default(),
                closing: watch::Sender::new(false),
                stopping: tokio::sync::Mutex::default(),
            }),
        })
    }

    pub fn core(&self) -> Arc<dyn CoreDriver> {
        Arc::new(Link(Arc::clone(&self.shared)))
    }

    pub fn device(&self) -> Arc<dyn DeviceDriver> {
        Arc::new(Link(Arc::clone(&self.shared)))
    }

    pub fn view(&self) -> ProcessView {
        self.shared.view()
    }

    pub async fn start(&self) -> Result<(), DriverError> {
        self.shared.ready().await.map(drop)
    }

    pub async fn stop(&self) {
        self.shared.stop().await;
    }
}

struct Link(Arc<Shared>);

impl Driver for Link {
    fn describe(&self) -> Manifest {
        let mut manifest = self.0.plan.manifest.clone();
        manifest.ops.extend(self.0.plan.ops.iter().cloned());
        manifest
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        Box::pin(self.0.probe())
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.0.stop())
    }
}

impl CoreDriver for Link {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        let shared = Arc::clone(&self.0);
        produce(move |sender| async move {
            let incarnation = shared.ready().await?;
            let generation = shared.generate(&incarnation, request, &sender);
            timeout(shared.plan.limits.total, generation)
                .await
                .unwrap_or(Err(TRANSIENT))
        })
    }
}

impl DeviceDriver for Link {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            let effects = self.0.has_effects(&call.op);
            let answer = self.0.ask(effects, Call(call)).await;
            answer.map(|text| self.0.plan.late.cover(text))
        })
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        Box::pin(async move {
            let effects = self.0.has_effects(&call.op);
            self.0.ask(effects, Look(call)).await
        })
    }

    fn ready(&self) -> BoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async {
            if self.0.resolves() {
                self.0.ready().await?;
            }
            Ok(())
        })
    }

    fn resolve<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        if !self.0.resolves() {
            return Box::pin(async move { Ok(lexical_path(arguments)) });
        }
        Box::pin(self.0.ask(false, Resolve(op, arguments)))
    }
}
