mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use grusmi_abi::control::JobEvent;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::{
    Confidentiality, CoreId, CpuError, CpuRequest, ExternalEvent, FailReason, Finish, Input, JobId,
    LogLine, Output, Pid, ProcessState, TraceEvent,
};
use grusmi_devices::DeviceTable;
use grusmi_hal::{
    BoxFuture, CoreDriver, CoreEvent, CoreStream, DeviceCall, DeviceDriver, Driver, DriverError,
    core_manifest,
};
use grusmi_runtime::{AUTO_REPLY, Finished, OperatorMode, WalConfig};
use grusmi_sched::default_registry;
use serde_json::json;
use support::{
    Dead, Rig, calls, config, cores, cores_of, drive, exit, files, program_job, routed_cores,
    submit, task,
};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::time;

fn replays(config: &WalConfig, devices: &DeviceTable, log: &[LogLine]) {
    support::assert_replays(config, &default_registry(), devices, log);
}

#[tokio::test]
async fn two_jobs_run_side_by_side() {
    let mut config = config();
    config.kernel.multiprogramming = 2;
    let write = |file: &str| {
        calls(
            0,
            vec![("fs.write", json!({ "path": file, "content": "x" }))],
        )
    };
    let cores = routed_cores(
        &config,
        vec![
            ("Write alpha", vec![write("a.txt"), exit(1, "done")]),
            ("Write beta", vec![write("b.txt"), exit(1, "done")]),
        ],
    );
    let root = TempDir::new().unwrap();
    let devices = files(&root);
    let (mut engine, mut inbox) = Rig {
        devices: devices.clone(),
        ..Rig::new(&config)
    }
    .start(cores);
    submit(&mut engine, 0, task("fs.write", "Write alpha")).unwrap();
    submit(&mut engine, 1, task("fs.write", "Write beta")).unwrap();
    assert_eq!(engine.kernel().live_processes(), 2);
    let finished = drive(&mut engine, &mut inbox, &[0, 1]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert!(root.path().join("a.txt").exists() && root.path().join("b.txt").exists());
    let lines = engine.into_lines();
    assert_eq!(
        lines
            .iter()
            .filter(|line| matches!(line, LogLine::Invoked { .. }))
            .count(),
        4
    );
    assert!(!lines.iter().any(|line| matches!(
        line,
        LogLine::Output {
            output: Output::InvokeCpu { .. },
            ..
        }
    )));
    replays(&config, &devices, &lines);
}

#[tokio::test]
async fn the_observer_sees_turns_and_tools_in_order() {
    let config = config();
    let replies = vec![
        calls(0, vec![("fs.list", json!({ "path": "." }))]),
        exit(1, "done"),
    ];
    let (observer, mut events) = mpsc::unbounded_channel();
    let root = TempDir::new().unwrap();
    let (mut engine, mut inbox) = Rig {
        devices: files(&root),
        observer: Some(observer),
        ..Rig::new(&config)
    }
    .start(cores(&config, replies));
    submit(&mut engine, 4, task("fs.list", "List the folder")).unwrap();
    drive(&mut engine, &mut inbox, &[4]).await;
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(event);
    }
    let core = CoreId::new("ollama-small");
    let job = JobId(4);
    let tool = "fs.list".to_owned();
    assert_eq!(
        seen,
        vec![
            JobEvent::TurnStarted {
                job,
                core: core.clone()
            },
            JobEvent::ToolStarted {
                job,
                tool: tool.clone()
            },
            JobEvent::ToolFinished { job, tool },
            JobEvent::TurnStarted { job, core },
        ]
    );
}

