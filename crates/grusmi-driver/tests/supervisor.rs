#[path = "../../grusmi-egress/tests/support/mod.rs"]
mod egress;
mod support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egress::Capture;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::registry::DriverState;
use grusmi_abi::{Confidentiality, Finish, ToolCall};
use grusmi_driver::redact::Late;
use grusmi_driver::{
    Limits, Running, StartError, Starter, Supervised, Supervisor, contract, serve_core,
    serve_device,
};
use grusmi_hal::{
    BoxFuture, CoreDriver, CoreEvent, CoreStream, DeviceCall, DeviceDriver, Driver, DriverError,
    TEXT_LIMIT, TEXT_PIECE, core_manifest,
};
use serde_json::json;
use support::{FakeCore, request};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::sync::{Notify, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep, timeout};
use tokio_stream::StreamExt;

const PATIENCE: Duration = Duration::from_secs(5);
const SECRET: &str = "hunter2-credential";

enum Birth {
    Core(Arc<dyn CoreDriver>),
    Readable(Arc<dyn CoreDriver>),
    Device(Arc<dyn DeviceDriver>),
    Fails(StartError),
    Dies(&'static str),
}

struct Life {
    frozen: Arc<Notify>,
    corrupted: Arc<Notify>,
    death: Option<oneshot::Sender<String>>,
    log: UnixStream,
    tasks: Vec<JoinHandle<()>>,
}

struct Guard {
    killed: Arc<AtomicU64>,
    tasks: Vec<tokio::task::AbortHandle>,
    signal: Option<oneshot::Sender<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.killed.fetch_add(1, Ordering::SeqCst);
        self.tasks.iter().for_each(|task| task.abort());
        let _ = self.signal.take().unwrap().send(());
    }
}

struct Alive(Arc<AtomicU64>);

impl Alive {
    fn new(count: &Arc<AtomicU64>) -> Alive {
        count.fetch_add(1, Ordering::SeqCst);
        Alive(Arc::clone(count))
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn end_of(
    alive: Alive,
    died: oneshot::Receiver<String>,
    killed: oneshot::Receiver<()>,
    agony: Duration,
) -> String {
    let reason = tokio::select! {
        Ok(reason) = died => reason,
        _ = killed => {
            sleep(agony).await;
            "signal: 9 (SIGKILL)".to_owned()
        }
    };
    drop(alive);
    reason
}

struct Nursery {
    birth: Box<dyn Fn(u64) -> Birth + Send + Sync>,
    started: AtomicU64,
    killed: Arc<AtomicU64>,
    alive: Arc<AtomicU64>,
    most_alive: AtomicU64,
    agony: Mutex<Duration>,
    lives: Mutex<Vec<Life>>,
}

impl Nursery {
    fn new(birth: impl Fn(u64) -> Birth + Send + Sync + 'static) -> Arc<Nursery> {
        Arc::new(Nursery {
            birth: Box::new(birth),
            started: AtomicU64::new(0),
            killed: Arc::default(),
            alive: Arc::default(),
            most_alive: AtomicU64::new(0),
            agony: Mutex::new(Duration::from_millis(20)),
            lives: Mutex::default(),
        })
    }

    fn started(&self) -> u64 {
        self.started.load(Ordering::SeqCst)
    }

    fn killed(&self) -> u64 {
        self.killed.load(Ordering::SeqCst)
    }

    fn alive(&self) -> u64 {
        self.alive.load(Ordering::SeqCst)
    }

    fn die_slowly(&self) {
        *self.agony.lock().unwrap() = Duration::from_millis(800);
    }

    fn most_alive(&self) -> u64 {
        self.most_alive.load(Ordering::SeqCst)
    }

    fn freeze(&self) {
        self.lives
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .frozen
            .notify_one();
    }

    fn corrupt_the_channel(&self) {
        let lives = self.lives.lock().unwrap();
        lives.last().unwrap().corrupted.notify_one();
    }

    fn die(&self, reason: &str) {
        let mut lives = self.lives.lock().unwrap();
        let life = lives.last_mut().unwrap();
        life.tasks.iter().for_each(JoinHandle::abort);
        let _ = life.death.take().unwrap().send(reason.to_owned());
    }

    fn end_without_closing(&self, reason: &str) {
        let mut lives = self.lives.lock().unwrap();
        let life = lives.last_mut().unwrap();
        let _ = life.death.take().unwrap().send(reason.to_owned());
    }

    fn close_the_channel(&self) {
        let lives = self.lives.lock().unwrap();
        lives
            .last()
            .unwrap()
            .tasks
            .iter()
            .for_each(JoinHandle::abort);
    }

    async fn print(&self, text: &str) {
        let mut log = {
            let lives = self.lives.lock().unwrap();
            let (log, _) = (&lives.last().unwrap().log, ());
            UnixStream::from_std(clone_of(log)).unwrap()
        };
        log.write_all(text.as_bytes()).await.unwrap();
    }
}

fn clone_of(stream: &UnixStream) -> std::os::unix::net::UnixStream {
    use std::os::fd::AsFd;
    stream.as_fd().try_clone_to_owned().unwrap().into()
}

impl Starter for Nursery {
    fn start(&self) -> BoxFuture<'_, Result<Running, StartError>> {
        Box::pin(async move {
            sleep(Duration::from_millis(10)).await;
            let index = self.started.fetch_add(1, Ordering::SeqCst) + 1;
            let (mut inner, mut outer) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
            let birth = (self.birth)(index);
            let memory = match birth {
                Birth::Readable(_) => Err("its memory can be read".to_owned()),
                _ => Ok(()),
            };
            let served = match birth {
                Birth::Core(core) | Birth::Readable(core) => tokio::spawn(async move {
                    let _ = serve_core(core, inner.1).await;
                }),
                Birth::Device(device) => tokio::spawn(async move {
                    let _ = serve_device(device, inner.1).await;
                }),
                Birth::Fails(error) => return Err(error),
                Birth::Dies(reason) => {
                    drop(inner.1);
                    let (channel, _) = UnixStream::pair().unwrap();
                    return Ok(Running {
                        channel,
                        log: None,
                        pid: None,
                        fence: None,
                        memory: Ok(()),
                        exit: Box::pin(async { reason.to_owned() }),
                        guard: Box::new(()),
                    });
                }
            };
            let frozen = Arc::new(Notify::new());
            let freezing = Arc::clone(&frozen);
            let corrupted = Arc::new(Notify::new());
            let corrupting = Arc::clone(&corrupted);
            let relay = tokio::spawn(async move {
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut inner.0, &mut outer.1) => return,
                    () = freezing.notified() => {}
                    () = corrupting.notified() => {
                        let garbage = [0xff; 64];
                        outer.1.write_all(&garbage).await.unwrap();
                    }
                }
                std::future::pending::<()>().await;
            });
            let (death, died) = oneshot::channel();
            let (signal, signalled) = oneshot::channel();
            let (log, driver_log) = UnixStream::pair().unwrap();
            let tasks = vec![served, relay];
            let guard = Guard {
                killed: Arc::clone(&self.killed),
                tasks: tasks.iter().map(JoinHandle::abort_handle).collect(),
                signal: Some(signal),
            };
            self.lives.lock().unwrap().push(Life {
                frozen,
                corrupted,
                death: Some(death),
                log: driver_log,
                tasks,
            });
            let alive = Alive::new(&self.alive);
            self.most_alive.fetch_max(self.alive(), Ordering::SeqCst);
            Ok(Running {
                channel: outer.0,
                log: Some(Box::new(log)),
                pid: Some(4_000 + u32::try_from(index).unwrap()),
                fence: None,
                memory,
                exit: Box::pin(end_of(alive, died, signalled, *self.agony.lock().unwrap())),
                guard: Box::new(guard),
            })
        })
    }
}

