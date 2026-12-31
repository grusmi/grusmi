mod support;

use std::collections::BTreeMap;
use std::future;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use grusmi_abi::command::{Command, CommandOn, CommandResult};
use grusmi_abi::device::{Manifest, OpSpec};
use grusmi_abi::{
    Confidentiality, FailReason, Input, JobId, LogLine, Output, Pid, ProcessState, TimerId,
    TraceEvent,
};
use grusmi_devices::{
    CommandDriver, Copies, CopyDriver, CopyLimits, DeviceTable, FileDriver, Runner,
};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use grusmi_lang::Phrases;
use grusmi_runtime::{Engine, Finished, Inbox};
use grusmi_sandbox::{BoxError, BoxOutcome, BoxSpec, Held};
use serde_json::{Value, json};
use support::{Rig, calls, config, drive, program_job, routed_cores, submit};
use tempfile::TempDir;
use tokio::time;

const SLOW: Duration = Duration::from_millis(200);
const LONG_AFTER: Duration = Duration::from_millis(500);

struct Place<'a>(&'a AtomicUsize);

impl<'a> Place<'a> {
    fn take(taken: &'a AtomicUsize) -> Place<'a> {
        taken.fetch_add(1, Ordering::SeqCst);
        Place(taken)
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn until(taken: &AtomicUsize, engine: &mut Engine, inbox: &mut Inbox, places: usize) {
    let limit = time::Instant::now() + Duration::from_secs(10);
    while taken.load(Ordering::SeqCst) != places {
        let failure = engine.kernel().job_output(JobId(0));
        assert!(time::Instant::now() < limit, "{failure:?}");
        if let Ok(input) = time::timeout(Duration::from_millis(5), inbox.recv()).await {
            engine.step(input.unwrap()).unwrap();
        }
    }
}

struct Files {
    inner: FileDriver,
    taken: AtomicUsize,
    released: Mutex<mpsc::Receiver<()>>,
}

impl Driver for Files {
    fn describe(&self) -> Manifest {
        self.inner.describe()
    }
}

impl DeviceDriver for Files {
    fn resolve<'a>(
        &'a self,
        op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        self.inner.resolve(op, arguments)
    }

    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            let _place = Place::take(&self.taken);
            match call.resolved.as_deref() {
                Some("inbox/slow.txt") => time::sleep(SLOW).await,
                Some("inbox/stuck.txt") => self.released.lock().unwrap().recv().unwrap(),
                _ => {}
            }
            self.inner.call(call).await
        })
    }
}

#[derive(Default)]
struct Post {
    started: AtomicUsize,
    delivered: AtomicUsize,
}

impl Driver for Post {
    fn describe(&self) -> Manifest {
        grusmi_testkit::mail_manifest()
    }
}

impl DeviceDriver for Post {
    fn call<'a>(&'a self, _: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async {
            self.started.fetch_add(1, Ordering::SeqCst);
            time::sleep(SLOW).await;
            self.delivered.fetch_add(1, Ordering::SeqCst);
            Ok("sent".to_owned())
        })
    }
}

struct Desk {
    root: TempDir,
    post: Arc<Post>,
    files: Arc<Files>,
    release: mpsc::Sender<()>,
}

impl Desk {
    fn new() -> Desk {
        let root = TempDir::new().unwrap();
        for folder in ["inbox", "notes"] {
            std::fs::create_dir(root.path().join(folder)).unwrap();
        }
        for file in ["slow", "stuck"] {
            std::fs::write(root.path().join(format!("inbox/{file}.txt")), file).unwrap();
        }
        let (release, released) = mpsc::channel();
        let files = Arc::new(Files {
            inner: FileDriver::new(root.path(), true).unwrap(),
            taken: AtomicUsize::new(0),
            released: Mutex::new(released),
        });
        Desk {
            root,
            post: Arc::default(),
            files,
            release,
        }
    }

    fn start(&self, source: &str, routes: Vec<(&str, Vec<support::Reply>)>) -> (Engine, Inbox) {
        self.start_with(&[], source, routes)
    }

