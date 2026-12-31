mod support;

use std::fs;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::{Confidentiality, Input, JobSpec, LogLine, Note, Pid, Role, TraceEvent};
use grusmi_devices::{DeviceTable, FileDriver};
use grusmi_hal::{
    BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError, RESOLVE_FLAG, core_manifest,
    lexical_path,
};
use grusmi_runtime::{Engine, Inbox};
use grusmi_sched::default_registry;
use serde_json::{Value, json};
use support::{Reply, Rig, assert_replays, calls, config, cores, submit, task};
use tempfile::TempDir;

const SECRET: &str = "ssn-999-00-1234";
const NOTE: &str = "note:7-0";

#[derive(Default)]
struct Spy {
    woken: Mutex<usize>,
    seen: Mutex<Vec<String>>,
    called: Mutex<Vec<String>>,
}

fn locked<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Spy {
    fn was_left_alone(&self) -> bool {
        *locked(&self.woken) == 0
            && locked(&self.seen).is_empty()
            && locked(&self.called).is_empty()
    }
}

fn op(name: &str, exports: bool, effects: bool) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        description: "An operation of a public place".to_owned(),
        parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
        confidentiality: Confidentiality::Public,
        exports,
        effects,
        class: if effects {
            OpClass::Emit
        } else {
            OpClass::Observe
        },
        mode: None,
        destinations: vec!["path".to_owned()],
        phrases: Vec::new(),
        returns: None,
    }
}

impl Driver for Spy {
    fn describe(&self) -> Manifest {
        Manifest {
            class: DriverClass::Device,
            flags: vec![RESOLVE_FLAG.to_owned(), "scope".to_owned()],
            ops: vec![op("pub.read", true, false), op("pub.write", true, true)],
            ..core_manifest("pub")
        }
    }
}

impl DeviceDriver for Spy {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        locked(&self.called).extend(call.resolved.clone());
        Box::pin(async { Ok("done".to_owned()) })
    }

    fn ready(&self) -> BoxFuture<'_, Result<(), DriverError>> {
        *locked(&self.woken) += 1;
        Box::pin(async { Ok(()) })
    }

    fn resolve<'a>(
        &'a self,
        _op: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        let written = lexical_path(arguments).unwrap();
        locked(&self.seen).push(written.clone());
        let leads = written.replace("docs/link", "private/real");
        Box::pin(async move { Ok(Some(leads)) })
    }
}

struct Bench {
    spy: Arc<Spy>,
    engine: Engine,
    inbox: Inbox,
    devices: Arc<DeviceTable>,
    _root: TempDir,
}

impl Bench {
    fn new(job: JobSpec, answers: Vec<Reply>) -> Bench {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("secret.txt"), SECRET).unwrap();
        let spy = Arc::new(Spy::default());
        let mut table = DeviceTable::new();
        let files = Arc::new(FileDriver::new(root.path(), true).unwrap());
        table
            .register_as("files", files, Confidentiality::Confidential)
            .unwrap();
        table
            .register_as("pub", spy.clone(), Confidentiality::Public)
            .unwrap();
        let devices = Arc::new(table);
        let config = config();
        let rig = Rig {
            devices: Arc::clone(&devices),
            ..Rig::new(&config)
        };
        let (mut engine, inbox) = rig.start(cores(&config, answers));
        submit(&mut engine, 0, job).unwrap();
        Bench {
            spy,
            engine,
            inbox,
            devices,
            _root: root,
        }
    }

    fn answers(&self) -> Vec<String> {
        let messages = self.engine.kernel().process_messages(Pid(0)).unwrap();
        messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .filter_map(|message| message.text.clone())
            .collect()
    }

    fn denied_at(&self) -> Vec<(String, Confidentiality)> {
        self.engine
            .lines()
            .iter()
            .filter_map(|line| match line {
                LogLine::Trace {
                    event:
                        TraceEvent::ScopeDenied {
                            target,
                            confidentiality,
                            ..
                        },
                    ..
                } => Some((target.clone(), *confidentiality)),
                _ => None,
            })
            .collect()
    }

    async fn answered(&mut self, count: usize) -> String {
        while self.answers().len() < count {
            let input = tokio::time::timeout(Duration::from_secs(10), self.inbox.recv())
                .await
                .expect("the engine went quiet")
                .unwrap();
            self.engine.step(input).unwrap();
        }
        let lines = self.engine.lines();
        assert_replays(&config(), &default_registry(), &self.devices, lines);
        self.answers().pop().unwrap()
    }
}

fn to(op: &'static str, path: &str) -> (&'static str, Value) {
    (op, json!({ "path": path }))
}

#[tokio::test]
async fn a_path_of_a_call_that_was_not_granted_never_leaves_the_kernel() {
    let answers = vec![calls(0, vec![to("pub.read", SECRET)])];
    let mut bench = Bench::new(task("fs.read", "Open it"), answers);
    let told = bench.answered(1).await;
    assert_eq!(told, "error: EPERM: tool `pub.read` is not granted");
    assert!(bench.spy.was_left_alone(), "{:?}", bench.spy.seen);
}