async fn skip(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

async fn hurrying<T>(future: impl Future<Output = T>) -> T {
    tokio::pin!(future);
    loop {
        match timeout(Duration::from_millis(5), &mut future).await {
            Ok(done) => return done,
            Err(_) => skip(Duration::from_millis(500)).await,
        }
    }
}

async fn pass(seconds: u64) {
    hurrying(sleep(Duration::from_secs(seconds))).await;
}

fn near(start: Instant, seconds: u64) -> bool {
    (seconds..seconds + 3).contains(&start.elapsed().as_secs())
}

fn plan(manifest: Manifest) -> Supervised {
    Supervised {
        node: "cloud".to_owned(),
        manifest,
        ops: Vec::new(),
        settings: BTreeMap::from([("model".to_owned(), "m".to_owned())]),
        secrets: Arc::new(|| {
            Ok(BTreeMap::from([(
                "provider".to_owned(),
                SECRET.as_bytes().to_vec(),
            )]))
        }),
        late: Late::default(),
        limits: limits(120, 1_800),
        confidentiality: Confidentiality::Public,
    }
}

fn limits(silence: u64, total: u64) -> Limits {
    Limits {
        silence: Duration::from_secs(silence),
        total: Duration::from_secs(total),
    }
}

fn cores(core: impl Fn(u64) -> Arc<dyn CoreDriver> + Send + Sync + 'static) -> Arc<Nursery> {
    Nursery::new(move |index| Birth::Core(core(index)))
}

struct Talker {
    words: Vec<String>,
    hang: bool,
    healthy: bool,
    error: Option<DriverError>,
    refusal: Option<DriverError>,
    shut_down: Arc<AtomicU64>,
    configuring: Duration,
    pace: Duration,
}

impl Talker {
    fn saying(words: &[&str]) -> Talker {
        Talker {
            words: words.iter().map(|word| (*word).to_owned()).collect(),
            hang: false,
            healthy: true,
            error: None,
            refusal: None,
            shut_down: Arc::default(),
            configuring: Duration::ZERO,
            pace: Duration::ZERO,
        }
    }
}

impl Driver for Talker {
    fn describe(&self) -> Manifest {
        core_manifest("talker")
    }

    fn configure<'a>(
        &'a self,
        settings: &'a BTreeMap<String, String>,
        secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        assert_eq!(settings["model"], "m");
        assert_eq!(secrets["provider"], SECRET.as_bytes());
        Box::pin(async {
            sleep(self.configuring).await;
            self.refusal.clone().map_or(Ok(()), Err)
        })
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { self.healthy })
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        self.shut_down.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }
}

impl CoreDriver for Talker {
    fn generate(&self, _request: grusmi_abi::CpuRequest) -> CoreStream {
        let words = self.words.clone().into_iter();
        let mut events: Vec<Result<CoreEvent, DriverError>> =
            words.map(|word| Ok(CoreEvent::Text(word))).collect();
        if let Some(error) = &self.error {
            events.push(Err(error.clone()));
        } else if !self.hang {
            events.push(Ok(CoreEvent::Usage(Default::default())));
            events.push(Ok(CoreEvent::Finish(Finish::Stop)));
        }
        let pace = self.pace;
        let events = tokio_stream::iter(events).then(move |event| async move {
            sleep(pace).await;
            event
        });
        if self.hang {
            Box::pin(events.chain(tokio_stream::pending()))
        } else {
            Box::pin(events)
        }
    }
}

fn talkers(talker: impl Fn(u64) -> Talker + Send + Sync + 'static) -> Arc<Nursery> {
    cores(move |index| Arc::new(talker(index)))
}

fn supervise(nursery: &Arc<Nursery>) -> Arc<Supervisor> {
    Supervisor::new(plan(core_manifest("talker")), nursery.clone())
}

async fn generate(core: &Arc<dyn CoreDriver>) -> Result<String, DriverError> {
    let mut stream = core.generate(request());
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        if let CoreEvent::Text(word) = event? {
            text.push_str(&word);
        }
    }
    Ok(text)
}

#[tokio::test]
async fn nothing_starts_until_the_first_call() {
    let nursery = talkers(|_| Talker::saying(&["hello"]));
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    assert_eq!(core.describe(), core_manifest("talker"));
    assert!(core.probe().await);
    sleep(Duration::from_millis(50)).await;
    assert_eq!(nursery.started(), 0);
    let view = supervisor.view();
    assert_eq!(
        (view.state, view.generation, view.pid),
        (DriverState::Idle, 0, None)
    );
    assert_eq!(generate(&core).await, Ok("hello".to_owned()));
    assert_eq!(generate(&core).await, Ok("hello".to_owned()));
    assert_eq!(nursery.started(), 1);
    let view = supervisor.view();
    assert_eq!(
        (view.state, view.generation, view.pid, view.reason),
        (DriverState::Ready, 1, Some(4_001), None)
    );
}

