use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::destinations::{Listed, goes_to, listed_places, not_admitted, reaches_a_host};
use grusmi_abi::device::{OpClass, OpSpec, name_in};
use grusmi_abi::exe::lists_a_folder;
use grusmi_abi::operations::Offer;
use grusmi_abi::{
    Confidentiality, CpuError, FILES_DRIVER, JobId, NodeIdentity, NodeManifest, normalize_path,
    operation_label,
};
use grusmi_core::{ToolInfo, clean_target, framed_result, refused_target};
use grusmi_hal::{DeviceCall, DeviceDriver, DriverError, IMAGES_FLAG, RESOLVE_FLAG};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::images::Seen;

pub(crate) const SOURCE_LIMIT: usize = 1024 * 1024;
const PATH_LIMIT: usize = 4096;
const RESOLVE_DEADLINE: Duration = Duration::from_secs(5);
pub const SCOPE_FLAG: &str = "scope";

pub(crate) struct Entry {
    driver: Arc<dyn DeviceDriver>,
    driver_name: String,
    node: String,
    spec: OpSpec,
    scoped: bool,
    resolves: bool,
    images: bool,
    ceiling: Confidentiality,
    may_commit: bool,
    places: Listed,
}

impl Entry {
    pub(crate) fn brings_images(&self) -> bool {
        self.images && self.spec.class == OpClass::Observe
    }

    fn reaches_a_host(&self) -> bool {
        reaches_a_host(&self.spec.destinations)
    }

    fn offered(&self) -> Offered {
        Offered {
            spec: self.spec.clone(),
            ceiling: self.ceiling,
            places: self.places.clone(),
        }
    }

    pub(crate) fn refused_target(&self, arguments: &Value, resolved: Option<&str>) -> String {
        refused_target(&self.spec.name, self.reaches_a_host(), arguments, resolved)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Offered {
    pub spec: OpSpec,
    pub ceiling: Confidentiality,
    pub places: Listed,
}

#[derive(Clone, Copy)]
pub struct JobDevices<'t> {
    table: &'t DeviceTable,
    job: Option<JobId>,
}

#[derive(Default)]
pub struct DeviceTable {
    ops: BTreeMap<String, Entry>,
    digests: BTreeMap<String, String>,
    identities: BTreeMap<String, NodeIdentity>,
}

impl DeviceTable {
    pub fn new() -> DeviceTable {
        DeviceTable::default()
    }

    pub fn register(&mut self, driver: Arc<dyn DeviceDriver>) -> Result<(), String> {
        let name = driver.describe().driver;
        self.register_as(&name, driver, Confidentiality::Public)
    }

    pub fn register_as(
        &mut self,
        name: &str,
        driver: Arc<dyn DeviceDriver>,
        ceiling: Confidentiality,
    ) -> Result<(), String> {
        let manifest = driver.describe();
        if self.digests.contains_key(name) {
            return Err(format!("driver `{name}` is already registered"));
        }
        manifest.check()?;
        let mut seen = Vec::new();
        for op in &manifest.ops {
            if !has_prefix(&op.name) {
                return Err(format!(
                    "operation `{}` needs a prefix before a dot, as in `fs.read`",
                    op.name
                ));
            }
            if self.ops.contains_key(&op.name) || seen.contains(&op.name) {
                return Err(format!("operation `{}` is already registered", op.name));
            }
            seen.push(op.name.clone());
        }
        self.digests.insert(name.to_owned(), manifest.digest());
        let announces = |name: &str| manifest.flags.iter().any(|flag| flag == name);
        let (scoped, resolves) = (announces(SCOPE_FLAG), announces(RESOLVE_FLAG));
        let images = announces(IMAGES_FLAG);
        for spec in manifest.ops {
            self.ops.insert(
                spec.name.clone(),
                Entry {
                    driver: Arc::clone(&driver),
                    driver_name: manifest.driver.clone(),
                    node: name.to_owned(),
                    spec,
                    scoped,
                    resolves,
                    images,
                    ceiling,
                    may_commit: false,
                    places: Listed::new(),
                },
            );
        }
        Ok(())
    }

    pub fn identify(&mut self, node: &NodeManifest) {
        let identity = node.identity(&self.specs_of(&node.name));
        self.identities.insert(node.name.clone(), identity);
    }

    pub fn identity_of(&self, node: &str) -> Option<&NodeIdentity> {
        self.identities.get(node)
    }

    pub fn prefix_now(&self, recorded: &NodeManifest) -> Option<String> {
        let is_the_same = |(name, identity): (&String, &NodeIdentity)| {
            let specs = self.specs_of(name);
            (recorded.identity(&specs) == *identity).then_some((name.clone(), specs))
        };
        let same: Vec<(String, Vec<OpSpec>)> =
            self.identities.iter().filter_map(is_the_same).collect();
        let is_secret = |spec: &OpSpec| spec.confidentiality == Confidentiality::Confidential;
        let kept_its_name = same.iter().find(|(name, _)| *name == recorded.name);
        let secret = || same.iter().find(|(_, specs)| specs.iter().any(is_secret));
        let (_, specs) = kept_its_name.or_else(secret).or(same.first())?;
        specs.first().map(|spec| spec.node().to_owned())
    }

