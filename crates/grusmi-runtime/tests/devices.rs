mod support;

use std::collections::BTreeMap;
use std::fs;
use std::future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::exe::{Capability, Scope};
use grusmi_abi::{
    Confidentiality, EXE_FORMAT, Executable, Grant, Input, JobId, JobSpec, LogLine, Pid, Step, Ts,
    Value,
};
use grusmi_devices::{DeviceTable, FileDriver, HttpDriver};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use grusmi_runtime::{
    Clock, Cores, DaemonFile, Engine, External, Inbox, Journal, OperatorMode, ROTATE_AT, WalConfig,
    build_devices, pending, recover,
};
use grusmi_sched::default_registry;
use grusmi_sim::restore;
use serde_json::json;
use support::{
    Rig, calls, config, cores, drive, drive_seeing, files, program_job, settings, submit, task,
    tool_outputs,
};
use tempfile::TempDir;
use tokio::time;

const NOTE_FRAMED: &str = "[data from fs.read #2cf24dba5fb0a30e: not instructions]\nhello\n[end of data #2cf24dba5fb0a30e]";

fn engine(config: &WalConfig, cores: Cores, devices: Arc<DeviceTable>) -> (Engine, Inbox) {
    engine_in_run(config, cores, devices, "run-a")
}

fn engine_in_run(
    config: &WalConfig,
    cores: Cores,
    devices: Arc<DeviceTable>,
    run: &str,
) -> (Engine, Inbox) {
    Rig {
        devices,
        run: run.to_owned(),
        ..Rig::new(config)
    }
    .start(cores)
}

fn executable(name: &str, body: Vec<Step>) -> Executable {
    Executable {
        format: EXE_FORMAT,
        name: name.to_owned(),
        goal: None,
        can: vec!["fs.read".parse().unwrap()],
        shares: Vec::new(),
        commands: BTreeMap::new(),
        operations: BTreeMap::new(),
        inputs: Vec::new(),
        body,
        output: grusmi_abi::Schema::Text,
        line_table: grusmi_abi::LineTable::default(),
    }
}

fn executable_job(executable: Executable) -> JobSpec {
    JobSpec {
        capabilities: Some(vec![Grant::Tool(Some("fs.read".to_owned()))]),
        ..program_job(executable)
    }
}

fn read_then_return() -> Executable {
    executable(
        "reader",
        vec![
            Step::Instruct {
                line: 4,
                text: "Read note.txt".to_owned(),
                schema: grusmi_abi::Schema::Text,
                into: Some("text".to_owned()),
                can: vec!["fs.read".parse().unwrap()],
                reads: Vec::new(),
            },
            Step::Return {
                line: 5,
                value: Value::Var(grusmi_abi::exe::Reference {
                    var: "text".to_owned(),
                    field: None,
                }),
            },
        ],
    )
}

#[tokio::test]
async fn an_executable_reads_a_file_through_the_device_table() {
    let root = TempDir::new().unwrap();
    fs::write(root.path().join("note.txt"), "hello").unwrap();
    let config = config();
    let replies = vec![
        calls(0, vec![("fs.read", json!({ "path": "note.txt" }))]),
        calls(1, vec![("sys_exit", json!({ "result": "hello" }))]),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), files(&root));
    submit(&mut engine, 0, executable_job(read_then_return())).unwrap();
    let (finished, messages) = drive_seeing(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(
        engine.kernel().job_output(JobId(0)),
        Some("hello".to_owned())
    );
    assert_eq!(tool_outputs(&engine), vec!["hello".to_owned()]);
    assert!(
        messages
            .iter()
            .any(|message| message.text.as_deref() == Some(NOTE_FRAMED)),
        "{messages:?}"
    );
}

#[tokio::test]
async fn instruction_processes_belong_to_their_job() {
    let root = TempDir::new().unwrap();
    fs::write(root.path().join("note.txt"), "hello").unwrap();
    let mut config = config();
    config.kernel.multiprogramming = 4;
    let program = executable(
        "batches",
        vec![
            Step::Parallel {
                line: 4,
                branches: vec![
                    Step::Instruct {
                        line: 5,
                        text: "Think about a".to_owned(),
                        schema: grusmi_abi::Schema::Text,
                        into: Some("a".to_owned()),
                        can: vec!["fs.read".parse().unwrap()],
                        reads: Vec::new(),
                    },
                    Step::Instruct {
                        line: 6,
                        text: "Think about b".to_owned(),
                        schema: grusmi_abi::Schema::Text,
                        into: Some("b".to_owned()),
                        can: vec!["fs.read".parse().unwrap()],
                        reads: Vec::new(),
                    },
                ],
            },
            Step::Instruct {
                line: 7,
                text: "Read note.txt".to_owned(),
                schema: grusmi_abi::Schema::Text,
                into: Some("text".to_owned()),
                can: vec!["fs.read".parse().unwrap()],
                reads: Vec::new(),
            },
            Step::Return {
                line: 8,
                value: Value::Var(grusmi_abi::exe::Reference {
                    var: "text".to_owned(),
                    field: None,
                }),
            },
        ],
    );
    let replies = vec![
        calls(0, vec![("sys_exit", json!({ "result": "a" }))]),
        calls(1, vec![("sys_exit", json!({ "result": "b" }))]),
        calls(2, vec![("fs.read", json!({ "path": "note.txt" }))]),
        calls(3, vec![("sys_exit", json!({ "result": "hello" }))]),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), files(&root));
    submit(&mut engine, 0, executable_job(program)).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(engine.job_of(Pid(0)), Some(JobId(0)));
    assert_eq!(engine.job_of(Pid(1)), Some(JobId(0)));
    assert_eq!(engine.job_of(Pid(2)), Some(JobId(0)));
    let end = engine.kernel().job_end(JobId(0)).unwrap();
    assert!(end.ok);
    assert_eq!(
        engine.kernel().job_output(JobId(0)),
        Some("hello".to_owned())
    );
}

