mod support;

use std::fmt::{self, Write};
use std::sync::{Arc, Mutex};

use grusmi_abi::{Action, Confidentiality, Dur, JobId, JobSpec, Mode, Policy, Rule};
use grusmi_core::{Admission, AdmissionView};
use grusmi_devices::{DeviceTable, FileDriver};
use grusmi_sched::default_registry;
use serde_json::json;
use support::{Reply, Rig, calls, config, cores, drive, exit, submit, task};
use tempfile::TempDir;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::DefaultGuard;
use tracing::{Event, Metadata, Subscriber};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

struct Line<'a>(&'a mut String);

impl Visit for Line<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        write!(self.0, "{}={value:?} ", field.name()).unwrap();
    }
}

impl Subscriber for Log {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut text = self.0.lock().unwrap();
        event.record(&mut Line(&mut text));
        text.push('\n');
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

impl Log {
    fn start() -> (Log, DefaultGuard) {
        let log = Log::default();
        let guard = tracing::subscriber::set_default(log.clone());
        (log, guard)
    }

    fn line(&self, about: &str) -> String {
        let text = self.0.lock().unwrap();
        let line = text.lines().find(|line| line.contains(about));
        line.unwrap_or_else(|| panic!("no line about `{about}`:\n{text}"))
            .to_owned()
    }
}

fn asking_to_read() -> Policy {
    Policy {
        profile: "careful".to_owned(),
        mode: Mode::Enforce,
        default: Action::Allow,
        rules: vec![Rule {
            name: "reads".to_owned(),
            op: "fs.read".to_owned(),
            path: None,
            kind: None,
            resource: None,
            action: Action::Ask,
            timeout: Some(Dur::from_mins(1)),
            otherwise: None,
        }],
    }
}

async fn logged(spec: JobSpec, replies: Vec<Reply>) -> Log {
    let root = TempDir::new().unwrap();
    let mut devices = DeviceTable::new();
    let files = Arc::new(FileDriver::new(root.path(), true).unwrap());
    devices
        .register_as("fs", files, Confidentiality::Confidential)
        .unwrap();
    let config = config();
    let (log, _guard) = Log::start();
    let (mut engine, mut inbox) = Rig {
        devices: Arc::new(devices),
        ..Rig::new(&config)
    }
    .start(cores(&config, replies));
    submit(&mut engine, 0, spec).unwrap();
    drive(&mut engine, &mut inbox, &[0]).await;
    log
}

async fn approval_of(confidentiality: Confidentiality) -> String {
    let spec = JobSpec {
        policy: Some(asking_to_read()),
        confidentiality: Some(confidentiality),
        ..task("fs.read", "Work")
    };
    let reads = calls(0, vec![("fs.read", json!({ "path": "hunter2.txt" }))]);
    let log = logged(spec, vec![reads, gives_up(1)]).await;
    log.line("process needs an approval")
}

fn gives_up(step: usize) -> Reply {
    let arguments = json!({ "outcome": "failed", "reason": "not approved" });
    calls(step, vec![("sys_exit", arguments)])
}

#[tokio::test]
async fn an_approval_is_logged_whole_only_if_its_data_is_public() {
    let line = approval_of(Confidentiality::Public).await;
    assert!(line.contains("hunter2.txt"), "{line}");
    let line = approval_of(Confidentiality::Confidential).await;
    assert!(!line.contains("hunter2"), "{line}");
    assert!(line.contains("fs.read"), "{line}");
}

#[tokio::test]
async fn a_question_is_logged_without_its_text() {
    let question = json!({ "question": "is hunter2 the password?" });
    let asks = calls(0, vec![("sys_request_human", question)]);
    let spec = task("sys_request_human", "Consult first");
    let log = logged(spec, vec![asks, exit(1, "done")]).await;
    let line = log.line("process asks");
    assert!(!line.contains("hunter2"), "{line}");
}

struct Refuses;

impl Admission for Refuses {
    fn admit(&mut self, _: &AdmissionView) -> Vec<JobId> {
        panic!("it cannot admit hunter2")
    }
}

#[tokio::test]
async fn a_rejected_input_is_logged_without_what_the_kernel_said() {
    let mut registry = default_registry();
    registry.register_admission("fifo", |_| Ok(Box::new(Refuses)));
    let registry = Arc::new(registry);
    let config = config();
    let (log, _guard) = Log::start();
    let (engine, _inbox) = Rig {
        registry: Arc::clone(&registry),
        ..Rig::new(&config)
    }
    .start(cores(&config, Vec::new()));
    let owned = config.clone();
    let mut engine = engine.with_rebuild(move || owned.build_kernel(&registry));
    submit(&mut engine, 0, task("", "Work")).unwrap();
    let rejection = engine.rejection(JobId(0)).unwrap();
    assert!(rejection.reason.contains("hunter2"));
    let line = log.line("the kernel rejected an input");
    assert!(!line.contains("hunter2"), "{line}");
    assert!(line.contains("the kernel panicked"), "{line}");
}