#[tokio::test]
async fn calls_during_a_start_share_it() {
    let nursery = talkers(|_| Talker::saying(&["hello"]));
    let supervisor = supervise(&nursery);
    let mut calls = JoinSet::new();
    for _ in 0..10 {
        let core = supervisor.core();
        calls.spawn(async move { generate(&core).await });
    }
    sleep(Duration::from_millis(5)).await;
    assert_eq!(supervisor.view().state, DriverState::Starting);
    while let Some(answer) = calls.join_next().await {
        assert_eq!(answer.unwrap(), Ok("hello".to_owned()));
    }
    assert_eq!(nursery.started(), 1);
}

#[tokio::test]
async fn a_start_goes_on_when_the_first_caller_leaves() {
    let nursery = talkers(|_| Talker::saying(&["hello"]));
    let supervisor = supervise(&nursery);
    let first = supervisor.core().generate(request());
    sleep(Duration::from_millis(5)).await;
    drop(first);
    assert_eq!(generate(&supervisor.core()).await, Ok("hello".to_owned()));
    assert_eq!(nursery.started(), 1);
}

#[tokio::test]
async fn a_death_in_the_middle_of_a_generation_is_unavailable_and_the_next_one_uses_generation_two()
{
    let nursery = talkers(|index| Talker {
        hang: index == 1,
        ..Talker::saying(&[if index == 1 { "old" } else { "new" }])
    });
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    let mut stream = core.generate(request());
    let first = timeout(PATIENCE, stream.next()).await.unwrap();
    assert_eq!(first, Some(Ok(CoreEvent::Text("old".to_owned()))));
    nursery.die("signal: 9 (SIGKILL)");
    let ended = timeout(PATIENCE, stream.next()).await.unwrap();
    assert_eq!(ended, Some(Err(DriverError::Unavailable)));
    let view = supervisor.view();
    assert_eq!(view.state, DriverState::Waiting);
    assert_eq!(
        view.reason.as_deref(),
        Some("the driver ended: signal: 9 (SIGKILL)")
    );
    assert!(core.probe().await);
    assert_eq!(generate(&core).await, Ok("new".to_owned()));
    assert_eq!(supervisor.view().generation, 2);
    assert_eq!(nursery.killed(), 1);
}

type Break = fn(&Nursery);
const BREAKS: [Break; 2] = [Nursery::close_the_channel, Nursery::corrupt_the_channel];

#[tokio::test]
async fn a_broken_channel_is_a_death_even_if_the_process_stays() {
    for break_it in BREAKS {
        let nursery = talkers(|index| Talker {
            hang: index == 1,
            ..Talker::saying(&["word"])
        });
        let supervisor = supervise(&nursery);
        let core = supervisor.core();
        let mut stream = core.generate(request());
        timeout(PATIENCE, stream.next()).await.unwrap();
        break_it(&nursery);
        let ended = timeout(PATIENCE, stream.next()).await.unwrap();
        assert_eq!(ended, Some(Err(DriverError::Unavailable)));
        let view = supervisor.view();
        assert_eq!((view.state, view.pid), (DriverState::Waiting, None));
        assert_eq!(
            view.reason.as_deref(),
            Some("the driver closed its channel")
        );
        assert_eq!(generate(&core).await, Ok("word".to_owned()));
        assert_eq!(supervisor.view().generation, 2);
        until(|| nursery.alive() == 1).await;
    }
}

#[tokio::test]
async fn a_dead_generation_is_retired_as_soon_as_its_channel_breaks() {
    for break_it in BREAKS {
        let (nursery, calls) = tools(0, Ok("changed".to_owned()));
        let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
        let device = supervisor.device();
        device.call(&call("t.change")).await.unwrap();
        break_it(&nursery);
        let broken = Instant::now();
        until(|| supervisor.view().state != DriverState::Ready).await;
        assert!(broken.elapsed() < Duration::from_millis(100));
        let answer = device.call(&call("t.change")).await;
        assert_eq!(answer, Ok("changed".to_owned()));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(supervisor.view().generation, 2);
    }
}

#[tokio::test]
async fn a_caller_only_knows_of_a_death_when_the_process_is_gone() {
    for break_it in BREAKS {
        let (nursery, calls) = tools(1, Ok("changed".to_owned()));
        let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
        let device = supervisor.device();
        let watched = Arc::clone(&nursery);
        let asked = tokio::spawn(async move {
            let answer = device.call(&call("t.change")).await;
            (answer, watched.alive())
        });
        until(|| calls.load(Ordering::SeqCst) == 1).await;
        break_it(&nursery);
        let (answer, alive) = timeout(PATIENCE, asked).await.unwrap().unwrap();
        assert!(answer.is_err(), "{answer:?}");
        assert_eq!(alive, 0, "the caller was told while the process lives");

        let nursery = talkers(|_| Talker {
            hang: true,
            ..Talker::saying(&["word"])
        });
        let supervisor = supervise(&nursery);
        let mut stream = supervisor.core().generate(request());
        timeout(PATIENCE, stream.next()).await.unwrap();
        break_it(&nursery);
        let ended = timeout(PATIENCE, stream.next()).await.unwrap();
        assert_eq!(ended, Some(Err(DriverError::Unavailable)));
        assert_eq!(nursery.alive(), 0, "the turn ended while the process lives");
    }
}

#[tokio::test]
async fn a_generation_never_starts_while_the_last_one_lives() {
    for break_it in BREAKS {
        let (nursery, calls) = tools(1, Ok("seen".to_owned()));
        nursery.die_slowly();
        let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
        let device = supervisor.device();
        let cut = tokio::spawn(async move { device.call(&call("t.look")).await });
        until(|| calls.load(Ordering::SeqCst) == 1).await;
        break_it(&nursery);
        until(|| supervisor.view().state != DriverState::Ready).await;
        let late = supervisor.device().call(&call("t.change")).await;
        assert_eq!(late, Ok("seen".to_owned()));
        assert_eq!(cut.await.unwrap(), Ok("seen".to_owned()));
        assert_eq!((nursery.started(), nursery.most_alive()), (2, 1));
    }
}

#[tokio::test]
async fn an_ended_process_is_a_death_even_if_its_channel_stays_open() {
    let nursery = talkers(|_| Talker {
        hang: true,
        ..Talker::saying(&["word"])
    });
    let supervisor = supervise(&nursery);
    let mut stream = supervisor.core().generate(request());
    timeout(PATIENCE, stream.next()).await.unwrap();
    nursery.end_without_closing("exit status: 0");
    let ended = timeout(PATIENCE, stream.next()).await.unwrap();
    assert_eq!(ended, Some(Err(DriverError::Unavailable)));
    until(|| nursery.killed() == 1).await;
}