    fn start_with(
        &self,
        arguments: &[(&str, &str)],
        source: &str,
        routes: Vec<(&str, Vec<support::Reply>)>,
    ) -> (Engine, Inbox) {
        let mut config = config();
        config.kernel.multiprogramming = 2;
        let mut ops = self.files.describe().ops;
        ops.extend(self.post.describe().ops);
        let phrases = Phrases::new(&ops).unwrap();
        let mut spec = program_job(grusmi_lang::compile(source, &phrases).unwrap());
        spec.arguments = arguments
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let mut devices = DeviceTable::new();
        devices.register(self.files.clone()).unwrap();
        devices
            .register_as("mail", self.post.clone(), Confidentiality::Confidential)
            .unwrap();
        let (mut engine, inbox) = Rig {
            devices: Arc::new(devices),
            ..Rig::new(&config)
        }
        .start(routed_cores(&config, routes));
        let refused = submit(&mut engine, 0, spec).unwrap();
        assert_eq!(refused, [], "{:?}", engine.kernel().job_output(JobId(0)));
        (engine, inbox)
    }

    async fn until_taken(&self, engine: &mut Engine, inbox: &mut Inbox, places: usize) {
        until(&self.files.taken, engine, inbox, places).await;
    }

    async fn is_all_free(&self) -> bool {
        time::sleep(Duration::from_millis(20)).await;
        self.files.taken.load(Ordering::SeqCst) == 0
    }

    fn wrote(&self) -> bool {
        self.root.path().join("notes/late.txt").exists()
    }
}

fn reads_then_writes(file: &str) -> Vec<support::Reply> {
    let path = format!("inbox/{file}.txt");
    vec![calls(
        0,
        vec![
            ("fs.read", json!({ "path": path })),
            (
                "fs.write",
                json!({ "path": "notes/late.txt", "content": "late" }),
            ),
        ],
    )]
}

fn deadlines(engine: &Engine) -> Vec<TimerId> {
    engine
        .lines()
        .iter()
        .filter_map(|line| match line {
            LogLine::Output {
                output: Output::SetTimer { timer, .. },
                ..
            } => Some(*timer),
            _ => None,
        })
        .collect()
}

fn runs_out_of_time(engine: &mut Engine, agent: usize) -> Vec<Finished> {
    let timer = deadlines(engine)[agent];
    engine.step(Input::TimerFired { timer }).unwrap()
}

const FAILED: Finished = Finished {
    job: JobId(0),
    ok: false,
};

const ALONE: &str = "Program job\n\nAgent using inbox/, notes/ to change, up to 1 minute, into it:\n  Look for one.\nReturn it\n";