fn recorded(lines: &[LogLine]) -> Vec<&Input> {
    lines
        .iter()
        .filter_map(|line| match line {
            LogLine::Input { input, .. } => Some(input),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_question_gets_the_automatic_reply_when_nobody_is_there() {
    let config = config();
    let replies = vec![
        calls(
            0,
            vec![("sys_request_human", json!({ "question": "Go on?" }))],
        ),
        exit(1, "done"),
    ];
    let (mut engine, mut inbox) = Rig::new(&config).start(cores(&config, replies));
    submit(&mut engine, 0, task("sys_request_human", "Consult first")).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished[0].ok);
    let lines = engine.into_lines();
    assert!(recorded(&lines).iter().any(|input| matches!(
        input,
        Input::External { event: ExternalEvent::OperatorReply { text, confidentiality: Confidentiality::Public }, .. } if text == AUTO_REPLY
    )));
    replays(&config, &DeviceTable::new(), &lines);
}

#[tokio::test]
async fn a_core_lost_during_a_job_comes_back_through_the_probe() {
    let config = config();
    let replies = vec![Err(CpuError::Unavailable), exit(0, "done")];
    let (mut engine, mut inbox) = Rig::new(&config).start(cores(&config, replies));
    submit(&mut engine, 0, task("", "Wait for the core")).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished[0].ok);
    let lines = engine.into_lines();
    assert!(
        recorded(&lines)
            .iter()
            .any(|input| matches!(input, Input::CoreStatus { online: true, .. }))
    );
    replays(&config, &DeviceTable::new(), &lines);
}

#[tokio::test]
async fn the_calls_of_one_turn_run_in_the_order_the_model_sent_them() {
    let config = config();
    let replies = vec![
        calls(
            0,
            vec![
                ("fs.read", json!({ "path": "note.txt" })),
                (
                    "fs.write",
                    json!({ "path": "note.txt", "content": "second" }),
                ),
                ("fs.read", json!({ "path": "note.txt" })),
            ],
        ),
        exit(1, "done"),
    ];
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("note.txt"), "first").unwrap();
    let devices = files(&root);
    let (mut engine, mut inbox) = Rig {
        devices: devices.clone(),
        ..Rig::new(&config)
    }
    .start(cores(&config, replies));
    submit(
        &mut engine,
        0,
        task("fs.read, fs.write", "Rewrite the note"),
    )
    .unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished[0].ok);
    let lines = engine.into_lines();
    let outputs: Vec<&str> = recorded(&lines)
        .into_iter()
        .filter_map(|input| match input {
            Input::ToolCompleted { output, .. } => Some(output.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!((outputs[0], outputs[2]), ("first", "second"));
    replays(&config, &devices, &lines);
}

struct Slow {
    finished: AtomicBool,
}

impl Driver for Slow {
    fn describe(&self) -> Manifest {
        Manifest {
            driver: "slow".to_owned(),
            version: 1,
            class: DriverClass::Device,
            abi: vec![1],
            flags: Vec::new(),
            ops: vec![OpSpec {
                name: "slow.run".to_owned(),
                description: "takes a second".to_owned(),
                parameters: json!({ "type": "object", "properties": {} }),
                confidentiality: Confidentiality::Public,
                exports: false,
                effects: true,
                class: OpClass::Change,
                mode: None,
                destinations: Vec::new(),
                phrases: Vec::new(),
                returns: None,
            }],
        }
    }
}

impl DeviceDriver for Slow {
    fn call<'a>(&'a self, _call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            time::sleep(Duration::from_secs(1)).await;
            self.finished.store(true, Ordering::SeqCst);
            Ok("done".to_owned())
        })
    }
}

#[tokio::test]
async fn killing_a_job_stops_its_running_call() {
    let config = config();
    let replies = vec![calls(0, vec![("slow.run", json!({}))])];
    let slow = Arc::new(Slow {
        finished: AtomicBool::new(false),
    });
    let mut devices = DeviceTable::new();
    devices.register(slow.clone()).unwrap();
    let (observer, mut events) = mpsc::unbounded_channel();
    let (mut engine, mut inbox) = Rig {
        devices: Arc::new(devices),
        observer: Some(observer),
        ..Rig::new(&config)
    }
    .start(cores(&config, replies));
    submit(&mut engine, 0, task("slow.run", "Do it")).unwrap();
    let input = inbox.recv().await.unwrap();
    engine.step(input).unwrap();
    loop {
        if let Some(JobEvent::ToolStarted { .. }) = events.recv().await {
            break;
        }
    }
    let finished = engine.kill(JobId(0)).unwrap();
    assert_eq!(
        finished,
        vec![Finished {
            job: JobId(0),
            ok: false
        }]
    );
    let pid = engine.process_of(JobId(0)).unwrap();
    assert_eq!(
        engine.kernel().process_state(pid),
        Some(ProcessState::Failed(FailReason::Killed))
    );
    time::sleep(Duration::from_millis(1_500)).await;
    assert!(!slow.finished.load(Ordering::SeqCst));
}

#[tokio::test]
async fn questions_wait_for_a_reply_under_the_daemon() {
    let config = config();
    let replies = vec![
        calls(
            0,
            vec![(
                "sys_request_human",
                json!({ "question": "May I refactor?" }),
            )],
        ),
        exit(1, "done"),
    ];
    let (mut engine, mut inbox) = Rig {
        operator: OperatorMode::Pending,
        ..Rig::new(&config)
    }
    .start(cores(&config, replies));
    submit(&mut engine, 0, task("sys_request_human", "Consult first")).unwrap();
    let input = inbox.recv().await.unwrap();
    engine.step(input).unwrap();
    let question = Some("May I refactor?");
    assert_eq!(engine.asker(JobId(0), None, question), Some(Pid(0)));
    assert_eq!(engine.asker(JobId(0), Some(Pid(1)), question), None);
    assert_eq!(engine.asker(JobId(0), None, Some("Another?")), None);
    assert!(
        time::timeout(Duration::from_millis(200), inbox.recv())
            .await
            .is_err()
    );
    engine
        .reply(Pid(0), "yes".to_owned(), Confidentiality::Public)
        .unwrap();
    assert!(
        engine
            .reply(Pid(0), "again".to_owned(), Confidentiality::Public)
            .is_err()
    );
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished[0].ok);
    let replied = engine.lines().iter().any(|line| {
        matches!(line, LogLine::Input { input: Input::External { event: ExternalEvent::OperatorReply { text, .. }, .. }, .. } if text == "yes")
    });
    assert!(replied);
    replays(&config, &DeviceTable::new(), engine.lines());
}