    pub fn offer_of(&self, op: &str) -> Option<Offer<'_>> {
        let entry = self.ops.get(op)?;
        Some(Offer {
            spec: &entry.spec,
            node: self.identity_of(&entry.node),
        })
    }

    pub fn let_commit(&mut self, node: &str, ops: &[String]) -> Result<(), String> {
        for op in ops {
            if !self.can_commit(node, op) {
                return Err(self.cannot_commit(node, op));
            }
            if let Some(entry) = self.ops.get_mut(op) {
                entry.may_commit = true;
            }
        }
        Ok(())
    }

    fn can_commit(&self, node: &str, op: &str) -> bool {
        let entry = self.ops.get(op);
        entry.is_some_and(|entry| entry.node == node && entry.spec.class == OpClass::Commit)
    }

    fn cannot_commit(&self, node: &str, op: &str) -> String {
        let its_name = name_in(node, op);
        if self.can_commit(node, &its_name) {
            return format!(
                "node `{node}` allows `{op}` to commit, and that operation is `{its_name}` in this node: write commit = [\"{its_name}\"]"
            );
        }
        format!(
            "node `{node}` allows `{op}` to commit and its driver has no such operation of class commit"
        )
    }

    pub fn refuses(&self, op: &str) -> Option<String> {
        let entry = self
            .ops
            .get(op)
            .filter(|entry| entry.spec.class == OpClass::Commit && !entry.may_commit)?;
        Some(format!(
            "`{op}` commits and the node `{}` does not allow it: its operator can add commit = [\"{op}\"]",
            entry.node
        ))
    }

    pub fn limit_destinations(&mut self, node: &str, settings: &BTreeMap<String, String>) {
        for entry in self.ops.values_mut().filter(|entry| entry.node == node) {
            entry.places = listed_places(&entry.driver_name, &entry.spec, settings);
        }
    }

    pub fn offered(&self) -> Vec<Offered> {
        self.ops.values().map(Entry::offered).collect()
    }

    pub fn offered_by(&self, node: &str) -> Vec<Offered> {
        let entries = self.ops.values().filter(|entry| entry.node == node);
        entries.map(Entry::offered).collect()
    }

    pub fn refuses_destination(&self, op: &str, parameter: &str, address: &str) -> Option<String> {
        let entry = self.ops.get(op)?;
        if goes_to(parameter, entry.places.get(parameter)?, address) {
            return None;
        }
        Some(not_admitted(&entry.node, op, parameter, address))
    }

    pub fn knows(&self, op: &str) -> bool {
        self.ops.contains_key(op)
    }

    pub fn ceiling_of(&self, op: &str) -> Option<Confidentiality> {
        self.ops.get(op).map(|entry| entry.ceiling)
    }

    pub fn refused_target(&self, op: &str, arguments: &Value, resolved: Option<&str>) -> String {
        let entry = self.ops.get(op);
        entry.map_or_else(
            || refused_target(op, false, arguments, resolved),
            |entry| entry.refused_target(arguments, resolved),
        )
    }

    pub fn driver_of(&self, op: &str) -> Option<&str> {
        self.ops.get(op).map(|entry| entry.driver_name.as_str())
    }

    pub fn has_effects(&self, op: &str) -> bool {
        self.ops.get(op).is_some_and(|entry| entry.spec.effects)
    }

    pub fn specs(&self) -> impl Iterator<Item = &OpSpec> {
        self.ops.values().map(|entry| &entry.spec)
    }

    pub fn specs_of(&self, node: &str) -> Vec<OpSpec> {
        let entries = self.ops.values().filter(|entry| entry.node == node);
        entries.map(|entry| entry.spec.clone()).collect()
    }

    pub fn tool_infos(&self) -> Vec<ToolInfo> {
        self.ops
            .values()
            .map(|entry| ToolInfo {
                name: entry.spec.name.clone(),
                description: entry.spec.description.clone(),
                parameters: entry.spec.parameters.clone(),
                confidentiality: entry.spec.confidentiality,
                exports: entry.spec.exports,
                effects: entry.spec.effects,
                ceiling: entry.ceiling,
                class: entry.spec.class,
                destinations: entry.spec.destinations.clone(),
                lists_a_folder: entry.driver_name == FILES_DRIVER
                    && lists_a_folder(&entry.spec.name),
            })
            .collect()
    }

    pub fn digests(&self) -> BTreeMap<String, String> {
        self.digests.clone()
    }