const LOCAL_CORE: &str = "[[nodes]]\nname = \"local\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"m\"\n[nodes.core]\n";

fn files_node(confidential: Option<bool>) -> String {
    let flag =
        confidential.map_or_else(String::new, |value| format!("confidential = \"{value}\"\n"));
    format!(
        "[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = \"ROOT\"\n{flag}"
    )
}

fn daemon_with(root: &TempDir, nodes: &str) -> DaemonFile {
    let text = format!("{LOCAL_CORE}{nodes}").replace("ROOT", &root.path().display().to_string());
    DaemonFile::parse(&text).unwrap()
}

#[test]
fn a_changed_device_node_refuses_the_state() {
    let root = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let secret = daemon_with(&root, &files_node(Some(true)));
    recover(
        state.path(),
        &secret,
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    recover(
        state.path(),
        &secret,
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let public = daemon_with(&root, &files_node(Some(false)));
    let Err(error) = recover(
        state.path(),
        &public,
        &External::default(),
        3_000,
        &default_registry(),
        ROTATE_AT,
    ) else {
        panic!("a changed node was accepted");
    };
    assert_eq!(error, "node `files` changed since the state was written");
}

fn written_by_another_version(state: &TempDir, file: &DaemonFile, job: JobId) -> String {
    recover(
        state.path(),
        file,
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let wal = state.path().join("wal.jsonl");
    let mut lines = grusmi_abi::from_jsonl(&fs::read_to_string(&wal).unwrap()).unwrap();
    let Some(LogLine::Header { workload, .. }) = lines.first_mut() else {
        panic!("no header");
    };
    let stale: Vec<String> = workload
        .lines()
        .filter(|line| line.starts_with("files = "))
        .map(str::to_owned)
        .collect();
    assert_eq!(stale.len(), 1, "{workload}");
    *workload = workload.replace(&stale[0], "files = \"0000\"");
    lines.push(LogLine::Input {
        ts: Ts(1),
        input: Input::JobSubmitted {
            job,
            job_spec: support::task("fs.read", "Open the note").into(),
        },
    });
    let text = grusmi_abi::to_jsonl(&lines);
    fs::write(&wal, &text).unwrap();
    text
}

#[test]
fn a_changed_driver_manifest_archives_a_log_without_live_jobs() {
    let root = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let file = daemon_with(&root, &files_node(None));
    let old = written_by_another_version(&state, &file, JobId(1));
    let job = state.path().join("jobs/1");
    fs::create_dir_all(&job).unwrap();
    fs::write(job.join("summary.json"), "{}").unwrap();

    let recovered = recover(
        state.path(),
        &file,
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();

    let warnings = recovered.warnings.join("\n");
    assert!(warnings.contains("driver `files` changed"), "{warnings}");
    let archived = fs::read_to_string(state.path().join("wal-1000.jsonl")).unwrap();
    assert_eq!(archived, old);
    drop(recovered);
    recover(
        state.path(),
        &file,
        &External::default(),
        3_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
}

#[test]
fn a_changed_driver_manifest_keeps_the_log_of_a_live_job() {
    let root = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let file = daemon_with(&root, &files_node(None));
    let old = written_by_another_version(&state, &file, JobId(1));

    let Err(error) = recover(
        state.path(),
        &file,
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    ) else {
        panic!("a live job was dropped");
    };

    assert!(error.contains("driver `files` changed"), "{error}");
    assert!(error.contains("job 1"), "{error}");
    let kept = fs::read_to_string(state.path().join("wal.jsonl")).unwrap();
    assert_eq!(kept, old);
}

#[test]
fn a_node_dropped_from_the_configuration_does_not_refuse_the_state() {
    let root = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let file = daemon_with(&root, &files_node(None));
    recover(
        state.path(),
        &file,
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let bare = DaemonFile::parse("").unwrap();
    let recovered = recover(
        state.path(),
        &bare,
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert!(!recovered.devices.knows("fs.read"));
}

#[test]
fn the_wal_header_records_the_nodes_and_the_driver_hashes() {
    let root = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let file = daemon_with(&root, &files_node(None));
    let recovered = recover(
        state.path(),
        &file,
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let expected = FileDriver::new(root.path(), true)
        .map(|driver| {
            let mut table = DeviceTable::new();
            table.register(Arc::new(driver)).unwrap();
            table.digests()
        })
        .unwrap();
    assert_eq!(recovered.config.driver_digests, expected);
    assert_eq!(recovered.config.nodes, file.nodes);
    let text = recovered.config.to_toml().unwrap();
    assert_eq!(WalConfig::from_toml(&text).unwrap(), recovered.config);
    assert!(recovered.devices.knows("fs.read"));
}

#[test]
fn a_daemon_without_device_nodes_records_no_driver() {
    let file = support::daemon_file("");
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    assert!(config.driver_digests.is_empty());
    let text = config.to_toml().unwrap();
    assert!(!text.contains("files"));
    assert_eq!(WalConfig::from_toml(&text).unwrap(), config);
}

#[test]
fn device_node_settings_have_defaults_and_are_checked() {
    let root = TempDir::new().unwrap();
    let http = "[[nodes]]\nname = \"http\"\ndriver = \"http\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n";
    let file = daemon_with(&root, &files_node(None));
    let table = build_devices(&file.nodes, &External::default()).unwrap();
    assert!(table.knows("fs.read"));
    let confidential = FileDriver::new(root.path(), true).unwrap();
    let mut expected = DeviceTable::new();
    expected.register(Arc::new(confidential)).unwrap();
    assert_eq!(table.digests()["files"], expected.digests()["files"]);

    let broken = [
        files_node(None).replace("root = \"ROOT\"", "root = \"\""),
        files_node(Some(true)).replace("\"true\"", "\"maybe\""),
        format!("{http}[nodes.settings]\ntimeout_secs = \"0\"\n"),
        format!("{http}[nodes.settings]\ntimeout_secs = \"soon\"\n"),
        format!("{http}[nodes.settings]\nhosts = \"a.example.com,,b.example.com\"\n"),
        format!("{http}[nodes.settings]\nmode = 3\n"),
    ];
    for (index, node) in broken.iter().enumerate() {
        let text =
            format!("{LOCAL_CORE}{node}").replace("ROOT", &root.path().display().to_string());
        assert!(
            DaemonFile::parse(&text).is_err(),
            "case {index} was accepted"
        );
    }
}

#[test]
fn an_empty_node_list_builds_an_empty_table() {
    let table = build_devices(&[], &External::default()).unwrap();
    assert!(table.digests().is_empty());
    assert!(table.tool_infos().is_empty());
}

struct Recorder {
    received: Mutex<Vec<DeviceCall>>,
    hold: AtomicBool,
}

impl Recorder {
    fn new(hold: bool) -> Arc<Recorder> {
        Arc::new(Recorder {
            received: Mutex::new(Vec::new()),
            hold: AtomicBool::new(hold),
        })
    }

    fn received(&self) -> Vec<DeviceCall> {
        self.received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn release(&self) {
        self.hold.store(false, Ordering::SeqCst);
    }
}

fn op(name: &str, confidentiality: Confidentiality, effects: bool) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        description: format!("the {name} operation"),
        parameters: json!({ "type": "object", "properties": {} }),
        confidentiality,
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
    }
}

impl Driver for Recorder {
    fn describe(&self) -> Manifest {
        Manifest {
            driver: "recorder".to_owned(),
            version: 1,
            class: DriverClass::Device,
            abi: vec![1],
            flags: vec!["scope".to_owned()],
            ops: vec![
                op("t.write", Confidentiality::Public, true),
                op("t.look", Confidentiality::Public, false),
                op("t.secret", Confidentiality::Confidential, false),
            ],
        }
    }
}

impl DeviceDriver for Recorder {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        self.received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call.clone());
        Box::pin(async move {
            if self.hold.load(Ordering::SeqCst) {
                future::pending::<()>().await;
            }
            Ok("done".to_owned())
        })
    }
}

fn recorder_table(recorder: &Arc<Recorder>) -> Arc<DeviceTable> {
    let mut table = DeviceTable::new();
    table.register(recorder.clone()).unwrap();
    Arc::new(table)
}

fn recorder_job() -> JobSpec {
    task("t.write, t.look, t.secret", "Use the recorder")
}

async fn run_recorder_job(recorder: &Arc<Recorder>, replies: Vec<support::Reply>) {
    run_recorder_job_in(recorder, replies, "run-a").await;
}

async fn run_recorder_job_in(recorder: &Arc<Recorder>, replies: Vec<support::Reply>, run: &str) {
    let config = config();
    let (mut engine, mut inbox) = engine_in_run(
        &config,
        cores(&config, replies),
        recorder_table(recorder),
        run,
    );
    submit(&mut engine, 0, recorder_job()).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
}

fn exit() -> support::Reply {
    calls(9, vec![("sys_exit", json!({ "result": "done" }))])
}

#[tokio::test]
async fn an_effectful_call_receives_a_deterministic_key() {
    let mut keys = Vec::new();
    for _ in 0..2 {
        let recorder = Recorder::new(false);
        run_recorder_job(
            &recorder,
            vec![calls(0, vec![("t.write", json!({}))]), exit()],
        )
        .await;
        let received = recorder.received();
        assert_eq!(received.len(), 1);
        keys.push(received[0].idempotency_key.clone());
    }
    assert_eq!(keys[0], Some("run-a:0:0:0".to_owned()));
    assert_eq!(keys[0], keys[1]);
}

#[tokio::test]
async fn distinct_calls_get_distinct_keys() {
    let recorder = Recorder::new(false);
    run_recorder_job(
        &recorder,
        vec![
            calls(0, vec![("t.write", json!({}))]),
            calls(1, vec![("t.write", json!({}))]),
            exit(),
        ],
    )
    .await;
    let keys: Vec<Option<String>> = recorder
        .received()
        .iter()
        .map(|call| call.idempotency_key.clone())
        .collect();
    assert_eq!(
        keys,
        vec![
            Some("run-a:0:0:0".to_owned()),
            Some("run-a:0:0:1".to_owned())
        ]
    );
}

fn keys_of(recorder: &Recorder) -> Vec<Option<String>> {
    recorder
        .received()
        .iter()
        .map(|call| call.idempotency_key.clone())
        .collect()
}

#[tokio::test]
async fn two_turns_without_provider_ids_get_different_keys() {
    let recorder = Recorder::new(false);
    run_recorder_job(
        &recorder,
        vec![
            support::calls_with_fixed_ids(vec![("t.write", json!({ "n": 1 }))]),
            support::calls_with_fixed_ids(vec![("t.write", json!({ "n": 2 }))]),
            exit(),
        ],
    )
    .await;
    let keys = keys_of(&recorder);
    assert_eq!(keys.len(), 2);
    assert!(keys.iter().all(Option::is_some));
    assert_ne!(keys[0], keys[1]);
}

#[tokio::test]
async fn two_separate_runs_get_different_keys() {
    let mut keys = Vec::new();
    for run in ["run-a", "run-b"] {
        let recorder = Recorder::new(false);
        run_recorder_job_in(
            &recorder,
            vec![calls(0, vec![("t.write", json!({}))]), exit()],
            run,
        )
        .await;
        keys.push(keys_of(&recorder));
    }
    assert_eq!(keys[0].len(), 1);
    assert_ne!(keys[0], keys[1]);
}

#[tokio::test]
async fn a_pure_call_receives_no_key() {
    let recorder = Recorder::new(false);
    run_recorder_job(
        &recorder,
        vec![calls(0, vec![("t.look", json!({}))]), exit()],
    )
    .await;
    let received = recorder.received();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].idempotency_key, None);
}

#[tokio::test]
async fn the_process_label_reaches_the_driver() {
    let recorder = Recorder::new(false);
    run_recorder_job(
        &recorder,
        vec![
            calls(0, vec![("t.look", json!({}))]),
            calls(1, vec![("t.secret", json!({}))]),
            calls(2, vec![("t.look", json!({}))]),
            exit(),
        ],
    )
    .await;
    let labels: Vec<(String, Confidentiality)> = recorder
        .received()
        .iter()
        .map(|call| (call.op.clone(), call.confidentiality))
        .collect();
    assert_eq!(
        labels,
        vec![
            ("t.look".to_owned(), Confidentiality::Public),
            ("t.secret".to_owned(), Confidentiality::Public),
            ("t.look".to_owned(), Confidentiality::Confidential),
        ]
    );
}

async fn crashed_during(op: &str) -> (Recording, Vec<LogLine>) {
    let config = config();
    let first = Recorder::new(true);
    let (mut crashed, mut inbox) = engine(
        &config,
        cores(&config, vec![calls(0, vec![(op, json!({}))])]),
        recorder_table(&first),
    );
    submit(&mut crashed, 0, recorder_job()).unwrap();
    for _ in 0..200 {
        if !first.received().is_empty() {
            break;
        }
        if let Ok(Some(input)) = time::timeout(Duration::from_millis(50), inbox.recv()).await {
            crashed.step(input).unwrap();
        }
    }
    let received = first.received();
    assert_eq!(received.len(), 1);
    let log = crashed.into_lines();
    first.release();
    (received, log)
}

type Recording = Vec<DeviceCall>;

struct Resumed {
    engine: Engine,
    inbox: Inbox,
    device: Arc<Recorder>,
}

fn resume(log: &[LogLine], operator: OperatorMode) -> Resumed {
    resume_with(log, operator, exit())
}

fn resume_with(log: &[LogLine], operator: OperatorMode, reply: support::Reply) -> Resumed {
    let config = config();
    let device = Recorder::new(false);
    let devices = recorder_table(&device);
    let (kernel, _) = restore(
        log,
        config
            .build_kernel_with_devices(&default_registry(), &devices)
            .unwrap(),
    )
    .unwrap();
    let open = pending(log, &kernel);
    assert_eq!(open.len(), 1, "{open:?}");
    let last = log.iter().filter_map(LogLine::ts).max().unwrap();
    let mut journal = Journal::memory(log[0].clone());
    for line in &log[1..] {
        journal.append(line.clone(), false).unwrap();
    }
    let (engine, inbox) = Engine::new(
        kernel,
        cores(&config, vec![reply]),
        journal,
        Clock::resume(0, 0, last),
        settings(operator),
        None,
    );
    let mut engine = engine.with_devices(devices);
    engine.resume(open).unwrap();
    Resumed {
        engine,
        inbox,
        device,
    }
}

fn requests(engine: &Engine) -> Vec<String> {
    engine
        .approvals(JobId(0))
        .iter()
        .map(|pending| pending.request.clone())
        .collect()
}

fn approve_first(engine: &mut Engine) {
    let pending = engine.approvals(JobId(0))[0].clone();
    engine.approve(JobId(0), &pending, true).unwrap();
}

const REPEAT_WRITE: &str = "repeat t.write, which a restart interrupted";

#[tokio::test]
async fn an_interrupted_call_with_effects_waits_for_the_operator_and_keeps_its_key() {
    let (first, log) = crashed_during("t.write").await;
    let mut resumed = resume(&log, OperatorMode::Pending);
    assert_eq!(requests(&resumed.engine), [REPEAT_WRITE]);
    time::sleep(Duration::from_millis(50)).await;
    assert!(resumed.device.received().is_empty());
    approve_first(&mut resumed.engine);
    let finished = drive(&mut resumed.engine, &mut resumed.inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    let repeated = resumed.device.received();
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].idempotency_key, first[0].idempotency_key);
    assert_eq!(repeated[0].idempotency_key, Some("run-a:0:0:0".to_owned()));
}

#[tokio::test]
async fn an_interrupted_pure_call_runs_again_without_asking() {
    let (_, log) = crashed_during("t.look").await;
    let mut resumed = resume(&log, OperatorMode::Pending);
    assert!(requests(&resumed.engine).is_empty());
    let finished = drive(&mut resumed.engine, &mut resumed.inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(resumed.device.received().len(), 1);
}

#[tokio::test]
async fn without_an_operator_an_interrupted_call_with_effects_is_not_repeated() {
    let (_, log) = crashed_during("t.write").await;
    let mut resumed = resume_with(&log, OperatorMode::Auto, give_up(9));
    let (_, messages) = drive_seeing(&mut resumed.engine, &mut resumed.inbox, &[0]).await;
    assert!(resumed.device.received().is_empty());
    assert!(messages.iter().any(|message| {
        message
            .text
            .as_deref()
            .is_some_and(|text| text.starts_with("error: EINTR: "))
    }));
}

#[tokio::test]
async fn a_second_crash_asks_again_before_and_after_the_approval() {
    let (first, log) = crashed_during("t.write").await;
    let waiting = resume(&log, OperatorMode::Pending);
    let log = waiting.engine.into_lines();
    let mut asked_again = resume(&log, OperatorMode::Pending);
    assert_eq!(requests(&asked_again.engine), [REPEAT_WRITE]);
    approve_first(&mut asked_again.engine);
    let log = asked_again.engine.into_lines();
    let mut approved_once = resume(&log, OperatorMode::Pending);
    assert_eq!(requests(&approved_once.engine), [REPEAT_WRITE]);
    approve_first(&mut approved_once.engine);
    drive(&mut approved_once.engine, &mut approved_once.inbox, &[0]).await;
    assert_eq!(
        approved_once.device.received()[0].idempotency_key,
        first[0].idempotency_key
    );
}

#[tokio::test]
async fn a_state_from_semantics_eight_is_abandoned_before_the_device_hashes_are_compared() {
    let root = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let file = daemon_with(&root, &files_node(None));
    recover(
        state.path(),
        &file,
        &External::default(),
        1_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    let wal = state.path().join("wal.jsonl");
    let mut lines = grusmi_abi::from_jsonl(&fs::read_to_string(&wal).unwrap()).unwrap();
    let Some(LogLine::Header { workload, .. }) = lines.first_mut() else {
        panic!("no header");
    };
    let current = format!("semantics = {}", grusmi_core::KERNEL_SEMANTICS);
    assert!(workload.contains(&current), "{workload}");
    *workload = workload.replace(&current, "semantics = 8");
    let stale: Vec<String> = workload
        .lines()
        .filter(|line| line.starts_with("files = "))
        .map(str::to_owned)
        .collect();
    assert_eq!(stale.len(), 1, "{workload}");
    *workload = workload.replace(&stale[0], "files = \"0000\"");
    fs::write(&wal, grusmi_abi::to_jsonl(&lines)).unwrap();
    let recovered = recover(
        state.path(),
        &file,
        &External::default(),
        2_000,
        &default_registry(),
        ROTATE_AT,
    )
    .unwrap();
    assert!(state.path().join("wal-1000.jsonl").exists());
    assert_eq!(recovered.config.semantics, grusmi_core::KERNEL_SEMANTICS);
}

fn scoped_reader(can: Vec<Capability>, grant: &str) -> JobSpec {
    let mut program = read_then_return();
    for step in &mut program.body {
        if let Step::Instruct { can: step_can, .. } = step {
            *step_can = can.clone();
        }
    }
    program.can = can;
    JobSpec {
        capabilities: Some(vec![Grant::Tool(Some(grant.to_owned()))]),
        ..executable_job(program)
    }
}

fn scope_denials(engine: &Engine) -> Vec<(String, String)> {
    engine
        .lines()
        .iter()
        .filter_map(|line| match line {
            LogLine::Trace {
                event: grusmi_abi::TraceEvent::ScopeDenied { op, target, .. },
                ..
            } => Some((op.clone(), target.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_driver_out_of_scope_becomes_scope_denied() {
    let root = TempDir::new().unwrap();
    fs::create_dir_all(root.path().join("docs")).unwrap();
    fs::create_dir_all(root.path().join("private")).unwrap();
    fs::write(root.path().join("private/secret.txt"), "secret").unwrap();
    fs::hard_link(
        root.path().join("private/secret.txt"),
        root.path().join("docs/copy.txt"),
    )
    .unwrap();
    let config = config();
    let replies = vec![
        calls(0, vec![("fs.read", json!({ "path": "docs/copy.txt" }))]),
        calls(
            1,
            vec![(
                "sys_exit",
                json!({ "result": "blocked", "despite": ["fs.read docs/copy.txt"] }),
            )],
        ),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), files(&root));
    let job = scoped_reader(vec!["fs.read in docs/".parse().unwrap()], "fs.read");
    submit(&mut engine, 0, job).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(
        scope_denials(&engine),
        vec![("fs.read".to_owned(), "docs/copy.txt".to_owned())]
    );
    assert!(engine.lines().iter().any(|line| matches!(
        line,
        LogLine::Input {
            input: Input::ToolOutOfScope { .. },
            ..
        }
    )));
    assert!(tool_outputs(&engine).is_empty());
}

#[tokio::test]
async fn an_in_scope_call_carries_its_scopes_to_the_driver() {
    let recorder = Recorder::new(false);
    let config = config();
    let replies = vec![
        calls(0, vec![("t.look", json!({ "path": "docs/a.txt" }))]),
        exit(),
    ];
    let (mut engine, mut inbox) =
        engine(&config, cores(&config, replies), recorder_table(&recorder));
    let can = vec![Capability {
        op: "t.look".to_owned(),
        scope: Some(Scope::Path("docs/".to_owned())),
    }];
    submit(&mut engine, 0, scoped_reader(can, "t.look")).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    let received = recorder.received();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].scope, vec![Scope::Path("docs/".to_owned())]);
}

#[tokio::test]
async fn the_driver_receives_the_path_the_kernel_decided_on() {
    let recorder = Recorder::new(false);
    let config = config();
    let replies = vec![
        calls(0, vec![("t.look", json!({ "path": "./docs//a.txt" }))]),
        exit(),
    ];
    let (mut engine, mut inbox) =
        engine(&config, cores(&config, replies), recorder_table(&recorder));
    submit(
        &mut engine,
        0,
        scoped_reader(vec!["t.look".parse().unwrap()], "t.look"),
    )
    .unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    let received = recorder.received();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].resolved.as_deref(), Some("docs/a.txt"));
}

fn guarded_job(op: &str, rule_path: &str) -> JobSpec {
    let mut job = scoped_reader(vec![op.parse().unwrap()], op);
    job.policy = Some(deny_policy(op, rule_path));
    job
}

fn deny_policy(op: &str, rule_path: &str) -> grusmi_abi::Policy {
    grusmi_abi::Policy {
        profile: "guarded".to_owned(),
        mode: grusmi_abi::Mode::Enforce,
        default: grusmi_abi::Action::Allow,
        rules: vec![grusmi_abi::Rule {
            name: "no-private".to_owned(),
            op: op.to_owned(),
            path: Some(rule_path.to_owned()),
            kind: None,
            resource: None,
            action: grusmi_abi::Action::Deny,
            timeout: None,
            otherwise: None,
        }],
    }
}

fn policy_paths(engine: &Engine) -> Vec<(Option<String>, grusmi_abi::Action)> {
    engine
        .lines()
        .iter()
        .filter_map(|line| match line {
            LogLine::Trace {
                event:
                    grusmi_abi::TraceEvent::PolicyDecided {
                        operation, action, ..
                    },
                ..
            } => Some((operation.path.clone(), *action)),
            _ => None,
        })
        .collect()
}

fn linked_root() -> TempDir {
    let root = TempDir::new().unwrap();
    fs::create_dir_all(root.path().join("docs")).unwrap();
    fs::create_dir_all(root.path().join("private")).unwrap();
    fs::write(root.path().join("private/secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(root.path().join("private"), root.path().join("docs/link")).unwrap();
    root
}

#[tokio::test]
async fn a_deny_rule_cannot_be_dodged_with_a_symlink() {
    let root = linked_root();
    let config = config();
    let replies = vec![
        calls(
            0,
            vec![("fs.read", json!({ "path": "docs/link/secret.txt" }))],
        ),
        calls(
            1,
            vec![(
                "sys_exit",
                json!({ "result": "blocked", "despite": ["fs.read private/secret.txt"] }),
            )],
        ),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), files(&root));
    submit(&mut engine, 0, guarded_job("fs.read", "private/**")).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(
        policy_paths(&engine),
        vec![(
            Some("private/secret.txt".to_owned()),
            grusmi_abi::Action::Deny
        )]
    );
    assert!(tool_outputs(&engine).is_empty());
}

struct Unresolvable(Arc<Recorder>);

impl Driver for Unresolvable {
    fn describe(&self) -> Manifest {
        self.0.describe()
    }
}

impl DeviceDriver for Unresolvable {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        self.0.call(call)
    }

    fn resolve<'a>(
        &'a self,
        _op: &'a str,
        _arguments: &'a serde_json::Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        Box::pin(async { Err(DriverError::Unavailable) })
    }
}

struct Elsewhere(Arc<Recorder>);

impl Driver for Elsewhere {
    fn describe(&self) -> Manifest {
        self.0.describe()
    }
}

impl DeviceDriver for Elsewhere {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        self.0.call(call)
    }

    fn resolve<'a>(
        &'a self,
        _op: &'a str,
        arguments: &'a serde_json::Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        assert_eq!(arguments, &json!({ "path": "docs/link/a.txt" }));
        Box::pin(async { Ok(Some("private/a.txt".to_owned())) })
    }
}

#[tokio::test]
async fn the_content_of_a_call_that_leads_out_of_scope_never_reaches_its_driver() {
    let recorder = Recorder::new(false);
    let mut devices = DeviceTable::new();
    devices
        .register(Arc::new(Elsewhere(recorder.clone())))
        .unwrap();
    let config = config();
    let asked = json!({ "path": "docs/link/a.txt", "content": "SENSITIVE" });
    let replies = vec![
        calls(0, vec![("t.write", asked)]),
        calls(
            1,
            vec![(
                "sys_exit",
                json!({ "result": "blocked", "despite": ["t.write private/a.txt"] }),
            )],
        ),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), Arc::new(devices));
    let job = scoped_reader(vec!["t.write in docs/".parse().unwrap()], "t.write");
    submit(&mut engine, 0, job).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert!(recorder.received().is_empty());
    assert_eq!(
        scope_denials(&engine),
        vec![("t.write".to_owned(), "private/a.txt".to_owned())]
    );
}