#[tokio::test]
async fn cores_that_do_not_answer_at_startup_start_offline() {
    let config = config();
    let core = CoreId::new(config.nodes[0].name.clone());
    let (mut engine, _inbox) = Rig::new(&config).start(cores_of(&config, Arc::new(Dead)));
    assert_eq!(engine.probe_cores().await, Ok(Vec::new()));
    assert_eq!(engine.kernel().core_online(&core), Some(false));
    assert!(engine.lines().iter().any(|line| matches!(
        line,
        LogLine::Input {
            input: Input::CoreStatus { core: probed, online: false },
            ..
        } if *probed == core
    )));
    engine.shutdown();
}

#[tokio::test]
async fn cores_that_answer_at_startup_log_nothing() {
    let config = config();
    let core = CoreId::new(config.nodes[0].name.clone());
    let (mut engine, _inbox) = Rig::new(&config).start(cores(&config, Vec::new()));
    let before = engine.lines().len();
    assert_eq!(engine.probe_cores().await, Ok(Vec::new()));
    assert_eq!(engine.kernel().core_online(&core), Some(true));
    assert_eq!(engine.lines().len(), before);
}

#[tokio::test]
async fn every_instruction_process_belongs_to_its_job() {
    let config = config();
    let cores = routed_cores(
        &config,
        vec![
            ("Program two, line 4", vec![exit(0, "hi")]),
            ("Program two, line 5", Vec::new()),
        ],
    );
    let (mut engine, mut inbox) = Rig::new(&config).start(cores);
    let mut spec = program_job(
        support::compile(
            "Program two\nInput who: a person\n\nGreet {who}\nSay goodbye to {who}, into second\nReturn second\n",
        )
        .unwrap(),
    );
    spec.arguments = [("who".to_owned(), "Ana".to_owned())].into();
    submit(&mut engine, 0, spec).unwrap();

    let second = loop {
        let started = engine.lines().iter().find_map(|line| match line {
            LogLine::Trace {
                event: TraceEvent::InstructionStarted { line: 5, pid, .. },
                ..
            } => Some(*pid),
            _ => None,
        });
        if let Some(pid) = started {
            break pid;
        }
        let input = time::timeout(Duration::from_secs(10), inbox.recv())
            .await
            .expect("the engine went quiet")
            .unwrap();
        engine.step(input).unwrap();
    };

    assert_eq!(engine.job_of(second), Some(JobId(0)));
}

struct Chunked;

impl Driver for Chunked {
    fn describe(&self) -> Manifest {
        core_manifest("chunked")
    }
}

impl CoreDriver for Chunked {
    fn generate(&self, _request: CpuRequest) -> CoreStream {
        Box::pin(tokio_stream::iter(vec![
            Ok(CoreEvent::Text(
                "{\"outcome\":\"done\",\"result\":\"Hel".to_owned(),
            )),
            Ok(CoreEvent::Text("lo, ".to_owned())),
            Ok(CoreEvent::Text("world\"}".to_owned())),
            Ok(CoreEvent::Finish(Finish::Stop)),
        ]))
    }
}

#[tokio::test]
async fn a_core_driver_stream_reaches_the_kernel_as_one_response() {
    let config = config();
    let (mut engine, mut inbox) = Rig::new(&config).start(cores_of(&config, Arc::new(Chunked)));
    submit(&mut engine, 0, task("", "Greet the world")).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished[0].ok, "{finished:?}");
    let answered: Vec<Option<&str>> = engine
        .lines()
        .iter()
        .filter_map(|line| match line {
            LogLine::Input {
                input: Input::TurnCompleted { response, .. },
                ..
            } => Some(response.text.as_deref()),
            _ => None,
        })
        .collect();
    assert_eq!(
        answered,
        [Some(r#"{"outcome":"done","result":"Hello, world"}"#)]
    );
    assert_eq!(
        engine.kernel().job_output(JobId(0)).as_deref(),
        Some("Hello, world")
    );
}

#[tokio::test]
async fn a_repaired_instruction_replays_without_divergence() {
    let config = config();
    let cores = cores(&config, vec![exit(0, "many"), exit(1, "9"), exit(2, "4")]);
    let (mut engine, mut inbox) = Rig::new(&config).start(cores);
    let spec = program_job(support::program(
        "",
        &[
            "Count it, as an integer from 1 to 5, into count",
            "Return count",
        ],
    ));
    submit(&mut engine, 0, spec).unwrap();
    let finished = drive(&mut engine, &mut inbox, &[0]).await;
    assert!(finished.iter().all(|entry| entry.ok), "{finished:?}");
    assert_eq!(engine.kernel().job_output(JobId(0)), Some("4".to_owned()));
    let lines = engine.into_lines();
    let repairs = lines
        .iter()
        .filter(|line| {
            matches!(
                line,
                LogLine::Trace {
                    event: TraceEvent::ResultRejected { .. },
                    ..
                }
            )
        })
        .count();
    assert_eq!(repairs, 2);
    replays(&config, &DeviceTable::new(), &lines);
}