struct Flood {
    event: CoreEvent,
    times: usize,
    given: Arc<AtomicU64>,
}

impl Driver for Flood {
    fn describe(&self) -> Manifest {
        core_manifest("talker")
    }
}

impl CoreDriver for Flood {
    fn generate(&self, _request: grusmi_abi::CpuRequest) -> CoreStream {
        let given = Arc::clone(&self.given);
        let event = self.event.clone();
        let events = std::iter::repeat_with(move || {
            given.fetch_add(1, Ordering::SeqCst);
            Ok(event.clone())
        });
        Box::pin(tokio_stream::iter(events.take(self.times)))
    }
}

fn flooding(event: CoreEvent, times: usize) -> (Arc<Nursery>, Arc<AtomicU64>) {
    let given = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&given);
    let nursery = cores(move |_| {
        Arc::new(Flood {
            event: event.clone(),
            times,
            given: Arc::clone(&counted),
        })
    });
    (nursery, given)
}

fn tool_call(arguments: serde_json::Value) -> CoreEvent {
    CoreEvent::ToolCall(ToolCall {
        id: "c".to_owned(),
        name: "fs.read".to_owned(),
        arguments,
    })
}

async fn received(core: &Arc<dyn CoreDriver>) -> (usize, Option<DriverError>) {
    let mut stream = core.generate(request());
    let mut count = 0;
    while let Some(event) = stream.next().await {
        match event {
            Ok(_) => count += 1,
            Err(error) => return (count, Some(error)),
        }
    }
    (count, None)
}

#[tokio::test]
async fn a_driver_that_never_stops_talking_only_fails_its_own_call() {
    let mebibyte = "x".repeat(1024 * 1024);
    let small_objects = serde_json::Value::Array(vec![json!({ "": 0 }); 7_000]);
    let table = [
        (
            CoreEvent::Text(mebibyte.clone()),
            24,
            TEXT_LIMIT / TEXT_PIECE,
        ),
        (tool_call(json!({ "content": mebibyte })), 8, 3),
        (tool_call(json!({})), 300, 256),
        (tool_call(small_objects), 2, 0),
    ];
    for (event, times, most) in table {
        let (nursery, _given) = flooding(event, times);
        let supervisor = supervise(&nursery);
        let (count, error) = received(&supervisor.core()).await;
        let Some(DriverError::Permanent { reason }) = error else {
            panic!("{most}: {count} events and {error:?}");
        };
        assert!(reason.starts_with("EMSGSIZE: "), "{reason}");
        assert_eq!(count, most, "{reason}");
        assert_eq!(supervisor.view().state, DriverState::Ready);
        assert_eq!((nursery.started(), nursery.killed()), (1, 0));
    }
}

#[tokio::test]
async fn nothing_is_read_after_the_finish() {
    let (nursery, given) = flooding(CoreEvent::Finish(Finish::Stop), 1_000_000);
    let supervisor = supervise(&nursery);
    assert_eq!(received(&supervisor.core()).await, (1, None));
    sleep(Duration::from_millis(100)).await;
    let before = given.load(Ordering::SeqCst);
    sleep(Duration::from_millis(50)).await;
    assert_eq!(given.load(Ordering::SeqCst), before);
    assert!(before < 1_000_000, "{before}");
}

struct Tool {
    hang: bool,
    answer: Result<String, DriverError>,
    calls: Arc<AtomicU64>,
    flags: Vec<String>,
}

fn tool_manifest(flags: &[String]) -> Manifest {
    let op = |name: &str, effects| OpSpec {
        name: name.to_owned(),
        description: String::new(),
        parameters: json!({ "type": "object" }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects,
        class: if effects {
            OpClass::Change
        } else {
            OpClass::Observe
        },
        mode: None,
        destinations: Vec::new(),
        phrases: Vec::new(),
        returns: None,
    };
    Manifest {
        driver: "tool".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: flags.to_vec(),
        ops: vec![op("t.look", false), op("t.change", true)],
    }
}

impl Driver for Tool {
    fn describe(&self) -> Manifest {
        tool_manifest(&self.flags)
    }
}

impl DeviceDriver for Tool {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            if !call.op.starts_with("t.") {
                return Err(DriverError::UnknownOperation {
                    op: call.op.clone(),
                });
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.hang {
                std::future::pending::<()>().await;
            }
            self.answer.clone()
        })
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        Box::pin(async move { self.call(call).await.map(String::into_bytes) })
    }
}

fn call(op: &str) -> DeviceCall {
    DeviceCall {
        op: op.to_owned(),
        arguments: json!({}),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    }
}

fn tools(hangs: u64, answer: Result<String, DriverError>) -> (Arc<Nursery>, Arc<AtomicU64>) {
    let calls = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&calls);
    let nursery = Nursery::new(move |index| {
        Birth::Device(Arc::new(Tool {
            hang: index <= hangs,
            answer: answer.clone(),
            calls: Arc::clone(&counted),
            flags: Vec::new(),
        }))
    });
    (nursery, calls)
}

async fn until(condition: impl Fn() -> bool) {
    let met = async {
        while !condition() {
            sleep(Duration::from_millis(1)).await;
        }
    };
    timeout(PATIENCE, met).await.unwrap();
}