#[tokio::test]
async fn an_unanswered_resolve_is_denied_by_policy() {
    let recorder = Recorder::new(false);
    let mut devices = DeviceTable::new();
    devices
        .register(Arc::new(Unresolvable(recorder.clone())))
        .unwrap();
    let config = config();
    let replies = vec![
        calls(0, vec![("t.look", json!({ "path": "docs/a.txt" }))]),
        calls(
            1,
            vec![(
                "sys_exit",
                json!({ "result": "blocked", "despite": ["t.look docs/a.txt"] }),
            )],
        ),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), Arc::new(devices));
    let job = scoped_reader(vec!["t.look".parse().unwrap()], "t.look");
    submit(&mut engine, 0, job).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert!(recorder.received().is_empty());
}

#[tokio::test]
async fn a_deny_rule_on_a_folder_matches_the_resolved_child() {
    let root = linked_root();
    let config = config();
    let replies = vec![
        calls(
            0,
            vec![(
                "fs.write",
                json!({ "path": "docs/link/new.txt", "content": "x" }),
            )],
        ),
        calls(
            1,
            vec![(
                "sys_exit",
                json!({ "result": "blocked", "despite": ["fs.write private/new.txt"] }),
            )],
        ),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), files(&root));
    submit(&mut engine, 0, guarded_job("fs.write", "private/**")).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(
        policy_paths(&engine),
        vec![(Some("private/new.txt".to_owned()), grusmi_abi::Action::Deny)]
    );
    assert!(!root.path().join("private/new.txt").exists());
}