#[tokio::test]
async fn an_agent_out_of_time_starts_none_of_the_calls_it_had_left() {
    let desk = Desk::new();
    let (mut engine, mut inbox) = desk.start(ALONE, vec![("one", reads_then_writes("slow"))]);
    desk.until_taken(&mut engine, &mut inbox, 1).await;
    assert_eq!(runs_out_of_time(&mut engine, 0), [FAILED]);
    assert!(desk.is_all_free().await);
    time::sleep(LONG_AFTER).await;
    assert!(!desk.wrote());
    assert!(inbox.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_that_holds_its_thread_is_the_last_one() {
    let desk = Desk::new();
    let (mut engine, mut inbox) = desk.start(ALONE, vec![("one", reads_then_writes("stuck"))]);
    desk.until_taken(&mut engine, &mut inbox, 1).await;
    assert_eq!(runs_out_of_time(&mut engine, 0), [FAILED]);
    desk.release.send(()).unwrap();
    time::sleep(LONG_AFTER).await;
    assert!(desk.is_all_free().await);
    assert!(!desk.wrote());
}

#[tokio::test]
async fn a_branch_out_of_time_leaves_the_others_working() {
    let source = "Program job\n\nIn parallel:\n  Agent using inbox/, notes/ to change, up to 1 minute, into a:\n    Look for one.\n  Agent using inbox/, up to 2 minutes, into b:\n    Look for two.\nJoin {a} and {b}, into it\nReturn it\n";
    let two = vec![
        calls(0, vec![("fs.read", json!({ "path": "inbox/slow.txt" }))]),
        calls(
            1,
            vec![("sys_exit", json!({ "outcome": "done", "result": "two" }))],
        ),
    ];
    let desk = Desk::new();
    let routes = vec![
        ("Look for one", reads_then_writes("slow")),
        ("Look for two", two),
    ];
    let (mut engine, mut inbox) = desk.start(source, routes);
    desk.until_taken(&mut engine, &mut inbox, 2).await;
    assert_eq!(runs_out_of_time(&mut engine, 0), []);
    assert_eq!(drive(&mut engine, &mut inbox, &[0]).await, [FAILED]);
    assert_eq!(support::tool_outputs(&engine), ["slow"]);
    let ended = engine.lines().iter().any(|line| {
        matches!(line, LogLine::Trace { event: TraceEvent::InstructionEnded { pid: Pid(1), ok: true, excerpt, .. }, .. } if excerpt == "two")
    });
    assert!(ended);
    time::sleep(LONG_AFTER).await;
    assert!(!desk.wrote());
}

#[tokio::test]
async fn a_loop_that_fails_cuts_the_items_that_were_working() {
    let source = "Program job\nInput notes: x, as a list of text\n\nFor each note in {notes}, up to 2 at once, collecting found into all:\n  Agent using inbox/, up to 1 minute, into found:\n    Look for {note}.\nReturn all\n";
    let desk = Desk::new();
    let slow = ("fs.read", json!({ "path": "inbox/slow.txt" }));
    let reads_twice = calls(0, vec![slow.clone(), slow]);
    let gives_up = calls(
        0,
        vec![("sys_exit", json!({ "outcome": "failed", "reason": "no" }))],
    );
    let routes = vec![
        ("Variable note: one", vec![reads_twice]),
        ("Variable note: two", vec![gives_up]),
    ];
    let notes = [("notes", r#"["one","two"]"#)];
    let (mut engine, mut inbox) = desk.start_with(&notes, source, routes);
    let mut finished = Vec::new();
    while finished.is_empty() {
        let input = time::timeout(Duration::from_secs(5), inbox.recv()).await;
        finished = engine.step(input.unwrap().unwrap()).unwrap();
    }
    assert_eq!(finished, [FAILED]);
    assert_eq!(
        engine.kernel().process_state(Pid(0)),
        Some(ProcessState::Failed(FailReason::Killed))
    );
    assert!(desk.is_all_free().await);
    time::sleep(LONG_AFTER).await;
    assert!(desk.is_all_free().await);
    assert!(inbox.try_recv().is_err());
}

async fn until_it_fails(engine: &mut Engine, inbox: &mut Inbox) {
    loop {
        let input = time::timeout(Duration::from_secs(5), inbox.recv()).await;
        let finished = engine.step(input.unwrap().unwrap()).unwrap();
        if !finished.is_empty() {
            return assert_eq!(finished, [FAILED]);
        }
    }
}

fn gives_up() -> Vec<support::Reply> {
    let arguments = json!({ "outcome": "failed", "reason": "no" });
    vec![calls(0, vec![("sys_exit", arguments)])]
}

#[tokio::test]
async fn a_loop_that_fails_cuts_the_message_that_another_item_was_sending() {
    let source = "Program job\nShare inbox/none.txt with team@example.com\nInput notes (public): x, as a list of one of one or two\n\nFor each note in {notes}, up to 5 messages, up to 2 at once:\n  If note is two:\n    Read inbox/none.txt, into it\n    Send {it} to team@example.com\n  Otherwise:\n    Send {note} to team@example.com\nReturn \"done\"\n";
    let desk = Desk::new();
    let notes = [("notes", r#"["one","two"]"#)];
    let (mut engine, mut inbox) = desk.start_with(&notes, source, Vec::new());
    until_it_fails(&mut engine, &mut inbox).await;
    assert_eq!(desk.post.started.load(Ordering::SeqCst), 1);
    time::sleep(LONG_AFTER).await;
    assert_eq!(desk.post.delivered.load(Ordering::SeqCst), 0);
    assert!(inbox.try_recv().is_err());
}

const TWO_BRANCHES: &str = "Program job\nShare inbox/ with team@example.com\nShare mail with team@example.com\n\nIn parallel:\n  Agent using inbox/, up to 5 actions, into a:\n    Look for one.\n  Agent using inbox/, mail to send to team@example.com, up to 5 actions and 1 message, into b:\n    Look for two.\nJoin {a} and {b}, into it\nReturn it\n";

fn two_branches(desk: &Desk) -> (Engine, Inbox) {
    let reads_then_sends = calls(
        0,
        vec![
            ("fs.read", json!({ "path": "inbox/slow.txt" })),
            ("mail.send", json!({ "content": "late" })),
        ],
    );
    let closing = json!({ "outcome": "done", "result": "two" });
    let routes = vec![
        ("Look for one", gives_up()),
        (
            "Look for two",
            vec![reads_then_sends, calls(1, vec![("sys_exit", closing)])],
        ),
    ];
    desk.start(TWO_BRANCHES, routes)
}

fn what_ended_well(engine: &Engine) -> Vec<(Pid, String)> {
    let ended = engine.lines().iter().filter_map(|line| match line {
        LogLine::Trace {
            event:
                TraceEvent::InstructionEnded {
                    pid,
                    ok: true,
                    excerpt,
                    ..
                },
            ..
        } => Some((*pid, excerpt.clone())),
        _ => None,
    });
    ended.collect()
}

#[tokio::test]
async fn a_branch_that_fails_closes_the_job_only_after_the_messages_of_the_others() {
    let desk = Desk::new();
    let (mut engine, mut inbox) = two_branches(&desk);
    until_it_fails(&mut engine, &mut inbox).await;
    assert_eq!(what_ended_well(&engine), [(Pid(1), "two".to_owned())]);
    assert_eq!(desk.post.delivered.load(Ordering::SeqCst), 1);
    time::sleep(LONG_AFTER).await;
    assert_eq!(desk.post.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_killed_job_starts_none_of_the_messages_it_had_left() {
    let desk = Desk::new();
    let (mut engine, mut inbox) = two_branches(&desk);
    desk.until_taken(&mut engine, &mut inbox, 1).await;
    assert_eq!(engine.kill(JobId(0)).unwrap(), [FAILED]);
    time::sleep(LONG_AFTER).await;
    assert!(desk.is_all_free().await);
    assert_eq!(desk.post.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn nothing_starts_for_a_process_that_already_ended() {
    let desk = Desk::new();
    let (mut engine, mut inbox) = desk.start(ALONE, vec![("one", Vec::new())]);
    assert_eq!(runs_out_of_time(&mut engine, 0), [FAILED]);
    let late = Output::RunTool {
        pid: Pid(0),
        call_id: "late".to_owned(),
        call_seq: 0,
        tool: "fs.read".to_owned(),
        arguments: json!({ "path": "inbox/slow.txt" }),
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
        image: false,
    };
    engine.resume(vec![late]).unwrap();
    time::sleep(LONG_AFTER).await;
    assert!(inbox.try_recv().is_err());
}

#[derive(Default)]
struct Endless {
    boxes: AtomicUsize,
}

impl Runner for Endless {
    fn run<'a>(
        &'a self,
        _: &'a BoxSpec,
        _: &'a [u8],
        held: Held,
    ) -> BoxFuture<'a, Result<BoxOutcome, BoxError>> {
        Box::pin(async move {
            let _held = held;
            let _place = Place::take(&self.boxes);
            future::pending().await
        })
    }

    fn has_image<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async { Ok(true) })
    }
}

fn shell() -> Command {
    Command {
        image: format!("sha256:{}", "a".repeat(64)),
        run: Vec::new(),
        phrase: String::new(),
        result: CommandResult::Check,
        confidential: true,
        memory_mb: NonZeroU64::new(64).unwrap(),
        seconds: NonZeroU64::new(3_600).unwrap(),
        on: CommandOn::Copy,
        protected: Vec::new(),
        free: true,
    }
}

fn endlessly() -> Vec<support::Reply> {
    let command = json!({ "command": "sleep 3600" });
    vec![calls(0, vec![("run.shell", command)])]
}

struct Workshop {
    _desk: Desk,
    copies: Arc<Copies>,
    endless: Arc<Endless>,
    engine: Engine,
    inbox: Inbox,
}

impl Workshop {
    fn start(
        arguments: &[(&str, &str)],
        source: &str,
        routes: Vec<(&str, Vec<support::Reply>)>,
    ) -> Workshop {
        let desk = Desk::new();
        let limits = CopyLimits {
            max_bytes: 1_000_000,
            max_files: 100,
        };
        let copies = Arc::new(Copies::new(&desk.root.path().join("copies"), limits));
        let endless = Arc::new(Endless::default());
        let files = FileDriver::new(desk.root.path(), true).unwrap();
        let commands = BTreeMap::from([("shell".to_owned(), shell())]);
        let commands = CommandDriver::new(commands, endless.clone());
        let mut devices = DeviceTable::new();
        for driver in [
            Arc::new(files.with_copies(copies.clone())) as Arc<dyn DeviceDriver>,
            Arc::new(CopyDriver::new(Some(copies.clone()))),
            Arc::new(commands.with_copies(copies.clone())),
        ] {
            let name = driver.describe().driver;
            let level = Confidentiality::Confidential;
            devices.register_as(&name, driver, level).unwrap();
        }
        let ops: Vec<OpSpec> = devices.specs().cloned().collect();
        let program = grusmi_lang::compile(source, &Phrases::new(&ops).unwrap()).unwrap();
        let mut spec = program_job(program);
        let arguments = arguments.iter();
        spec.arguments = arguments
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let config = config();
        let (mut engine, inbox) = Rig {
            devices: Arc::new(devices),
            ..Rig::new(&config)
        }
        .start(routed_cores(&config, routes));
        assert_eq!(submit(&mut engine, 0, spec).unwrap(), []);
        Workshop {
            _desk: desk,
            copies,
            endless,
            engine,
            inbox,
        }
    }

    async fn until_boxes(&mut self, wanted: usize) {
        until(
            &self.endless.boxes,
            &mut self.engine,
            &mut self.inbox,
            wanted,
        )
        .await;
    }

    async fn assert_all_is_let_go(self) {
        time::sleep(Duration::from_millis(20)).await;
        assert_eq!(self.endless.boxes.load(Ordering::SeqCst), 0);
        let copies = self.copies;
        let removed = tokio::task::spawn_blocking(move || copies.remove(JobId(0)));
        let removed = time::timeout(Duration::from_secs(5), removed).await;
        assert_eq!(removed.unwrap().unwrap(), Ok(()));
    }
}

#[tokio::test]
async fn an_agent_out_of_time_cuts_the_box_of_its_free_command() {
    let source = "Program job\n\nCopy inbox/, into work\nAgent using work to change, shell to run, up to 1 minute, into it:\n  Look for one.\nReturn it\n";
    let mut shop = Workshop::start(&[], source, vec![("one", endlessly())]);
    shop.until_boxes(1).await;
    assert_eq!(runs_out_of_time(&mut shop.engine, 0), [FAILED]);
    shop.assert_all_is_let_go().await;
}

#[tokio::test]
async fn an_agent_of_a_loop_out_of_time_cuts_its_free_command_and_ends_the_loop() {
    let source = "Program job\nInput notes: x, as a list of text\n\nFor each note in {notes}, collecting found into all:\n  Copy inbox/, into work\n  Agent using work to change, shell to run, up to 1 minute, into found:\n    Look for {note}.\nReturn all\n";
    let notes = [("notes", r#"["one","two","three"]"#)];
    let found = json!({ "outcome": "done", "result": "found" });
    let routes = vec![
        (
            "Variable note: one",
            vec![calls(0, vec![("sys_exit", found)])],
        ),
        ("Variable note: two", endlessly()),
        ("Variable note: three", endlessly()),
    ];
    let mut shop = Workshop::start(&notes, source, routes);
    shop.until_boxes(1).await;
    assert_eq!(deadlines(&shop.engine).len(), 2);
    assert_eq!(runs_out_of_time(&mut shop.engine, 1), [FAILED]);
    let output = shop.engine.kernel().job_output(JobId(0)).unwrap();
    assert!(output.starts_with("line 6, item 2 of 3: "), "{output}");
    shop.assert_all_is_let_go().await;
}