#[tokio::test]
async fn a_pure_call_is_retried_once() {
    let (nursery, calls) = tools(1, Ok("seen".to_owned()));
    let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
    let device = supervisor.device();
    let asked = tokio::spawn(async move { device.call(&call("t.look")).await });
    until(|| calls.load(Ordering::SeqCst) == 1).await;
    nursery.die("exit status: 1");
    let answer = timeout(PATIENCE, asked).await.unwrap().unwrap();
    assert_eq!(answer, Ok("seen".to_owned()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let (nursery, calls) = tools(2, Ok("seen".to_owned()));
    let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
    let device = supervisor.device();
    let asked = tokio::spawn(async move { device.call(&call("t.look")).await });
    for count in 1..=2 {
        until(|| calls.load(Ordering::SeqCst) == count).await;
        nursery.die("exit status: 1");
    }
    let answer = timeout(PATIENCE, asked).await.unwrap().unwrap();
    assert_eq!(answer, Err(DriverError::Unavailable));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_image_is_asked_for_again_when_the_driver_dies() {
    let (nursery, calls) = tools(1, Ok("pixels".to_owned()));
    let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
    let device = supervisor.device();
    let asked = tokio::spawn(async move { device.look(&call("t.look")).await });
    until(|| calls.load(Ordering::SeqCst) == 1).await;
    nursery.die("exit status: 1");
    let answer = timeout(PATIENCE, asked).await.unwrap().unwrap();
    assert_eq!(answer, Ok(b"pixels".to_vec()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_call_with_effects_is_never_repeated() {
    for op in ["t.change", "t.undeclared"] {
        let (nursery, calls) = tools(1, Ok("changed".to_owned()));
        let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
        let device = supervisor.device();
        let asked = tokio::spawn(async move { device.call(&call(op)).await });
        until(|| calls.load(Ordering::SeqCst) == 1).await;
        nursery.die("exit status: 1");
        let answer = timeout(PATIENCE, asked).await.unwrap().unwrap();
        assert_eq!(
            answer,
            Err(DriverError::Permanent {
                reason: "EINTR: the driver stopped during the call; it may have taken effect"
                    .to_owned()
            }),
            "{op}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let answer = supervisor.device().call(&call("t.change")).await;
        assert_eq!(answer, Ok("changed".to_owned()));
    }
}

#[tokio::test]
async fn a_call_cut_by_a_broken_channel_is_a_death_too() {
    for break_it in BREAKS {
        for (op, expected) in [("t.look", Some("done")), ("t.change", None)] {
            let (nursery, calls) = tools(1, Ok("done".to_owned()));
            let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
            let device = supervisor.device();
            let asked = tokio::spawn(async move { device.call(&call(op)).await });
            until(|| calls.load(Ordering::SeqCst) == 1).await;
            break_it(&nursery);
            let answer = timeout(PATIENCE, asked).await.unwrap().unwrap();
            match expected {
                Some(text) => assert_eq!(answer, Ok(text.to_owned())),
                None => assert!(
                    matches!(&answer, Err(DriverError::Permanent { reason }) if reason.starts_with("EINTR")),
                    "{answer:?}"
                ),
            }
        }
    }
}

#[tokio::test]
async fn an_error_of_a_living_driver_is_not_a_death() {
    let (nursery, calls) = tools(0, Err(DriverError::Unavailable));
    let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
    for op in ["t.look", "t.change"] {
        let answer = supervisor.device().call(&call(op)).await;
        assert_eq!(answer, Err(DriverError::Unavailable));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(nursery.started(), 1);
}

#[tokio::test]
async fn a_device_call_ends_at_the_deadline() {
    let (nursery, _calls) = tools(9, Ok(String::new()));
    let mut plan = plan(tool_manifest(&[]));
    plan.limits = limits(7, 120);
    let supervisor = Supervisor::new(plan, nursery);
    for (op, ending) in [
        ("t.look", "did not answer in 120 s"),
        (
            "t.change",
            "did not answer in 120 s; it may have taken effect",
        ),
    ] {
        let start = Instant::now();
        let answer = hurrying(supervisor.device().call(&call(op))).await;
        let Err(DriverError::Permanent { reason }) = answer else {
            panic!("{op}: {answer:?}");
        };
        assert!(reason.starts_with("ETIMEDOUT: "), "{reason}");
        assert!(reason.ends_with(ending), "{reason}");
        assert!(near(start, 120), "{:?}", start.elapsed());
    }
}

#[tokio::test]
async fn a_generation_ends_when_the_driver_goes_silent_and_not_before() {
    let nursery = talkers(|_| Talker {
        hang: true,
        pace: Duration::from_secs(5),
        ..Talker::saying(&["one", "", "", "two"])
    });
    let mut plan = plan(core_manifest("talker"));
    plan.limits = limits(7, 600);
    let supervisor = Supervisor::new(plan, nursery.clone());
    let start = Instant::now();
    let (given, error) = hurrying(received(&supervisor.core())).await;
    assert_eq!(given, 2);
    assert_eq!(error, Some(DriverError::Transient { retry_after: None }));
    assert!(near(start, 27), "{:?}", start.elapsed());
    assert_eq!(supervisor.view().state, DriverState::Ready);
}

#[tokio::test]
async fn a_generation_that_never_goes_silent_ends_at_the_total_limit() {
    let nursery = talkers(|_| Talker {
        pace: Duration::from_secs(5),
        ..Talker::saying(&["word"; 40])
    });
    let mut plan = plan(core_manifest("talker"));
    plan.limits = limits(60, 27);
    let supervisor = Supervisor::new(plan, nursery.clone());
    let start = Instant::now();
    let answer = hurrying(generate(&supervisor.core())).await;
    assert_eq!(answer, Err(DriverError::Transient { retry_after: None }));
    assert!(near(start, 27), "{:?}", start.elapsed());
    assert_eq!(supervisor.view().state, DriverState::Ready);
}

#[tokio::test]
async fn the_start_does_not_count_against_the_time_of_a_call() {
    let nursery = talkers(|_| Talker {
        configuring: Duration::from_secs(8),
        ..Talker::saying(&["hello"])
    });
    let mut brief = plan(core_manifest("talker"));
    brief.limits = limits(3, 3);
    let supervisor = Supervisor::new(brief, nursery.clone());
    let answer = hurrying(generate(&supervisor.core())).await;
    assert_eq!(answer, Ok("hello".to_owned()));

    let nursery = Nursery::new(|index| {
        if index < 5 {
            return Birth::Dies("exit status: 1");
        }
        Birth::Device(Arc::new(Tool {
            hang: false,
            answer: Ok("seen".to_owned()),
            calls: Arc::default(),
            flags: Vec::new(),
        }))
    });
    let mut brief = plan(tool_manifest(&[]));
    brief.limits = limits(1, 1);
    let supervisor = Supervisor::new(brief, nursery.clone());
    let device = supervisor.device();
    for _ in 1..5 {
        let answer = hurrying(device.call(&call("t.look"))).await;
        assert_eq!(answer, Err(DriverError::Unavailable));
    }
    let answer = hurrying(device.call(&call("t.look"))).await;
    assert_eq!(answer, Ok("seen".to_owned()));
}

struct Stuck;

impl Starter for Stuck {
    fn start(&self) -> BoxFuture<'_, Result<Running, StartError>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_start_that_never_answers_has_its_own_limit() {
    let supervisor = Supervisor::new(plan(core_manifest("talker")), Arc::new(Stuck));
    let start = Instant::now();
    let answer = hurrying(generate(&supervisor.core())).await;
    assert_eq!(answer, Err(DriverError::Unavailable));
    assert!(near(start, 20), "{:?}", start.elapsed());
    let reason = supervisor.view().reason;
    assert_eq!(reason.as_deref(), Some("the driver did not start in time"));
}

#[tokio::test]
async fn the_sixth_start_in_the_window_degrades() {
    let nursery = Nursery::new(|index| match index {
        1..=5 => Birth::Dies("exit status: 101"),
        _ => Birth::Core(Arc::new(Talker::saying(&["back"]))),
    });
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    let start = Instant::now();
    for attempt in 1..=5 {
        let answer = hurrying(generate(&core)).await;
        assert_eq!(answer, Err(DriverError::Unavailable));
        assert_eq!(nursery.started(), attempt);
        let expected = if attempt < 5 {
            DriverState::Waiting
        } else {
            DriverState::Degraded
        };
        assert_eq!(supervisor.view().state, expected, "{attempt}");
    }
    let waited = start.elapsed();
    let backoff = Duration::from_millis(500 + 1_000 + 2_000 + 4_000);
    assert!(
        waited >= backoff && waited < backoff + PATIENCE,
        "{waited:?}"
    );
    let reason = supervisor.view().reason.unwrap();
    assert!(reason.contains("too many times"), "{reason}");
    assert!(reason.contains("exit status: 101"), "{reason}");
    assert!(!core.probe().await);
    let asked = Instant::now();
    assert_eq!(generate(&core).await, Err(DriverError::Unavailable));
    assert!(asked.elapsed() < Duration::from_millis(100));
    assert_eq!(nursery.started(), 5);

    skip(Duration::from_secs(10 * 60 + 1) - waited).await;
    assert!(core.probe().await);
    assert_eq!(generate(&core).await, Ok("back".to_owned()));
    assert_eq!(supervisor.view().state, DriverState::Ready);
}

#[tokio::test]
async fn a_permanent_failure_is_not_retried() {
    let refused = |reason: &str| Talker {
        refusal: Some(DriverError::Permanent {
            reason: reason.to_owned(),
        }),
        ..Talker::saying(&[])
    };
    let good = plan(core_manifest("talker"));
    let mut stranger = good.clone();
    stranger.manifest.version = 2;
    let mut poor = good.clone();
    poor.secrets = Arc::new(|| Err("secret `provider` is not available".to_owned()));
    let cases = [
        (
            stranger,
            talkers(|_| Talker::saying(&[])),
            "the driver describes another manifest than the approved one",
            1,
        ),
        (
            good.clone(),
            talkers(move |_| refused("the setting `model` is wrong")),
            "the setting `model` is wrong",
            1,
        ),
        (
            poor,
            talkers(|_| Talker::saying(&[])),
            "secret `provider` is not available",
            0,
        ),
        (
            good,
            Nursery::new(|_| Birth::Fails(StartError::Permanent("no filesystem layer".to_owned()))),
            "no filesystem layer",
            1,
        ),
    ];
    for (plan, nursery, expected, starts) in cases {
        let supervisor = Supervisor::new(plan, nursery.clone());
        let core = supervisor.core();
        for _ in 0..3 {
            let reason = expected.to_owned();
            assert_eq!(
                generate(&core).await,
                Err(DriverError::Permanent { reason })
            );
            skip(Duration::from_secs(20 * 60)).await;
        }
        assert_eq!(nursery.started(), starts, "{expected}");
        let view = supervisor.view();
        assert_eq!(view.state, DriverState::Degraded);
        assert_eq!(view.reason.as_deref(), Some(expected));
        assert!(!core.probe().await);
    }
}

#[tokio::test]
async fn a_failure_to_start_that_can_pass_is_retried() {
    let nursery = Nursery::new(|index| match index {
        1 => Birth::Fails(StartError::Transient("no free memory".to_owned())),
        2 => Birth::Core(Arc::new(Talker {
            refusal: Some(DriverError::Unavailable),
            ..Talker::saying(&[])
        })),
        _ => Birth::Core(Arc::new(Talker::saying(&["hello"]))),
    });
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    assert_eq!(
        hurrying(generate(&core)).await,
        Err(DriverError::Unavailable)
    );
    assert_eq!(supervisor.view().reason.as_deref(), Some("no free memory"));
    assert_eq!(
        hurrying(generate(&core)).await,
        Err(DriverError::Unavailable)
    );
    assert_eq!(hurrying(generate(&core)).await, Ok("hello".to_owned()));
    assert_eq!(supervisor.view().generation, 3);
}

#[tokio::test]
async fn a_start_that_breaks_does_not_block_the_next_one() {
    let nursery = Nursery::new(|index| match index {
        1 => panic!("the starter broke"),
        _ => Birth::Core(Arc::new(Talker::saying(&["hello"]))),
    });
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    assert_eq!(generate(&core).await, Err(DriverError::Unavailable));
    let view = supervisor.view();
    assert_eq!(view.state, DriverState::Waiting);
    assert_eq!(view.reason.as_deref(), Some("the start broke off"));
    let answer = timeout(PATIENCE, generate(&core)).await.unwrap();
    assert_eq!(answer, Ok("hello".to_owned()));
}

#[tokio::test]
async fn a_start_that_always_breaks_degrades_and_can_be_stopped() {
    let nursery = Nursery::new(|_| panic!("the starter broke"));
    let mut frightened = plan(core_manifest("talker"));
    frightened.secrets = Arc::new(|| panic!("the secrets broke"));
    let supervisors = [
        supervise(&nursery),
        Supervisor::new(frightened, nursery.clone()),
    ];
    for supervisor in supervisors {
        let core = supervisor.core();
        for _ in 0..5 {
            let answer = hurrying(generate(&core)).await;
            assert_eq!(answer, Err(DriverError::Unavailable));
        }
        let view = supervisor.view();
        assert_eq!(view.state, DriverState::Degraded);
        assert!(view.reason.unwrap().contains("the start broke off"));
        assert!(!core.probe().await);
        supervisor.stop().await;
        assert_eq!(supervisor.view().state, DriverState::Stopped);
    }
}

#[tokio::test]
async fn three_silent_heartbeats_replace_the_driver() {
    let nursery = talkers(|index| Talker::saying(&[if index == 1 { "old" } else { "new" }]));
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    assert_eq!(generate(&core).await, Ok("old".to_owned()));
    pass(120).await;
    assert_eq!((nursery.started(), nursery.killed()), (1, 0));
    let start = Instant::now();
    nursery.freeze();
    let mut held = core.generate(request());
    assert_eq!(
        hurrying(held.next()).await,
        Some(Err(DriverError::Unavailable))
    );
    let waited = start.elapsed().as_secs();
    assert!((30..=65).contains(&waited), "{waited}");
    until(|| nursery.killed() == 1).await;
    let reason = supervisor.view().reason;
    assert_eq!(reason.as_deref(), Some("the driver missed 3 heartbeats"));
    assert_eq!(hurrying(generate(&core)).await, Ok("new".to_owned()));
}

#[tokio::test]
async fn a_provider_that_is_down_does_not_replace_the_driver() {
    let nursery = talkers(|_| Talker {
        healthy: false,
        error: Some(DriverError::Unavailable),
        ..Talker::saying(&[])
    });
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    for _ in 0..5 {
        assert_eq!(generate(&core).await, Err(DriverError::Unavailable));
        assert!(!core.probe().await);
        pass(20).await;
    }
    assert_eq!((nursery.started(), nursery.killed()), (1, 0));
    assert_eq!(supervisor.view().state, DriverState::Ready);
}

#[tokio::test]
async fn a_secret_never_leaves_in_a_log_or_an_error() {
    let (log, _guard) = Capture::start();
    let leak = format!("the key {SECRET} is wrong");
    let error = DriverError::Permanent {
        reason: leak.clone(),
    };
    let clean = Err(DriverError::Permanent {
        reason: "the key [secret] is wrong".to_owned(),
    });
    let failing = error.clone();
    let nursery = talkers(move |_| Talker {
        error: Some(failing.clone()),
        ..Talker::saying(&[])
    });
    let supervisor = supervise(&nursery);
    assert_eq!(generate(&supervisor.core()).await, clean);
    nursery.print(&format!("{leak}\nplain line\n")).await;
    until(|| log.text().contains("plain line")).await;
    assert!(
        log.text().contains("node=\"cloud\" generation=1"),
        "{}",
        log.text()
    );
    nursery.die(&leak);
    until(|| supervisor.view().state == DriverState::Waiting).await;
    let ended = supervisor.view().reason.unwrap();
    assert_eq!(ended, "the driver ended: the key [secret] is wrong");

    let refusing = error.clone();
    let nursery = talkers(move |_| Talker {
        refusal: Some(refusing.clone()),
        ..Talker::saying(&[])
    });
    assert_eq!(generate(&supervise(&nursery).core()).await, clean);

    let reason = leak.clone();
    let nursery = Nursery::new(move |_| Birth::Fails(StartError::Permanent(reason.clone())));
    assert_eq!(generate(&supervise(&nursery).core()).await, clean);

    let (nursery, _calls) = tools(0, Err(error));
    let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery);
    let answer = supervisor.device().call(&call("t.look")).await;
    assert_eq!(answer.map(|_| String::new()), clean);
    assert!(!log.text().contains(SECRET), "{}", log.text());
}

#[tokio::test]
async fn what_a_confidential_driver_prints_never_reaches_the_log() {
    let (log, _guard) = Capture::start();
    let nursery = talkers(|_| Talker::saying(&[]));
    let confidential = Supervised {
        confidentiality: Confidentiality::Confidential,
        ..plan(core_manifest("talker"))
    };
    let supervisor = Supervisor::new(confidential, nursery.clone());
    let _ = generate(&supervisor.core()).await;
    nursery.print("the patient is Ana\nshe is 34\n").await;
    until(|| log.text().contains("node=\"cloud\" generation=1")).await;
    nursery.print("and lives here\n").await;
    pass(1).await;
    let text = log.text();
    let of_the_driver: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("generation=1"))
        .collect();
    assert_eq!(of_the_driver.len(), 1, "{of_the_driver:?}");
    assert!(of_the_driver[0].contains("is hidden"), "{of_the_driver:?}");
    assert!(!text.contains("Ana") && !text.contains("lives here"));
}

#[tokio::test]
async fn a_secret_is_hidden_before_an_error_is_cut() {
    for start in 980..1_030 {
        let error = DriverError::Permanent {
            reason: format!("{}{SECRET}{}", "x".repeat(start), "y".repeat(500)),
        };
        let nursery = talkers(move |_| Talker {
            error: Some(error.clone()),
            ..Talker::saying(&[])
        });
        let answer = generate(&supervise(&nursery).core()).await;
        let Err(DriverError::Permanent { reason }) = answer else {
            panic!("{answer:?}");
        };
        assert!(reason.len() <= 1_024, "{}", reason.len());
        assert!(!reason.contains('h'), "{start}: {reason}");
    }
}

struct Curious(Arc<AtomicU64>);

impl Driver for Curious {
    fn describe(&self) -> Manifest {
        core_manifest("talker")
    }

    fn configure<'a>(
        &'a self,
        _settings: &'a BTreeMap<String, String>,
        _secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

impl CoreDriver for Curious {
    fn generate(&self, _request: grusmi_abi::CpuRequest) -> CoreStream {
        Box::pin(tokio_stream::iter([Ok(CoreEvent::Finish(Finish::Stop))]))
    }
}

#[tokio::test]
async fn a_driver_whose_memory_can_be_read_gets_no_secret() {
    let configured = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&configured);
    let nursery = Nursery::new(move |_| Birth::Readable(Arc::new(Curious(Arc::clone(&counted)))));
    let supervisor = supervise(&nursery);
    assert_eq!(
        generate(&supervisor.core()).await,
        Err(DriverError::Permanent {
            reason: "the driver got no secret: its memory can be read".to_owned()
        })
    );
    assert_eq!(configured.load(Ordering::SeqCst), 0);
    assert_eq!((nursery.started(), nursery.alive()), (1, 0));

    let mut open = plan(core_manifest("talker"));
    open.secrets = Arc::new(|| Ok(BTreeMap::new()));
    let supervisor = Supervisor::new(open, nursery.clone());
    assert_eq!(generate(&supervisor.core()).await, Ok(String::new()));
    assert_eq!(configured.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stopping_asks_first_and_then_kills() {
    let shut_down = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&shut_down);
    let nursery = talkers(move |_| Talker {
        hang: true,
        shut_down: Arc::clone(&counted),
        ..Talker::saying(&["half"])
    });
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    let mut stream = core.generate(request());
    timeout(PATIENCE, stream.next()).await.unwrap();
    supervisor.stop().await;
    assert_eq!(shut_down.load(Ordering::SeqCst), 1);
    assert_eq!(nursery.killed(), 1);
    let ended = timeout(PATIENCE, stream.next()).await.unwrap();
    assert_eq!(ended, Some(Err(DriverError::Unavailable)));
    assert_eq!(generate(&core).await, Err(DriverError::Unavailable));
    assert!(!core.probe().await);
    assert_eq!(nursery.started(), 1);
    let view = supervisor.view();
    assert_eq!((view.state, view.pid), (DriverState::Stopped, None));
}

#[tokio::test]
async fn a_driver_that_ignores_the_shutdown_is_killed() {
    let nursery = talkers(|_| Talker::saying(&["hello"]));
    let supervisor = supervise(&nursery);
    generate(&supervisor.core()).await.unwrap();
    nursery.freeze();
    let start = Instant::now();
    hurrying(supervisor.stop()).await;
    assert!(near(start, 5), "{:?}", start.elapsed());
    assert_eq!(nursery.killed(), 1);
}

#[tokio::test]
async fn no_process_is_alive_when_a_stop_during_the_start_returns() {
    for pause in (0..16).chain([20, 40]) {
        let nursery = talkers(|_| Talker::saying(&["hello"]));
        let supervisor = supervise(&nursery);
        let core = supervisor.core();
        let asked = tokio::spawn(async move { generate(&core).await });
        sleep(Duration::from_millis(pause)).await;
        supervisor.stop().await;
        let started = nursery.started();
        assert_eq!(nursery.alive(), 0, "after {pause} ms");
        assert_eq!(nursery.killed(), started, "after {pause} ms");
        let view = supervisor.view();
        assert_eq!((view.state, view.pid), (DriverState::Stopped, None));
        assert!(!supervisor.core().probe().await);
        let _ = timeout(PATIENCE, asked).await.unwrap().unwrap();
        sleep(Duration::from_millis(15)).await;
        assert_eq!(nursery.started(), started, "after {pause} ms");
    }
}

#[tokio::test]
async fn every_stop_waits_for_the_end_of_the_process() {
    let nursery = talkers(|_| Talker::saying(&["hello"]));
    let supervisor = supervise(&nursery);
    generate(&supervisor.core()).await.unwrap();
    let mut stops = JoinSet::new();
    for _ in 0..3 {
        let supervisor = Arc::clone(&supervisor);
        let nursery = Arc::clone(&nursery);
        stops.spawn(async move {
            supervisor.stop().await;
            nursery.alive()
        });
    }
    while let Some(alive) = stops.join_next().await {
        assert_eq!(alive.unwrap(), 0);
    }
}

#[tokio::test]
async fn a_stop_during_the_wait_between_starts_does_not_wait_for_it() {
    let nursery = Nursery::new(|_| Birth::Dies("exit status: 1"));
    let supervisor = supervise(&nursery);
    for _ in 0..3 {
        let _ = hurrying(generate(&supervisor.core())).await;
    }
    let core = supervisor.core();
    let asked = tokio::spawn(async move { generate(&core).await });
    sleep(Duration::from_millis(20)).await;
    assert_eq!(supervisor.view().state, DriverState::Waiting);
    let stopped = Instant::now();
    supervisor.stop().await;
    assert!(stopped.elapsed() < Duration::from_millis(500));
    assert_eq!(asked.await.unwrap(), Err(DriverError::Unavailable));
    pass(30).await;
    assert_eq!(nursery.started(), 3);
}

#[tokio::test]
async fn a_forgotten_supervisor_never_starts_again() {
    let nursery = Nursery::new(|_| Birth::Dies("exit status: 1"));
    let supervisor = supervise(&nursery);
    for _ in 0..3 {
        let _ = hurrying(generate(&supervisor.core())).await;
    }
    let asked = supervisor.core().generate(request());
    sleep(Duration::from_millis(20)).await;
    drop(asked);
    drop(supervisor);
    pass(30).await;
    assert_eq!(nursery.started(), 3);
}

#[tokio::test]
async fn forgetting_the_supervisor_kills_its_driver() {
    let nursery = talkers(|_| Talker::saying(&["hello"]));
    let supervisor = supervise(&nursery);
    let core = supervisor.core();
    generate(&core).await.unwrap();
    drop(supervisor);
    generate(&core).await.unwrap();
    assert_eq!(nursery.killed(), 0);
    drop(core);
    until(|| nursery.killed() == 1).await;
}

#[tokio::test]
async fn a_path_is_only_asked_to_a_driver_that_resolves() {
    let arguments = json!({ "path": "./a//b" });
    let (nursery, _calls) = tools(0, Ok(String::new()));
    let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery.clone());
    let resolved = supervisor.device().resolve("t.look", &arguments).await;
    assert_eq!(resolved, Ok(Some("a/b".to_owned())));
    assert_eq!(supervisor.device().ready().await, Ok(()));
    assert_eq!(nursery.started(), 0);

    let flags = vec!["resolve".to_owned()];
    let nursery = Nursery::new({
        let flags = flags.clone();
        move |_| {
            Birth::Device(Arc::new(Tool {
                hang: false,
                answer: Ok(String::new()),
                calls: Arc::default(),
                flags: flags.clone(),
            }))
        }
    });
    let supervisor = Supervisor::new(plan(tool_manifest(&flags)), nursery.clone());
    assert_eq!(supervisor.device().ready().await, Ok(()));
    assert_eq!(nursery.started(), 1);
    let resolved = supervisor.device().resolve("t.look", &arguments).await;
    assert_eq!(resolved, Ok(Some("a/b".to_owned())));
    assert_eq!(nursery.started(), 1);
}

#[tokio::test]
async fn a_supervised_core_passes_the_contract() {
    let fake = FakeCore::new();
    let cancelled = fake.cancelled_flag();
    let manifest = fake.describe();
    let nursery = cores(move |_| fake.clone());
    let supervisor = Supervisor::new(plan(manifest), nursery);
    contract::check_core(supervisor.core().as_ref(), || {
        cancelled.load(Ordering::SeqCst)
    })
    .await;
}

#[tokio::test]
async fn a_supervised_device_passes_the_contract() {
    let (nursery, _calls) = tools(0, Ok(String::new()));
    let supervisor = Supervisor::new(plan(tool_manifest(&[])), nursery);
    contract::check_device(supervisor.device().as_ref()).await;
}