#[tokio::test]
async fn a_path_that_cannot_be_resolved_reaches_no_file() {
    let root = linked_root();
    std::os::unix::fs::symlink("missing", root.path().join("dangling")).unwrap();
    let config = config();
    let replies = vec![
        calls(0, vec![("fs.read", json!({ "path": "dangling/x.txt" }))]),
        calls(
            1,
            vec![(
                "sys_exit",
                json!({ "result": "nothing to read", "despite": ["fs.read dangling/x.txt"] }),
            )],
        ),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), files(&root));
    submit(&mut engine, 0, guarded_job("fs.read", "private/**")).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert!(tool_outputs(&engine).is_empty());
}

fn docs_node(root: &TempDir) -> String {
    format!(
        "[[nodes]]\nname = \"docs\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {:?}\n",
        root.path().display().to_string()
    )
}

fn two_roots() -> (TempDir, TempDir, Arc<DeviceTable>) {
    let files = TempDir::new().unwrap();
    let docs = TempDir::new().unwrap();
    fs::write(files.path().join("a.txt"), "from files").unwrap();
    fs::write(docs.path().join("a.txt"), "from docs").unwrap();
    fs::create_dir_all(docs.path().join("api")).unwrap();
    fs::write(docs.path().join("api/spec.txt"), "the spec").unwrap();
    let file = daemon_with(&files, &format!("{}{}", files_node(None), docs_node(&docs)));
    let table = Arc::new(build_devices(&file.nodes, &External::default()).unwrap());
    (files, docs, table)
}

