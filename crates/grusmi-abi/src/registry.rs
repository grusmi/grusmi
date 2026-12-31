use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::control::Client;
use crate::device::Manifest;
use crate::{FileFence, NodeManifest};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Approved,
    Revoked,
    Tampered,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Approved => "approved",
            Status::Revoked => "revoked",
            Status::Tampered => "tampered",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Config,
    Grusmi,
}

impl Channel {
    pub fn label(self) -> &'static str {
        match self {
            Channel::Config => "config",
            Channel::Grusmi => "grusmi",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub channel: Channel,
    pub client: Client,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Driver,
    Node,
    Program,
}

impl RequestKind {
    pub fn label(self) -> &'static str {
        match self {
            RequestKind::Driver => "driver",
            RequestKind::Node => "node",
            RequestKind::Program => "program",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub kind: RequestKind,
    pub name: String,
    pub digest: String,
    pub previous_digest: Option<String>,
    pub requested_by: Client,
    pub created_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriverEntry {
    pub name: String,
    pub manifest: Manifest,
    pub binary: String,
    pub files: Vec<FileEntry>,
    pub tree_digest: String,
    pub state: Status,
    pub approved_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<ApprovedDriver>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovedDriver {
    pub manifest: Manifest,
    pub files: Vec<FileEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeEntry {
    pub manifest: NodeManifest,
    pub digest: String,
    pub state: Status,
    pub approved_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<NodeManifest>,
    #[serde(default = "grusmi_channel")]
    pub origin: Channel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<ProcessView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverState {
    Idle,
    Starting,
    Ready,
    Waiting,
    Degraded,
    Stopped,
}

impl DriverState {
    pub fn label(self) -> &'static str {
        match self {
            DriverState::Idle => "not started",
            DriverState::Starting => "starting",
            DriverState::Ready => "ready",
            DriverState::Waiting => "waiting",
            DriverState::Degraded => "degraded",
            DriverState::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessView {
    pub state: DriverState,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<FileFence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn grusmi_channel() -> Channel {
    Channel::Grusmi
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Builtin {
    pub name: String,
    pub digest: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RegistryView {
    pub builtin: Vec<Builtin>,
    pub drivers: Vec<DriverEntry>,
    pub nodes: Vec<NodeEntry>,
    pub requests: Vec<Request>,
    pub revoked: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taint: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLine {
    pub ts_ms: u64,
    pub event: String,
    pub channel: Option<Channel>,
    pub client: Option<Client>,
    pub kind: Option<RequestKind>,
    pub name: Option<String>,
    pub digest: String,
    pub request: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taint: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalPolicy {
    pub channels: BTreeMap<Channel, BTreeSet<RequestKind>>,
}

impl Default for ApprovalPolicy {
    fn default() -> Self {
        ApprovalPolicy {
            channels: BTreeMap::from([
                (Channel::Config, BTreeSet::from([RequestKind::Node])),
                (
                    Channel::Grusmi,
                    BTreeSet::from([RequestKind::Driver, RequestKind::Node, RequestKind::Program]),
                ),
            ]),
        }
    }
}

impl ApprovalPolicy {
    pub fn allows(&self, channel: Channel, kind: RequestKind) -> bool {
        self.channels
            .get(&channel)
            .is_some_and(|kinds| kinds.contains(&kind))
    }
}