    pub fn of_job(&self, job: JobId) -> JobDevices<'_> {
        JobDevices {
            table: self,
            job: Some(job),
        }
    }

    fn of_no_job(&self) -> JobDevices<'_> {
        JobDevices {
            table: self,
            job: None,
        }
    }

    pub async fn resolve(&self, op: &str, arguments: &Value) -> Option<Result<String, String>> {
        self.of_no_job().resolve(op, arguments).await
    }

    pub async fn answer(&self, call: &DeviceCall) -> Answer {
        self.of_no_job().answer(call).await
    }

    pub async fn look(&self, call: &DeviceCall) -> Result<Seen, Answer> {
        self.of_no_job().look(call).await
    }

    pub async fn call(&self, call: &DeviceCall) -> String {
        match self.answer(call).await {
            Answer::Text(text) => framed_result(&call.op, &text),
            Answer::Failed(reason) => format!("error: {reason}"),
            Answer::OutOfScope { op, target } => {
                format!(
                    "error: {}",
                    reason_of(DriverError::OutOfScope { op, target })
                )
            }
        }
    }

    pub(crate) fn admit(&self, call: &DeviceCall) -> Result<&Entry, Answer> {
        let op = call.op.as_str();
        let Some(entry) = self.ops.get(op) else {
            return Err(Answer::Failed(reason_of(DriverError::UnknownOperation {
                op: call.op.clone(),
            })));
        };
        if let Some(reason) = self.refuses(op) {
            return Err(Answer::Failed(reason));
        }
        if !call.scope.is_empty() && !entry.scoped {
            return Err(Answer::OutOfScope {
                op: call.op.clone(),
                target: entry.refused_target(&call.arguments, None),
            });
        }
        Ok(entry)
    }
}

impl<'t> JobDevices<'t> {
    pub fn table(&self) -> &'t DeviceTable {
        self.table
    }

    pub(crate) fn driver_of(&self, entry: &Entry) -> Arc<dyn DeviceDriver> {
        let own = self.job.and_then(|job| entry.driver.for_job(job));
        own.unwrap_or_else(|| Arc::clone(&entry.driver))
    }

    pub async fn resolve(&self, op: &str, arguments: &Value) -> Option<Result<String, String>> {
        let entry = self.table.ops.get(op)?;
        let driver = self.driver_of(entry);
        let path = json!({ "path": arguments.get("path")? });
        let answered = match driver.ready().await {
            Ok(()) => timeout(RESOLVE_DEADLINE, driver.resolve(op, &path)).await,
            Err(error) => Ok(Err(error)),
        };
        match answered {
            Ok(Ok(None)) if entry.resolves => {
                Some(Err(format!("`{op}` did not say where the path leads")))
            }
            Ok(Ok(None)) => None,
            Ok(Ok(Some(path))) if path.len() > PATH_LIMIT => {
                Some(Err(format!("`{op}` resolved to a path that is too long")))
            }
            Ok(Ok(Some(path))) if normalize_path(&path).as_ref() == Some(&path) => Some(Ok(path)),
            Ok(Ok(Some(_))) => Some(Err(format!("`{op}` resolved to a path that is not normal"))),
            Ok(Err(error)) => Some(Err(format!(
                "`{op}` could not resolve the path: {}",
                reason_of(error)
            ))),
            Err(_) => Some(Err(format!("`{op}` did not resolve the path in time"))),
        }
    }

    pub async fn answer(&self, call: &DeviceCall) -> Answer {
        let entry = match self.table.admit(call) {
            Ok(entry) => entry,
            Err(refused) => return refused,
        };
        match self.driver_of(entry).call(call).await {
            Ok(text) => Answer::Text(text),
            Err(error) => refusal(entry, error),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Text(String),
    Failed(String),
    OutOfScope { op: String, target: String },
}

pub(crate) fn refusal(entry: &Entry, error: DriverError) -> Answer {
    match error {
        DriverError::OutOfScope { target, .. } => Answer::OutOfScope {
            op: entry.spec.name.clone(),
            target: clean_target(entry.reaches_a_host(), &target),
        },
        error => Answer::Failed(reason_of(error)),
    }
}

fn reason_of(error: DriverError) -> String {
    match error {
        DriverError::OutOfScope { op, target } => {
            format!("EPERM: out of scope: {}", operation_label(&op, &target))
        }
        DriverError::UnknownOperation { op } => {
            format!("unknown device operation `{op}`")
        }
        DriverError::Transient { retry_after: None } => "the device failed temporarily".to_owned(),
        DriverError::Transient {
            retry_after: Some(wait),
        } => format!(
            "the device failed temporarily, retry in {} ms",
            wait.as_millis()
        ),
        DriverError::Unavailable => "the device is unavailable".to_owned(),
        other => match CpuError::from(other) {
            CpuError::Permanent { reason } | CpuError::PromptTooLong { reason } => reason,
            _ => "the device failed".to_owned(),
        },
    }
}

pub(crate) fn whole_text(bytes: Vec<u8>) -> Result<String, &'static str> {
    if bytes.len() > SOURCE_LIMIT {
        return Err("is larger than 1 MiB");
    }
    String::from_utf8(bytes).map_err(|_| "is not UTF-8 text")
}

fn has_prefix(op: &str) -> bool {
    op.split_once('.')
        .is_some_and(|(prefix, name)| !prefix.is_empty() && !name.is_empty())
}