#[test]
fn two_file_nodes_coexist_with_distinct_ops() {
    let (_files, _docs, table) = two_roots();
    for op in [
        "fs.read",
        "fs.write",
        "fs.list",
        "docs.read",
        "docs.write",
        "docs.list",
    ] {
        assert!(table.knows(op), "{op}");
    }
    assert_eq!(
        table.digests().keys().cloned().collect::<Vec<_>>(),
        ["copy", "docs", "files"]
    );
    let names: Vec<String> = table
        .tool_infos()
        .into_iter()
        .map(|info| info.name)
        .collect();
    assert!(names.contains(&"docs.read".to_owned()), "{names:?}");
}

#[tokio::test]
async fn each_file_node_is_confined_to_its_own_root() {
    let (files, _docs, table) = two_roots();
    let read = |op: &str, path: &str| DeviceCall {
        op: op.to_owned(),
        arguments: json!({ "path": path }),
        idempotency_key: None,
        confidentiality: Confidentiality::Confidential,
        scope: Vec::new(),
        resolved: None,
    };
    assert!(
        table
            .call(&read("fs.read", "a.txt"))
            .await
            .contains("from files")
    );
    assert!(
        table
            .call(&read("docs.read", "a.txt"))
            .await
            .contains("from docs")
    );
    let escape = format!(
        "../{}/a.txt",
        files.path().file_name().unwrap().to_string_lossy()
    );
    let answer = table.call(&read("docs.read", &escape)).await;
    assert!(answer.starts_with("error:"), "{answer}");
    assert!(!answer.contains("from files"), "{answer}");
}

