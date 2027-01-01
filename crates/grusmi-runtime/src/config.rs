use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use grusmi_abi::FILES_DRIVER;
use grusmi_abi::command::{Command, RUN_NODE, operation};
use grusmi_abi::control::is_unmapped;
use grusmi_abi::copies::COPY_NODE;
use grusmi_abi::destinations::{email, is_address};
use grusmi_abi::device::{Manifest, OpClass, name_in};
use grusmi_abi::exe::{Scope, valid_prefix};
pub use grusmi_abi::network::HTTP_DRIVER;
use grusmi_abi::network::{MAIL_DRIVER, MCP_DRIVER, network_rules};
use grusmi_abi::{
    CLI_USER, ClassSpec, Confidentiality, CoreSpec, DomainId, DriverClass, Dur, Feature, Grant,
    LockClass, NodeManifest, Policy, check_declared_path, join_with, registry::ApprovalPolicy,
    valid_class_name, valid_name,
};
use grusmi_core::{
    AUTO_REPLY, Budget, DEFAULT_CONTEXT_HIGH, DEFAULT_CONTEXT_TARGET, DEFAULT_MAX_PROCESSES,
    DEFAULT_MAX_WAITING, DomainSetup, KERNEL_SEMANTICS, Kernel, KernelConfig, LruPager, Params,
    Policies, Registry, RetrySettings,
};
use grusmi_devices::{
    CommandDriver, Copies, CopyDriver, DEFAULT_PREFIX, DeviceTable, FileDriver, InNode, NoBoxes,
    RUN_DRIVER, Runner, prefixed_files_manifest,
};
use grusmi_hal::DeviceDriver;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::commands::{BoxesFile, CommandFile, CopiesFile, check_not_run, node_commands, run_node};
use crate::mcp::{check_mcp_node, check_only_mcp};
use crate::policy::{
    ProfileFile, check_profiles, check_rule_name, profile_warnings, resolve_policy,
};
use crate::secrets::{SecretFile, check_secret_files};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetParams {
    pub soft_tokens: u64,
    pub hard_tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuspendAfter {
    Never,
    After(Dur),
}

impl Serialize for SuspendAfter {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            SuspendAfter::Never => serializer.serialize_str(NEVER),
            SuspendAfter::After(after) => after.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for SuspendAfter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Millis(u64),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Millis(millis) => Ok(SuspendAfter::After(Dur(millis))),
            Raw::Text(text) if text == NEVER => Ok(SuspendAfter::Never),
            Raw::Text(text) => Dur::parse(&text)
                .map(SuspendAfter::After)
                .map_err(serde::de::Error::custom),
        }
    }
}

const NEVER: &str = "never";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallAfter {
    Never,
    Turns(u32),
}

impl StallAfter {
    fn turns(self) -> Option<u32> {
        match self {
            StallAfter::Never => None,
            StallAfter::Turns(turns) => Some(turns),
        }
    }
}

impl Serialize for StallAfter {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            StallAfter::Never => serializer.serialize_str(NEVER),
            StallAfter::Turns(turns) => serializer.serialize_u32(*turns),
        }
    }
}