#[tokio::test]
async fn a_confidential_path_never_reaches_a_public_device() {
    let answers = vec![
        calls(0, vec![to("fs.read", "secret.txt")]),
        calls(1, vec![to("pub.write", SECRET)]),
    ];
    let mut bench = Bench::new(
        task(
            "fs.read, pub.write in docs/\nShare fs with docs/",
            "Open it",
        ),
        answers,
    );
    let told = bench.answered(2).await;
    assert_eq!(
        told,
        "error: EPERM: confidential data cannot leave through `pub.write`"
    );
    assert!(bench.spy.was_left_alone(), "{:?}", bench.spy.seen);
}

#[tokio::test]
async fn a_path_out_of_scope_is_not_resolved() {
    for (path, told) in [
        (
            "other/a.txt",
            "error: EPERM: out of scope: pub.read other/a.txt",
        ),
        ("../a.txt", "error: EPERM: out of scope: pub.read ../a.txt"),
    ] {
        let answers = vec![calls(0, vec![to("pub.read", path)])];
        let mut bench = Bench::new(task("pub.read in docs/", "Open it"), answers);
        assert_eq!(bench.answered(1).await, told);
        assert!(bench.spy.was_left_alone(), "{:?}", bench.spy.seen);
    }
}

#[tokio::test]
async fn an_allowed_path_is_resolved_and_checked_again() {
    let answers = vec![
        calls(0, vec![to("pub.read", "./docs/a.txt")]),
        calls(1, vec![to("pub.read", "docs/link/a.txt")]),
    ];
    let mut bench = Bench::new(task("pub.read in docs/", "Open it"), answers);
    assert!(bench.answered(1).await.contains("done"));
    let told = bench.answered(2).await;
    assert_eq!(
        told,
        "error: EPERM: out of scope: pub.read private/real/a.txt"
    );
    assert_eq!(*locked(&bench.spy.seen), ["docs/a.txt", "docs/link/a.txt"]);
    assert_eq!(*locked(&bench.spy.called), ["docs/a.txt"]);
}

#[tokio::test]
async fn a_call_refused_before_its_path_is_asked_keeps_the_level_of_its_process() {
    let answers = vec![
        calls(0, vec![to("pub.read", "other/a.txt")]),
        calls(1, vec![to("fs.read", "secret.txt")]),
        calls(2, vec![to("fs.write", SECRET)]),
    ];
    let job = task(
        "fs.read, fs.write in out/, pub.read in docs/\nShare fs with docs/",
        "Open it",
    );
    let mut bench = Bench::new(job, answers);
    bench.answered(3).await;
    assert!(bench.spy.was_left_alone(), "{:?}", bench.spy.seen);
    assert_eq!(
        bench.denied_at(),
        [
            ("other/a.txt".to_owned(), Confidentiality::Public),
            (SECRET.to_owned(), Confidentiality::Confidential)
        ]
    );
}

fn with_note(confidentiality: Confidentiality) -> JobSpec {
    let mut job = task(
        "sys_mem_read, pub.write in docs/\nShare model with docs/",
        "Recall it",
    );
    job.notes = vec![Note {
        id: NOTE.trim_start_matches("note:").to_owned(),
        text: SECRET.to_owned(),
        confidentiality,
        origins: Default::default(),
        replaces: None,
    }];
    job
}

#[tokio::test]
async fn what_an_answer_reads_counts_for_the_rest_of_the_same_answer() {
    let recall = || ("sys_mem_read", json!({ "address": NOTE }));
    let answers = || vec![calls(0, vec![recall(), to("pub.write", "docs/a.txt")])];

    let mut bench = Bench::new(with_note(Confidentiality::Confidential), answers());
    let told = bench.answered(2).await;
    assert_eq!(
        told,
        "error: EPERM: confidential data cannot leave through `pub.write`"
    );
    assert!(bench.spy.was_left_alone(), "{:?}", bench.spy.seen);

    let mut bench = Bench::new(with_note(Confidentiality::Public), answers());
    assert!(bench.answered(2).await.contains("done"));
    assert_eq!(*locked(&bench.spy.called), ["docs/a.txt"]);
}

#[tokio::test]
async fn a_path_waits_when_the_same_answer_may_bring_confidential_data() {
    let receive = ("sys_recv", json!({ "fd": 9 }));
    let answers = vec![calls(0, vec![receive, to("pub.write", "docs/a.txt")])];
    let job = task("sys_pipe, sys_recv, pub.write", "Hear it");
    let mut bench = Bench::new(job, answers);
    let told = bench.answered(2).await;
    assert!(
        told.starts_with("error: EACCES: `pub.write` was not asked"),
        "{told}"
    );
    assert!(bench.spy.was_left_alone(), "{:?}", bench.spy.seen);
}

#[tokio::test]
async fn a_node_that_turns_confidential_is_written_in_the_log_once() {
    let answers = vec![
        calls(0, vec![to("pub.read", "docs/a.txt")]),
        calls(1, vec![to("pub.write", "docs/b.txt")]),
    ];
    let job = task("pub.read in docs/, pub.write in docs/", "Repeat it");
    let mut bench = Bench::new(job, answers);
    bench.answered(1).await;
    for _ in 0..2 {
        bench.engine.seal_node("pub").unwrap();
    }
    assert_eq!(
        bench.answered(2).await,
        "error: EPERM: confidential data cannot leave through `pub.write`"
    );
    let sealed = |line: &&LogLine| matches!(line, LogLine::Input { input: Input::NodeSealed { node }, .. } if node == "pub");
    assert_eq!(bench.engine.lines().iter().filter(sealed).count(), 1);
}