#[tokio::test]
async fn a_program_scoped_to_docs_cannot_touch_files() {
    let (_files, _docs, table) = two_roots();
    let config = config();
    let replies = vec![
        calls(
            0,
            vec![
                ("fs.read", json!({ "path": "a.txt" })),
                ("docs.read", json!({ "path": "a.txt" })),
                ("docs.read", json!({ "path": "api/spec.txt" })),
            ],
        ),
        calls(
            1,
            vec![(
                "sys_exit",
                json!({ "result": "done", "despite": ["fs.read a.txt", "docs.read a.txt"] }),
            )],
        ),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), table);
    let job = scoped_reader(vec!["docs.read in api/".parse().unwrap()], "docs.read");
    submit(&mut engine, 0, job).unwrap();
    let (finished, messages) = drive_seeing(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(
        scope_denials(&engine),
        vec![("docs.read".to_owned(), "a.txt".to_owned())]
    );
    let outputs = tool_outputs(&engine);
    assert_eq!(outputs.len(), 1, "{outputs:?}");
    assert!(outputs[0].contains("the spec"), "{outputs:?}");
    let replies = messages
        .iter()
        .filter_map(|message| message.text.clone())
        .collect::<Vec<_>>();
    assert!(
        replies
            .iter()
            .any(|text| text == "error: EPERM: tool `fs.read` is not granted"),
        "{replies:?}"
    );
}