impl<'de> Deserialize<'de> for StallAfter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Turns(u32),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Turns(turns) => Ok(StallAfter::Turns(turns)),
            Raw::Text(text) if text == NEVER => Ok(StallAfter::Never),
            Raw::Text(text) => Err(serde::de::Error::custom(format!(
                "stall_after must be a number of turns or \"never\", not `{text}`"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct KernelParams {
    pub multiprogramming: usize,
    pub max_waiting: usize,
    pub quantum_turns: u32,
    pub budget: BudgetParams,
    pub max_processes: u32,
    pub suspend_after: SuspendAfter,
    pub stall_after: StallAfter,
    pub operator_timeout: SuspendAfter,
    pub context_high: Fraction,
    pub context_target: Fraction,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fraction(pub f64);

impl Eq for Fraction {}

impl KernelParams {
    fn validate(&self) -> Result<(), String> {
        if self.multiprogramming == 0 || self.quantum_turns == 0 {
            return Err("kernel multiprogramming and quantum_turns must be at least 1".to_owned());
        }
        if self.budget.soft_tokens > self.budget.hard_tokens {
            return Err("kernel soft token budget exceeds the hard budget".to_owned());
        }
        if self.max_waiting == 0 {
            return Err("kernel max_waiting must be at least 1".to_owned());
        }
        if self.max_processes == 0 {
            return Err("kernel max_processes must be at least 1".to_owned());
        }
        if self.stall_after == StallAfter::Turns(0) {
            return Err("kernel stall_after must be at least 1 turn, or \"never\"".to_owned());
        }
        let fraction = |value: Fraction| value.0 > 0.0 && value.0 <= 1.0;
        if !fraction(self.context_high)
            || !fraction(self.context_target)
            || self.context_target.0 >= self.context_high.0
        {
            return Err(
                "kernel context_target and context_high must be between 0 and 1, with context_target below context_high"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

impl Default for KernelParams {
    fn default() -> Self {
        KernelParams {
            multiprogramming: 1,
            max_waiting: DEFAULT_MAX_WAITING,
            quantum_turns: 4,
            budget: BudgetParams {
                soft_tokens: 150_000,
                hard_tokens: 200_000,
            },
            max_processes: DEFAULT_MAX_PROCESSES,
            suspend_after: SuspendAfter::After(Dur::from_mins(10)),
            stall_after: StallAfter::Turns(3),
            operator_timeout: SuspendAfter::Never,
            context_high: Fraction(DEFAULT_CONTEXT_HIGH),
            context_target: Fraction(DEFAULT_CONTEXT_TARGET),
        }
    }
}

pub const OPENAI_DRIVER: &str = "openai";

pub fn setting<'a>(node: &'a NodeManifest, key: &str) -> Option<&'a str> {
    node.settings.get(key).map(String::as_str)
}

pub(crate) fn required_setting<'a>(node: &'a NodeManifest, key: &str) -> Result<&'a str, String> {
    setting(node, key)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("node `{}` needs the setting `{key}`", node.name))
}

fn taken_prefixes(driver: &str) -> &'static [&'static str] {
    if driver == FILES_DRIVER {
        &[DEFAULT_PREFIX, HTTP_DRIVER, OPENAI_DRIVER]
    } else {
        &[DEFAULT_PREFIX]
    }
}

fn check_device_name(node: &NodeManifest) -> Result<(), String> {
    let taken = taken_prefixes(&node.driver);
    let is_usable = |name: &str| valid_prefix(name) && !taken.contains(&name);
    if node.prefix() != node.name || is_usable(&node.name) {
        return Ok(());
    }
    let named: Vec<String> = taken.iter().map(|name| format!("`{name}`")).collect();
    let instead = Some(node.name.replace('-', "_")).filter(|name| is_usable(name));
    let instead = instead.map_or_else(String::new, |name| format!("; write `{name}`"));
    Err(format!(
        "node `{}` names its operations, so its name must be a lowercase letter followed by lowercase letters, digits or `_`, not start with `sys_` and not be {}{instead}",
        node.name,
        join_with(&named, "or")
    ))
}

fn files_settings(node: &NodeManifest) -> Result<(PathBuf, bool), String> {
    let root = required_setting(node, "root")?;
    let confidential = takes_secrets(node)?.unwrap_or(true);
    Ok((PathBuf::from(root), confidential))
}

pub(crate) fn takes_secrets(node: &NodeManifest) -> Result<Option<bool>, String> {
    match setting(node, "confidential") {
        None => Ok(None),
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(other) => Err(format!(
            "node `{}`: `confidential` must be \"true\" or \"false\", not `{other}`",
            node.name
        )),
    }
}

fn check_mail_settings(node: &NodeManifest) -> Result<(), String> {
    for name in ["from", "to"] {
        let entries = setting(node, name).into_iter().flat_map(|value| {
            let entries = value.split(',').map(str::trim);
            entries.filter(move |_| !value.trim().is_empty())
        });
        if let Some(entry) = entries.into_iter().find(|entry| email(entry).is_none()) {
            return Err(format!(
                "node `{}`: the setting `{name}` has {entry:?}, which is not an email address",
                node.name
            ));
        }
    }
    takes_secrets(node).map(drop)
}

pub fn check_destinations(node: &NodeManifest, driver: &Manifest) -> Result<(), String> {
    for op in driver.ops.iter().filter(|op| op.class == OpClass::Emit) {
        for name in op.destinations.iter().filter(|name| is_address(name)) {
            let value = required_setting(node, name).map_err(|problem| {
                format!(
                    "{problem}: to whom `{}` may send, with commas between them",
                    name_in(node.prefix(), &op.name)
                )
            })?;
            let mut entries = value.split(',').map(str::trim);
            if let Some(entry) = entries.find(|entry| Scope::address(entry).is_err()) {
                return Err(format!(
                    "node `{}`: the setting `{name}` has {entry:?}, which is not a destination",
                    node.name
                ));
            }
        }
    }
    Ok(())
}

fn ceiling_of(node: &NodeManifest, confidential: bool) -> Confidentiality {
    let destination = if confidential {
        Confidentiality::Confidential
    } else {
        Confidentiality::Public
    };
    node.max_confidentiality.min(destination)
}

pub fn check_shared_folders<'a>(
    node: &NodeManifest,
    others: impl IntoIterator<Item = &'a NodeManifest>,
) -> Result<(), String> {
    let base = std::env::current_dir().unwrap_or_default();
    let level = |node: &NodeManifest| {
        files_settings(node).map(|(_, confidential)| (confidential, ceiling_of(node, confidential)))
    };
    for other in others {
        let is_another = other.name != node.name;
        if is_another && node.shares_a_folder_with(other, &base) && level(node)? != level(other)? {
            return Err(format!(
                "nodes `{}` and `{}` share a folder and have different levels: what is written through one would be read through the other as if it were its own; use the same levels or separate folders",
                node.name, other.name
            ));
        }
    }
    Ok(())
}

fn check_http_settings(node: &NodeManifest) -> Result<(), String> {
    let mut hosts = setting(node, "hosts")
        .into_iter()
        .flat_map(|hosts| hosts.split(','));
    if hosts.any(|host| host.trim().is_empty()) {
        return Err(format!("node `{}` has an empty host", node.name));
    }
    match setting(node, "timeout_secs").map(str::parse::<u64>) {
        None | Some(Ok(1..)) => Ok(()),
        Some(_) => Err(format!("node `{}` has an invalid timeout_secs", node.name)),
    }
}

fn check_core_node(node: &NodeManifest) -> Result<(), String> {
    let properties = node
        .core
        .as_ref()
        .ok_or_else(|| format!("core node `{}` needs core properties", node.name))?;
    if properties.concurrency == 0 {
        return Err(format!("core `{}` has zero concurrency", node.name));
    }
    node.core_spec()?;
    if grusmi_abi::LLM_DRIVERS.contains(&node.driver.as_str()) {
        required_setting(node, "base_url")?;
        required_setting(node, "model")?;
    }
    Ok(())
}

fn check_paths(node: &NodeManifest) -> Result<(), String> {
    node.paths
        .iter()
        .try_for_each(|path| check_declared_path(Path::new(path)))
        .map_err(|reason| format!("node `{}`: {reason}", node.name))
}

fn check_who_brings_ops(node: &NodeManifest) -> Result<(), String> {
    let brings_its_own = [FILES_DRIVER, RUN_DRIVER].contains(&node.driver.as_str());
    if node.ops.is_empty() || (node.class == DriverClass::Device && !brings_its_own) {
        return Ok(());
    }
    Err(format!("node `{}` cannot declare operations", node.name))
}

fn check_commit(node: &NodeManifest) -> Result<(), String> {
    if node.class == DriverClass::Device || node.commit.is_empty() {
        return Ok(());
    }
    Err(format!(
        "node `{}` is not a device and cannot allow operations to commit",
        node.name
    ))
}

fn check_isolation(node: &NodeManifest) -> Result<(), String> {
    if node.driver == FILES_DRIVER && !node.isolation.is_full() {
        return Err(format!(
            "node `{}` runs inside the daemon and cannot declare isolation `{}`",
            node.name,
            node.isolation.label()
        ));
    }
    Ok(())
}

pub fn check_node(node: &NodeManifest) -> Result<(), String> {
    if !valid_name(&node.name) {
        return Err(format!(
            "node name `{}` must use lowercase letters, digits, `_` or `-`",
            node.name
        ));
    }
    if node.name == COPY_NODE {
        return Err(format!(
            "node `{COPY_NODE}`: that name belongs to the copies that a job makes with Copy"
        ));
    }
    if node.driver.trim().is_empty() {
        return Err(format!("node `{}` names no driver", node.name));
    }
    check_paths(node)?;
    check_isolation(node)?;
    check_commit(node)?;
    check_who_brings_ops(node)?;
    if node.name != RUN_NODE || node.driver != RUN_DRIVER {
        check_not_run(node)?;
        check_only_mcp(node)?;
    }
    match node.class {
        DriverClass::Core => check_core_node(node)?,
        DriverClass::Device => {
            if node.core.is_some() {
                return Err(format!(
                    "node `{}` is not a core and cannot have core properties",
                    node.name
                ));
            }
            check_device_name(node)?;
            match node.driver.as_str() {
                FILES_DRIVER => drop(files_settings(node)?),
                HTTP_DRIVER => check_http_settings(node)?,
                MAIL_DRIVER => check_mail_settings(node)?,
                MCP_DRIVER => check_mcp_node(node)?,
                RUN_DRIVER => drop(node_commands(node)?),
                _ => {}
            }
        }
        DriverClass::Accelerator => {}
    }
    node.check_ops()?;
    network_rules(node).map(drop)
}

fn check_nodes(nodes: &[NodeManifest]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for node in nodes {
        check_node(node)?;
        if !seen.insert(&node.name) {
            return Err(format!("duplicate node `{}`", node.name));
        }
    }
    Ok(())
}

fn check_vocabulary(nodes: &[NodeManifest]) -> Result<(), String> {
    for node in nodes {
        if let Some(properties) = &node.core {
            Feature::check(&properties.features)
                .map_err(|error| format!("core `{}`: {error}", node.name))?;
        }
    }
    Ok(())
}

fn check_node_secrets(
    nodes: &[NodeManifest],
    secrets: &BTreeMap<String, SecretFile>,
) -> Result<(), String> {
    for node in nodes {
        if let Some(secret) = node
            .secrets
            .iter()
            .find(|secret| !secrets.contains_key(*secret))
        {
            return Err(format!(
                "node `{}` names unknown secret `{secret}`",
                node.name
            ));
        }
    }
    Ok(())
}

pub fn node_ops(node: &NodeManifest) -> Vec<String> {
    if node.class != DriverClass::Device {
        return Vec::new();
    }
    let ops = match node.driver.as_str() {
        FILES_DRIVER => prefixed_files_manifest(node.prefix(), true).ops,
        RUN_DRIVER => return node_commands(node).map_or_else(|_| Vec::new(), command_ops),
        _ => Vec::new(),
    };
    ops.into_iter().map(|op| op.name).collect()
}

fn command_ops(commands: BTreeMap<String, Command>) -> Vec<String> {
    commands.keys().map(|name| operation(name)).collect()
}

#[derive(Clone, Default)]
pub struct External {
    pub devices: BTreeMap<String, Arc<dyn DeviceDriver>>,
    pub digests: BTreeMap<String, String>,
    pub boxes: Option<Arc<dyn Runner>>,
    pub copies: Option<Arc<Copies>>,
}

pub fn build_devices(nodes: &[NodeManifest], external: &External) -> Result<DeviceTable, String> {
    let mut table = DeviceTable::new();
    for node in nodes
        .iter()
        .filter(|node| node.class == DriverClass::Device)
    {
        match node.driver.as_str() {
            FILES_DRIVER => {
                let (root, confidential) = files_settings(node)?;
                let driver = FileDriver::new(&root, confidential)?.with_prefix(node.prefix());
                let driver = match &external.copies {
                    Some(copies) => driver.with_copies(Arc::clone(copies)),
                    None => driver,
                };
                let ceiling = ceiling_of(node, confidential);
                table.register_as(&node.name, Arc::new(driver), ceiling)?;
            }
            RUN_DRIVER => {
                let boxes = external.boxes.clone();
                let runner = boxes.unwrap_or_else(|| Arc::new(NoBoxes));
                let driver = CommandDriver::new(node_commands(node)?, runner);
                let driver = match &external.copies {
                    Some(copies) => driver.with_copies(Arc::clone(copies)),
                    None => driver,
                };
                table.register_as(&node.name, Arc::new(driver), node.max_confidentiality)?;
            }
            other => {
                let driver = external.devices.get(&node.name).ok_or_else(|| {
                    format!("node `{}` has no device driver `{other}`", node.name)
                })?;
                let ceiling = if other == MAIL_DRIVER {
                    ceiling_of(node, takes_secrets(node)?.unwrap_or(false))
                } else {
                    node.max_confidentiality
                };
                let driver = InNode::new(node.prefix(), Arc::clone(driver))?;
                table.register_as(&node.name, Arc::new(driver), ceiling)?;
            }
        }
        table.identify(node);
        table.let_commit(&node.name, &node.commit)?;
        table.limit_destinations(&node.name, &node.settings);
    }
    if nodes.iter().any(|node| node.driver == FILES_DRIVER) {
        let driver = CopyDriver::new(external.copies.clone());
        table.register_as(COPY_NODE, Arc::new(driver), Confidentiality::Confidential)?;
    }
    Ok(table)
}

pub fn driver_digests(
    nodes: &[NodeManifest],
    devices: &DeviceTable,
    external: &External,
) -> BTreeMap<String, String> {
    let is_builtin = |name: &str| {
        nodes.iter().any(|node| {
            node.name == name && [FILES_DRIVER, RUN_DRIVER].contains(&node.driver.as_str())
        })
    };
    let mut digests = devices.digests();
    digests.retain(|name, _| is_builtin(name));
    digests.extend(nodes.iter().filter_map(|node| {
        let digest = external.digests.get(&node.driver)?;
        Some((node.driver.clone(), digest.clone()))
    }));
    digests
}

fn nodes_concurrency(nodes: &[NodeManifest]) -> u64 {
    nodes
        .iter()
        .filter(|node| node.class == DriverClass::Core)
        .filter_map(|node| node.core.as_ref())
        .map(|core| u64::from(core.concurrency))
        .sum()
}

pub const DAEMON_MULTIPROGRAMMING: usize = 2;

fn places_for(nodes: &[NodeManifest]) -> usize {
    let calls = usize::try_from(nodes_concurrency(nodes)).unwrap_or(usize::MAX);
    calls.saturating_add(1).max(DAEMON_MULTIPROGRAMMING)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KindFile {
    Lock,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassFile {
    pub kind: KindFile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rw: Option<bool>,
}

impl ClassFile {
    fn resolve(&self, name: &str) -> Result<ClassSpec, String> {
        if !valid_class_name(name) {
            return Err(format!(
                "invalid resource name `{name}`: use letters, digits, `_`, `-` or `.`"
            ));
        }
        let capacity = self.capacity.unwrap_or(1);
        if capacity == 0 {
            return Err(format!("resource `{name}` has zero capacity"));
        }
        Ok(ClassSpec {
            name: name.to_owned(),
            lock: match self.kind {
                KindFile::Lock => LockClass {
                    capacity,
                    rw: self.rw.unwrap_or(false),
                },
            },
        })
    }
}

fn resolve_classes(files: &BTreeMap<String, ClassFile>) -> Result<Vec<ClassSpec>, String> {
    files
        .iter()
        .map(|(name, file)| file.resolve(name))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserFile {
    pub capabilities: Vec<Grant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonFile {
    pub kernel: KernelParams,
    #[serde(default)]
    pub nodes: Vec<NodeManifest>,
    #[serde(default)]
    pub users: BTreeMap<String, UserFile>,
    #[serde(default)]
    pub resources: BTreeMap<String, ClassFile>,
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileFile>,
    #[serde(default)]
    pub secrets: BTreeMap<String, SecretFile>,
    #[serde(default)]
    pub approval: ApprovalPolicy,
    #[serde(default)]
    pub registry: RegistryFile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operators: Option<OperatorsFile>,
    #[serde(default)]
    pub boxes: BoxesFile,
    #[serde(default)]
    pub copies: CopiesFile,
    #[serde(default)]
    pub commands: BTreeMap<String, CommandFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorsFile {
    #[serde(default)]
    pub uids: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl OperatorsFile {
    fn validate(&self) -> Result<(), String> {
        let unnamed = self.group.as_deref().is_some_and(str::is_empty);
        if unnamed || self.uids.is_empty() && self.group.is_none() {
            return Err("[operators] needs a group, uids or both".to_owned());
        }
        match self.uids.iter().find(|uid| is_unmapped(**uid)) {
            Some(uid) => Err(format!(
                "[operators] uid {uid} stands for every uid this system cannot translate"
            )),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryFile {
    #[serde(default)]
    pub permissive: bool,
}

fn check_users(users: &BTreeMap<String, UserFile>) -> Result<(), String> {
    let ignored: Vec<String> = users
        .keys()
        .filter(|name| *name != CLI_USER)
        .map(|name| format!("[users.{name}]"))
        .collect();
    let have = match ignored.len() {
        0 => return Ok(()),
        1 => "has",
        _ => "have",
    };
    let sections = ignored.join(" and ");
    Err(format!(
        "{sections} {have} no effect: every job runs as the user `{CLI_USER}`; move its limits to [users.{CLI_USER}], where they apply to every program, or remove the section"
    ))
}

impl DaemonFile {
    pub fn parse(text: &str) -> Result<DaemonFile, String> {
        let mut table: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;
        let chooses_its_places = table
            .entry("kernel")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .get("multiprogramming")
            .is_some();
        let mut file: DaemonFile = table.try_into().map_err(|error| error.to_string())?;
        if !chooses_its_places {
            file.kernel.multiprogramming = places_for(&file.nodes);
        }
        file.boxes.validate()?;
        file.nodes.iter().try_for_each(check_not_run)?;
        file.nodes.extend(run_node(&file.commands)?);
        file.kernel.validate()?;
        check_nodes(&file.nodes)?;
        for (index, node) in file.nodes.iter().enumerate() {
            check_shared_folders(node, &file.nodes[index + 1..])?;
        }
        check_vocabulary(&file.nodes)?;
        if let Some(operators) = &file.operators {
            operators.validate()?;
        }
        resolve_classes(&file.resources)?;
        check_profiles(&file.profiles)?;
        check_secret_files(&file.secrets)?;
        check_node_secrets(&file.nodes, &file.secrets)?;
        check_users(&file.users)?;
        if let Some((user, profile)) = file.users.iter().find_map(|(name, user)| {
            user.profile
                .as_ref()
                .filter(|profile| !file.profiles.contains_key(*profile))
                .map(|profile| (name, profile))
        }) {
            return Err(format!(
                "user `{user}` names unknown policy profile `{profile}`"
            ));
        }
        Ok(file)
    }

    pub fn rule_warnings(&self, offered: &BTreeSet<String>) -> Vec<String> {
        profile_warnings(&self.profiles, offered)
    }

    pub fn check_rule_names(
        &self,
        node: &NodeManifest,
        driver: &Manifest,
        offered: &BTreeSet<String>,
    ) -> Result<(), String> {
        let named = driver.in_node(node.prefix())?;
        let mut names = driver.ops.iter().zip(&named.ops);
        names.try_for_each(|(own, shown)| {
            if own.name == shown.name || offered.contains(&own.name) {
                return Ok(());
            }
            check_rule_name(&self.profiles, &node.name, &own.name, &shown.name)
        })
    }

    pub fn user_policy(&self, user: &str) -> Result<Policy, String> {
        let profile = self
            .users
            .get(user)
            .and_then(|user| user.profile.as_deref());
        resolve_policy(&self.profiles, profile)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalConfig {
    pub epoch_ms: u64,
    #[serde(default = "first_semantics")]
    pub semantics: u32,
    pub kernel: KernelParams,
    pub nodes: Vec<NodeManifest>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub users: BTreeMap<String, Vec<Grant>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub classes: Vec<ClassSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub driver_digests: BTreeMap<String, String>,
}

fn first_semantics() -> u32 {
    1
}

impl WalConfig {
    pub fn new(file: &DaemonFile, epoch_ms: u64, external: &External) -> Result<WalConfig, String> {
        let devices = build_devices(&file.nodes, external)?;
        WalConfig::with_devices(file, epoch_ms, &devices, external)
    }

    pub fn with_devices(
        file: &DaemonFile,
        epoch_ms: u64,
        devices: &DeviceTable,
        external: &External,
    ) -> Result<WalConfig, String> {
        Ok(WalConfig {
            epoch_ms,
            semantics: KERNEL_SEMANTICS,
            kernel: file.kernel,
            nodes: file.nodes.clone(),
            users: file
                .users
                .iter()
                .map(|(name, user)| (name.clone(), user.capabilities.clone()))
                .collect(),
            classes: resolve_classes(&file.resources)?,
            driver_digests: driver_digests(&file.nodes, devices, external),
        })
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string(self).map_err(|error| error.to_string())
    }

    pub fn from_toml(text: &str) -> Result<WalConfig, String> {
        let table: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;
        let semantics = table
            .get("semantics")
            .and_then(toml::Value::as_integer)
            .unwrap_or(i64::from(first_semantics()));
        if semantics != i64::from(KERNEL_SEMANTICS) {
            return Err(format!(
                "the log uses kernel semantics {semantics} but this build has kernel semantics {KERNEL_SEMANTICS}"
            ));
        }
        let config: WalConfig = table.try_into().map_err(|error| error.to_string())?;
        config.kernel.validate()?;
        check_nodes(&config.nodes)?;
        Ok(config)
    }

    pub fn same_setup(&self, other: &WalConfig) -> bool {
        self.kernel == other.kernel
            && self.nodes == other.nodes
            && self.users == other.users
            && self.classes == other.classes
            && self.driver_digests == other.driver_digests
    }

    pub fn concurrency(&self) -> u64 {
        nodes_concurrency(&self.nodes)
    }

    pub fn build_kernel(&self, registry: &Registry) -> Result<Kernel, String> {
        self.build_kernel_with_devices(registry, &DeviceTable::new())
    }

    pub fn build_kernel_with_devices(
        &self,
        registry: &Registry,
        devices: &DeviceTable,
    ) -> Result<Kernel, String> {
        build_kernel_with(
            self.kernel,
            &self.nodes,
            &self.classes,
            &self.users,
            registry,
            devices,
        )
    }
}

fn build_kernel_with(
    kernel: KernelParams,
    nodes: &[NodeManifest],
    classes: &[ClassSpec],
    users: &BTreeMap<String, Vec<Grant>>,
    registry: &Registry,
    devices: &DeviceTable,
) -> Result<Kernel, String> {
    let specs = nodes
        .iter()
        .filter(|node| node.class == DriverClass::Core)
        .map(NodeManifest::core_spec)
        .collect::<Result<Vec<CoreSpec>, String>>()?;
    let quantum = Params::from([("quantum".to_owned(), kernel.quantum_turns.to_string())]);
    let setup = KernelConfig {
        multiprogramming: kernel.multiprogramming,
        max_waiting: kernel.max_waiting,
        max_processes: kernel.max_processes,
        counts_blocked: false,
        budget: Budget {
            soft_tokens: kernel.budget.soft_tokens,
            hard_tokens: kernel.budget.hard_tokens,
        },
        retry: RetrySettings::default(),
        cores: specs.clone(),
        tools: devices.tool_infos(),
        classes: classes.to_vec(),
        users: users.clone(),
        stall_after: kernel.stall_after.turns(),
        operator_timeout: match kernel.operator_timeout {
            SuspendAfter::Never => None,
            SuspendAfter::After(after) => Some(after),
        },
        operator_default: AUTO_REPLY.to_owned(),
        context_high: kernel.context_high.0,
        context_target: kernel.context_target.0,
    };
    let swapper = match kernel.suspend_after {
        SuspendAfter::Never => registry.swapper(NEVER, &Params::new())?,
        SuspendAfter::After(after) => registry.swapper(
            "threshold",
            &Params::from([("after".to_owned(), format!("{}ms", after.as_millis()))]),
        )?,
    };
    let policies = Policies {
        admission: registry.admission("fifo", &Params::new())?,
        swapper,
        domain_select: registry.domain_select("cheapest", &Params::new())?,
        domains: vec![DomainSetup {
            id: DomainId::new("default"),
            cores: specs.iter().map(|spec| spec.id.clone()).collect(),
            dispatch: registry.dispatch("round_robin", &quantum)?,
            placement: registry.placement("cheapest", &Params::new())?,
        }],
        pager: Box::new(LruPager),
    };
    Kernel::new(setup, policies)
}
