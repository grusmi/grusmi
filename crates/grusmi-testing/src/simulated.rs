use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use grusmi_abi::Confidentiality;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::exe::{valid_file_prefix, valid_op};
use grusmi_devices::SCOPE_FLAG;
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Map, Value, json};

use crate::casefile::{DRIVER, DriverAnswer, NodeOp, NodeSection};
use crate::check::DAEMON_PREFIXES;

fn holes(phrase: &str) -> impl Iterator<Item = &str> {
    phrase
        .split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}'))
        .map(|(name, _)| name)
}

fn parameters_of(op: &NodeOp) -> Value {
    let mut required: Vec<&str> = Vec::new();
    let named = op.phrases.iter().flat_map(|phrase| holes(phrase));
    for name in named.chain(op.destinations.iter().map(String::as_str)) {
        if !required.contains(&name) {
            required.push(name);
        }
    }
    let properties: Map<String, Value> = required
        .iter()
        .map(|name| ((*name).to_owned(), json!({ "type": "string" })))
        .collect();
    json!({ "type": "object", "properties": properties, "required": required })
}

fn spec_of(node: &str, op: &NodeOp, confidentiality: Confidentiality) -> OpSpec {
    let name = if op.name.contains('.') {
        op.name.clone()
    } else {
        format!("{node}.{}", op.name)
    };
    OpSpec {
        returns: None,
        name,
        description: op.description.clone(),
        parameters: op.parameters.clone().unwrap_or_else(|| parameters_of(op)),
        confidentiality,
        exports: op.exports,
        effects: op.effects.unwrap_or(op.class != OpClass::Observe),
        class: op.class,
        mode: op.mode.clone(),
        destinations: op.destinations.clone(),
        phrases: op.phrases.clone(),
    }
}

pub(crate) fn check_name(node: &str) -> Result<(), String> {
    if valid_file_prefix(node) && !DAEMON_PREFIXES.contains(&node) {
        return Ok(());
    }
    Err(format!("a node of a case cannot be named `{node}`"))
}

pub(crate) fn manifest(node: &str, section: &NodeSection) -> Result<Manifest, String> {
    check_name(node)?;
    if section.reaches_sites() {
        return Err(format!(
            "the node `{node}` has the driver http, whose operations are known: remove [[nodes.{node}.ops]]"
        ));
    }
    let ops: Vec<OpSpec> = section
        .ops
        .iter()
        .map(|op| spec_of(node, op, section.confidentiality()))
        .collect();
    for (index, op) in ops.iter().enumerate() {
        if op.node() != node || !valid_op(&op.name) {
            return Err(format!(
                "`{}` is not an operation of the node `{node}`: write its name in lowercase, as in `{node}.look`",
                op.name
            ));
        }
        if ops[..index].iter().any(|other| other.name == op.name) {
            return Err(format!("the operation `{}` is written twice", op.name));
        }
    }
    section.check_settings(node, &ops)?;
    let manifest = Manifest {
        driver: DRIVER.to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: vec![SCOPE_FLAG.to_owned()],
        ops,
    };
    manifest.check()?;
    Ok(manifest)
}

pub(crate) struct Simulated {
    manifest: Manifest,
    answers: Mutex<BTreeMap<String, VecDeque<Result<String, String>>>>,
    unanswered: Mutex<Option<String>>,
}

fn locked<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Simulated {
    pub(crate) fn new(manifest: Manifest, answers: &[DriverAnswer]) -> Simulated {
        let mut by_op: BTreeMap<String, VecDeque<Result<String, String>>> = BTreeMap::new();
        for answer in answers {
            if manifest.ops.iter().any(|op| op.name == answer.op) {
                by_op
                    .entry(answer.op.clone())
                    .or_default()
                    .push_back(answer.answer.clone());
            }
        }
        Simulated {
            manifest,
            answers: Mutex::new(by_op),
            unanswered: Mutex::new(None),
        }
    }

    pub(crate) fn commits(&self) -> Vec<String> {
        self.manifest
            .ops
            .iter()
            .filter(|op| op.class == OpClass::Commit)
            .map(|op| op.name.clone())
            .collect()
    }

    pub(crate) fn unanswered(&self) -> Option<String> {
        locked(&self.unanswered).clone()
    }

    pub(crate) fn unused(&self) -> Vec<(String, usize)> {
        locked(&self.answers)
            .iter()
            .filter(|(_, left)| !left.is_empty())
            .map(|(op, left)| (op.clone(), left.len()))
            .collect()
    }

    fn next(&self, op: &str) -> Result<String, DriverError> {
        let next = locked(&self.answers)
            .get_mut(op)
            .and_then(VecDeque::pop_front);
        next.unwrap_or_else(|| {
            *locked(&self.unanswered) = Some(op.to_owned());
            Err("the case has no answer left".to_owned())
        })
        .map_err(|reason| DriverError::Permanent { reason })
    }
}

impl Driver for Simulated {
    fn describe(&self) -> Manifest {
        self.manifest.clone()
    }
}

impl DeviceDriver for Simulated {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        let answer = self.next(&call.op);
        Box::pin(async move { answer })
    }
}
