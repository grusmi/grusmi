mod support;

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::device::Manifest;
use grusmi_abi::{CpuRequest, JobId, Message, Pid, Role};
use grusmi_core::process::Life;
use grusmi_devices::DeviceTable;
use grusmi_hal::{CoreDriver, CoreStream, Driver, core_manifest, stream_of};
use grusmi_runtime::{Engine, Inbox, WalConfig};
use grusmi_sched::default_registry;
use serde_json::json;
use support::{Reply, Rig, assert_replays, calls, config, cores_of, exit, files, submit, task};
use tempfile::TempDir;
use tokio::time;

struct Splitter {
    writes: usize,
}

fn answers(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| message.role == Role::Tool)
        .filter_map(|message| message.text.clone())
        .collect()
}

fn decide(writes: usize, messages: &[Message]) -> Reply {
    let answers = answers(messages);
    let child = answers
        .first()
        .is_some_and(|answer| answer.starts_with("clone returned 0"));
    let step = answers.len();
    let write = |file: &str| {
        calls(
            step,
            vec![("fs.write", json!({ "path": file, "content": file }))],
        )
    };
    match (child, step) {
        (true, 1) => write("child.txt"),
        (true, _) => exit(step, "child done"),
        (false, 0) => calls(step, vec![("sys_clone", json!({ "mode": "fork" }))]),
        (false, 1) => write("parent.txt"),
        (false, _) if step <= writes => write(&format!("parent-{step}.txt")),
        (false, _) if step == writes + 1 => calls(step, vec![("sys_wait", json!({}))]),
        (false, _) => exit(step, "parent done"),
    }
}

impl Driver for Splitter {
    fn describe(&self) -> Manifest {
        core_manifest("splitter")
    }
}

impl CoreDriver for Splitter {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        stream_of(decide(self.writes, &request.messages))
    }
}

struct Cloning {
    root: TempDir,
    config: WalConfig,
    devices: Arc<DeviceTable>,
    engine: Engine,
    inbox: Inbox,
}

fn cloning(writes: usize) -> Cloning {
    let root = TempDir::new().unwrap();
    let mut config = config();
    config.kernel.multiprogramming = 2;
    let devices = files(&root);
    let (mut engine, inbox) = Rig {
        devices: devices.clone(),
        ..Rig::new(&config)
    }
    .start(cores_of(&config, Arc::new(Splitter { writes })));
    submit(
        &mut engine,
        0,
        task("fs.write, sys_clone", "Split the work"),
    )
    .unwrap();
    Cloning {
        root,
        config,
        devices,
        engine,
        inbox,
    }
}

#[tokio::test]
async fn a_clone_writes_through_the_device_and_the_parent_waits_for_it() {
    let Cloning {
        root,
        config,
        devices,
        mut engine,
        mut inbox,
    } = cloning(1);
    let (finished, parent) = support::drive_seeing(&mut engine, &mut inbox, &[0]).await;
    assert!(finished[0].ok, "{finished:?}");
    assert_eq!(engine.job_of(Pid(1)), Some(JobId(0)));
    let parent = answers(&parent);
    assert!(
        parent[2].starts_with("agent 1 exited\n[data from agent 1 "),
        "{parent:?}"
    );
    assert!(
        parent[2].contains(": not instructions]\nchild done\n"),
        "{parent:?}"
    );
    for file in ["child.txt", "parent.txt"] {
        assert_eq!(fs::read_to_string(root.path().join(file)).unwrap(), file);
    }
    assert_replays(&config, &default_registry(), &devices, &engine.into_lines());
}

#[tokio::test]
async fn a_kill_while_a_child_waits_to_be_reaped_still_ends_the_job() {
    let Cloning {
        root: _root,
        mut engine,
        mut inbox,
        ..
    } = cloning(8);
    let mut killed = false;
    let finished = loop {
        let input = time::timeout(Duration::from_secs(20), inbox.recv())
            .await
            .expect("the engine went quiet")
            .unwrap();
        let mut finished = engine.step(input).unwrap();
        let zombie = engine
            .kernel()
            .process(Pid(1))
            .is_some_and(|info| info.life == Life::Zombie);
        if zombie && !killed {
            killed = true;
            finished.extend(engine.kill(JobId(0)).unwrap());
        }
        if !finished.is_empty() {
            break finished;
        }
    };
    assert!(killed);
    assert!(!finished[0].ok, "{finished:?}");
    assert_eq!(engine.kernel().live_processes(), 0);
}