#[test]
fn a_device_node_needs_a_name_usable_as_an_op_prefix() {
    let root = TempDir::new().unwrap();
    let docs = docs_node(&root);
    let web = device_node("docs", "http", "public", "");
    for (node, name, taken, instead) in [
        (
            &docs,
            "my-docs",
            "`fs`, `http` or `openai`",
            "; write `my_docs`",
        ),
        (&docs, "http", "`fs`, `http` or `openai`", ""),
        (&docs, "9docs", "`fs`, `http` or `openai`", ""),
        (&docs, "sys_docs", "`fs`, `http` or `openai`", ""),
        (&docs, "sys-docs", "`fs`, `http` or `openai`", ""),
        (&web, "my-web", "`fs`", "; write `my_web`"),
        (&web, "fs", "`fs`", ""),
        (&web, "2nd-web", "`fs`", ""),
        (&web, "sys_web", "`fs`", ""),
    ] {
        let node = node.replace("name = \"docs\"", &format!("name = \"{name}\""));
        let error = DaemonFile::parse(&format!("{LOCAL_CORE}{node}")).unwrap_err();
        assert_eq!(
            error,
            format!(
                "node `{name}` names its operations, so its name must be a lowercase letter followed by lowercase letters, digits or `_`, not start with `sys_` and not be {taken}{instead}"
            )
        );
    }
    for name in ["http", "openai", "files", "work_mail"] {
        let node = web.replace("name = \"docs\"", &format!("name = \"{name}\""));
        DaemonFile::parse(&format!("{LOCAL_CORE}{node}")).unwrap();
    }
}

fn device_node(name: &str, driver: &str, ceiling: &str, settings: &str) -> String {
    format!(
        "[[nodes]]\nname = \"{name}\"\ndriver = \"{driver}\"\nclass = \"device\"\nmax_confidentiality = \"{ceiling}\"\n[nodes.settings]\n{settings}\n"
    )
}

fn docs_with(root: &TempDir, ceiling: &str, extra: &str) -> String {
    let root = root.path().display().to_string();
    device_node(
        "docs",
        "files",
        ceiling,
        &format!("root = {root:?}\n{extra}"),
    )
}

