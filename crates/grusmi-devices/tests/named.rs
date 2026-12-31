use std::sync::{Arc, Mutex};

use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::{Confidentiality, JobId};
use grusmi_devices::{DeviceTable, InNode};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Value, json};

type Heard = (String, Option<JobId>);

#[derive(Clone, Default)]
struct Mailer {
    ops: Vec<&'static str>,
    job: Option<JobId>,
    heard: Arc<Mutex<Vec<Heard>>>,
}

fn mailer(ops: &[&'static str]) -> Mailer {
    Mailer {
        ops: ops.to_vec(),
        ..Mailer::default()
    }
}

impl Mailer {
    fn hear(&self, op: &str) {
        self.heard.lock().unwrap().push((op.to_owned(), self.job));
    }

    fn heard(&self) -> Vec<Heard> {
        self.heard.lock().unwrap().clone()
    }
}

impl Driver for Mailer {
    fn describe(&self) -> Manifest {
        let spec = |name: &&str| OpSpec {
            name: (*name).to_owned(),
            description: String::new(),
            parameters: json!({ "type": "object", "properties": { "path": {} } }),
            confidentiality: Confidentiality::Public,
            exports: false,
            effects: false,
            class: OpClass::Observe,
            mode: None,
            destinations: Vec::new(),
            phrases: Vec::new(),
            returns: None,
        };
        Manifest {
            driver: "mail".to_owned(),
            version: 1,
            class: DriverClass::Device,
            abi: vec![1],
            flags: Vec::new(),
            ops: self.ops.iter().map(spec).collect(),
        }
    }
}

impl DeviceDriver for Mailer {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        self.hear(&call.op);
        let op = call.op.clone();
        Box::pin(async move {
            match call.arguments["path"].as_str() {
                Some("away") => Err(DriverError::OutOfScope {
                    op,
                    target: "away".to_owned(),
                }),
                Some("odd") => Err(DriverError::UnknownOperation { op }),
                _ => Ok("done".to_owned()),
            }
        })
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        self.hear(&call.op);
        Box::pin(async { Ok(b"seen".to_vec()) })
    }

    fn for_job(&self, job: JobId) -> Option<Arc<dyn DeviceDriver>> {
        Some(Arc::new(Mailer {
            job: Some(job),
            ..self.clone()
        }))
    }

    fn resolve<'a>(
        &'a self,
        op: &'a str,
        _: &'a Value,
    ) -> BoxFuture<'a, Result<Option<String>, DriverError>> {
        self.hear(op);
        Box::pin(async { Ok(Some("a.txt".to_owned())) })
    }
}

fn call(op: &str, path: &str) -> DeviceCall {
    DeviceCall {
        op: op.to_owned(),
        arguments: json!({ "path": path }),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    }
}

fn names(manifest: &Manifest) -> Vec<&str> {
    manifest.ops.iter().map(|op| op.name.as_str()).collect()
}

#[tokio::test]
async fn a_driver_is_called_by_its_own_names_and_seen_by_the_ones_of_its_node() {
    let driver = mailer(&["mail.send", "mail.box.empty"]);
    let node = InNode::new("work", Arc::new(driver.clone())).unwrap();
    assert_eq!(names(&node.describe()), ["work.send", "work.box.empty"]);
    assert_eq!(node.describe().driver, "mail");

    let sent = node.call(&call("work.send", "a")).await;
    assert_eq!(sent, Ok("done".to_owned()));
    node.look(&call("work.box.empty", "a")).await.unwrap();
    node.resolve("work.send", &json!({})).await.unwrap();
    let of_a_job = node.for_job(JobId(7)).unwrap();
    assert_eq!(names(&of_a_job.describe()), ["work.send", "work.box.empty"]);
    of_a_job.call(&call("work.send", "a")).await.unwrap();

    let heard = |op: &str, job| (op.to_owned(), job);
    assert_eq!(
        driver.heard(),
        [
            heard("mail.send", None),
            heard("mail.box.empty", None),
            heard("mail.send", None),
            heard("mail.send", Some(JobId(7))),
        ]
    );
}

#[tokio::test]
async fn what_a_driver_refuses_is_told_with_the_name_of_its_node() {
    let node = InNode::new("work", Arc::new(mailer(&["mail.send"]))).unwrap();
    let op = "work.send".to_owned();
    assert_eq!(
        node.call(&call("work.send", "away")).await,
        Err(DriverError::OutOfScope {
            op: op.clone(),
            target: "away".to_owned()
        })
    );
    assert_eq!(
        node.call(&call("work.send", "odd")).await,
        Err(DriverError::UnknownOperation { op })
    );
}

#[test]
fn two_operations_that_would_have_one_name_are_refused() {
    let driver = Arc::new(mailer(&["a.send", "b.send"]));
    assert_eq!(
        InNode::new("work", driver).err().unwrap(),
        "driver \"mail\" names `a.send` and `b.send` and both would be `work.send` in its node"
    );
}

#[tokio::test]
async fn two_nodes_of_one_driver_live_in_one_table_and_never_answer_for_each_other() {
    let (work, home) = (mailer(&["mail.send"]), mailer(&["mail.send"]));
    let mut table = DeviceTable::new();
    for (name, driver) in [("work", &work), ("home", &home)] {
        let node = InNode::new(name, Arc::new(driver.clone())).unwrap();
        table
            .register_as(name, Arc::new(node), Confidentiality::Public)
            .unwrap();
    }
    table.answer(&call("home.send", "a")).await;
    assert_eq!((work.heard().len(), home.heard().len()), (0, 1));
    assert!(!table.knows("mail.send"));
}