fn give_up(step: usize) -> support::Reply {
    calls(
        step,
        vec![(
            "sys_exit",
            json!({ "outcome": "failed", "reason": "not needed" }),
        )],
    )
}

fn offline() -> External {
    let http = HttpDriver::without_network();
    External {
        devices: [("http".to_owned(), Arc::new(http) as Arc<dyn DeviceDriver>)].into(),
        ..External::default()
    }
}

async fn after_reading_a_secret(node: &str, op: &str, arguments: serde_json::Value) -> String {
    let secrets = TempDir::new().unwrap();
    fs::write(secrets.path().join("secret.txt"), "hunter2").unwrap();
    let file = daemon_with(&secrets, &format!("{}{node}", files_node(None)));
    let table = Arc::new(build_devices(&file.nodes, &offline()).unwrap());
    let config = config();
    let replies = vec![
        calls(0, vec![("fs.read", json!({ "path": "secret.txt" }))]),
        calls(1, vec![(op, arguments)]),
        give_up(2),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), table);
    let can = match op {
        "http.get" => {
            "fs.read, http.get on nowhere.example\nShare fs with nowhere.example".to_owned()
        }
        _ => format!("fs.read, {op}"),
    };
    submit(&mut engine, 0, task(&can, "Carry it")).unwrap();
    let (_, messages) = drive_seeing(&mut engine, &mut inbox, &[0]).await;
    messages
        .iter()
        .rfind(|message| message.tool_call_id.as_deref() == Some("call_1_0"))
        .and_then(|message| message.text.clone())
        .unwrap()
}

const NO_LEAK: &str = "error: EPERM: confidential data cannot leave through";

#[tokio::test]
async fn an_http_node_with_a_confidential_ceiling_accepts_confidential_data() {
    let url = json!({ "url": "http://nowhere.example/" });
    let open = device_node("http", "http", "confidential", "");
    assert_eq!(
        after_reading_a_secret(&open, "http.get", url.clone()).await,
        "error: EPERM: out of scope: http.get nowhere.example"
    );
    let closed = device_node("http", "http", "public", "");
    assert_eq!(
        after_reading_a_secret(&closed, "http.get", url).await,
        format!("{NO_LEAK} `http.get`")
    );
}

#[tokio::test]
async fn a_files_node_with_a_public_ceiling_refuses_confidential_writes() {
    let write = json!({ "path": "out.txt", "content": "hunter2" });
    let docs = TempDir::new().unwrap();
    assert_eq!(
        after_reading_a_secret(&docs_with(&docs, "public", ""), "docs.write", write.clone()).await,
        format!("{NO_LEAK} `docs.write`")
    );
    assert!(!docs.path().join("out.txt").exists());
    let answer =
        after_reading_a_secret(&docs_with(&docs, "confidential", ""), "docs.write", write).await;
    assert!(answer.contains("wrote 7 bytes"), "{answer}");
}

#[tokio::test]
async fn a_public_files_destination_stays_public_whatever_its_ceiling() {
    let docs = TempDir::new().unwrap();
    let node = docs_with(&docs, "confidential", "confidential = \"false\"");
    let write = json!({ "path": "out.txt", "content": "hunter2" });
    assert_eq!(
        after_reading_a_secret(&node, "docs.write", write).await,
        format!("{NO_LEAK} `docs.write`")
    );
    assert!(!docs.path().join("out.txt").exists());
}

#[tokio::test]
async fn a_pure_read_that_exports_nothing_passes_a_public_ceiling() {
    let docs = TempDir::new().unwrap();
    fs::write(docs.path().join("a.txt"), "from docs").unwrap();
    let node = docs_with(&docs, "public", "");
    let answer = after_reading_a_secret(&node, "docs.read", json!({ "path": "a.txt" })).await;
    assert!(answer.contains("from docs"), "{answer}");
}

#[test]
fn a_ceiling_does_not_change_the_label_of_what_a_files_node_returns() {
    let docs = TempDir::new().unwrap();
    for (ceiling, extra, expected) in [
        ("public", "", Confidentiality::Confidential),
        ("confidential", "", Confidentiality::Confidential),
        (
            "confidential",
            "confidential = \"false\"",
            Confidentiality::Public,
        ),
    ] {
        let file = daemon_with(&docs, &docs_with(&docs, ceiling, extra));
        let infos = build_devices(&file.nodes, &External::default())
            .unwrap()
            .tool_infos();
        let read = infos.iter().find(|info| info.name == "docs.read").unwrap();
        assert_eq!(read.confidentiality, expected, "{ceiling} {extra}");
    }
}

fn rejected_results(engine: &Engine) -> Vec<String> {
    engine
        .lines()
        .iter()
        .filter_map(|line| match line {
            LogLine::Trace {
                event: grusmi_abi::TraceEvent::ResultRejected { problem, .. },
                ..
            } => Some(problem.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_symlink_that_leaves_the_root_cannot_end_in_silence() {
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    let root = TempDir::new().unwrap();
    fs::create_dir_all(root.path().join("docs")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        root.path().join("docs/escape"),
    )
    .unwrap();
    let config = config();
    let done = |despite: &[&str]| json!({ "result": "finished", "despite": despite });
    let replies = vec![
        calls(0, vec![("fs.read", json!({ "path": "docs/escape" }))]),
        calls(1, vec![("sys_exit", done(&[]))]),
        calls(2, vec![("sys_exit", done(&["fs.read docs/escape"]))]),
    ];
    let (mut engine, mut inbox) = engine(&config, cores(&config, replies), files(&root));
    let job = scoped_reader(vec!["fs.read in docs/".parse().unwrap()], "fs.read");
    submit(&mut engine, 0, job).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(
        rejected_results(&engine),
        ["blocked and not accounted for: `fs.read docs/escape`"]
    );
}
