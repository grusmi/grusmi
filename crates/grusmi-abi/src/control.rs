use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::exe::Input;
use crate::review::Review;
use crate::schedule::Pausing;
use crate::session::Wanted;
use crate::{
    ActionOutcome, Block, Budget, Confidentiality, CoreId, CoreSize, Isolation, Item, JobBlock,
    JobId, LineTable, NodeManifest, PackageContents, Permission, Pid,
};

pub const PARSE_ERROR: i64 = -32_700;
pub const INVALID_REQUEST: i64 = -32_600;
pub const METHOD_NOT_FOUND: i64 = -32_601;
pub const INVALID_PARAMS: i64 = -32_602;
pub const INTERNAL_ERROR: i64 = -32_603;
pub const NO_SUCH_JOB: i64 = -32_001;
pub const NOT_WAITING: i64 = -32_002;
pub const REJECTED: i64 = -32_003;
pub const NO_SUCH_NOTE: i64 = -32_004;
pub const NOT_FOUND: i64 = -32_005;
pub const NO_NODE: i64 = -32_006;
pub const DIGEST_MISMATCH: i64 = -32_007;
pub const INVALID_INPUT: i64 = -32_008;
pub const OBSERVER_BEHIND: i64 = -32_009;
pub const NOT_OPERATOR: i64 = -32_010;
pub const SOCKET_PATH_LIMIT: usize = 107;
pub const SYSTEM_SOCKET: &str = "/run/grusmi/grusmi.sock";
pub const SYSTEM_API_SOCKET: &str = "/run/grusmi/grusmi-api.sock";
pub const API_SOCKET_NAME: &str = "grusmi-api.sock";
const SOCKET_NAME: &str = "grusmi.sock";
const USER_FOLDER: &str = "grusmi";
pub const SHARE_COMMAND: &str = "grusmi daemon share";
pub const STATE_LOCK: &str = "daemon.lock";

const OVERFLOW_UID: u32 = 65_534;

pub fn is_unmapped(uid: u32) -> bool {
    uid == OVERFLOW_UID || uid == u32::MAX
}

const METHODS: [&str; 40] = [
    "ps",
    "reply",
    "kill",
    "trace",
    "attach",
    "watch",
    "approve",
    "notes",
    "note",
    "program_check",
    "program_install",
    "program_remove",
    "allow",
    "programs",
    "driver_install",
    "driver_remove",
    "node_add",
    "node_survey",
    "node_remove",
    "requests",
    "request_approve",
    "request_deny",
    "revoke",
    "registry",
    "run_program",
    "inbox",
    "isolation",
    "commands",
    "schedule_add",
    "schedules",
    "schedule_pause",
    "schedule_resume",
    "schedule_remove",
    "session_look",
    "session_begin",
    "session_finish",
    "session_keep",
    "session_renew",
    "session_end",
    "sessions",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Call {
    Ps,
    Reply {
        job: JobId,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<Pid>,
        #[serde(default)]
        public: bool,
    },
    Kill {
        job: JobId,
    },
    Trace {
        job: JobId,
    },
    Attach {
        job: JobId,
    },
    Watch,
    Approve {
        job: JobId,
        pid: Pid,
        request: String,
        call: String,
        #[serde(default)]
        deny: bool,
    },
    Notes,
    Note {
        id: String,
    },
    ProgramInstall {
        source: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        parts: BTreeMap<String, String>,
        #[serde(default)]
        approve: Option<String>,
    },
    ProgramCheck {
        source: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        parts: BTreeMap<String, String>,
    },
    ProgramRemove {
        name: String,
    },
    Allow {
        program: String,
        uid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exe: Option<String>,
        #[serde(default)]
        access: Access,
    },
    Programs,
    DriverInstall {
        package: PackageContents,
        #[serde(default)]
        approve: Option<String>,
    },
    DriverRemove {
        name: String,
    },
    NodeAdd {
        manifest: Box<NodeManifest>,
        #[serde(default)]
        approve: Option<String>,
    },
    NodeSurvey {
        manifest: Box<NodeManifest>,
        #[serde(default)]
        approve: Option<String>,
    },
    NodeRemove {
        name: String,
    },
    Requests,
    RequestApprove {
        id: String,
        digest: String,
    },
    RequestDeny {
        id: String,
    },
    Revoke {
        digest: String,
    },
    Registry,
    RunProgram {
        name: String,
        #[serde(default)]
        digest: Option<String>,
        #[serde(default)]
        arguments: BTreeMap<String, String>,
        #[serde(default)]
        confidential: Vec<String>,
        #[serde(default)]
        request_id: Option<String>,
    },
    Inbox,
    Isolation,
    Commands,
    ScheduleAdd {
        program: String,
        every: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        zone: Option<String>,
        #[serde(default)]
        arguments: BTreeMap<String, String>,
    },
    Schedules,
    SchedulePause {
        name: String,
    },
    ScheduleResume {
        name: String,
    },
    ScheduleRemove {
        name: String,
    },
    SessionLook {
        wanted: Box<Wanted>,
        #[serde(default)]
        accepted: Vec<String>,
    },
    SessionBegin {
        name: String,
        digest: String,
        port: u16,
    },
    SessionFinish {
        name: String,
        answer: String,
    },
    SessionKeep {
        name: String,
        digest: String,
        keep: bool,
    },
    SessionRenew {
        name: String,
    },
    SessionEnd {
        name: String,
    },
    Sessions,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandReport {
    pub name: String,
    pub image: String,
    pub has_image: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoxTrial {
    Works,
    Busy,
    Fails(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandsReport {
    pub commands: Vec<CommandReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boxes: Option<BoxTrial>,
}

impl Call {
    pub fn needs_identity(&self) -> bool {
        matches!(
            self,
            Call::ProgramInstall { .. }
                | Call::ProgramCheck { .. }
                | Call::ProgramRemove { .. }
                | Call::DriverInstall { .. }
                | Call::DriverRemove { .. }
                | Call::NodeAdd { .. }
                | Call::NodeSurvey { .. }
                | Call::NodeRemove { .. }
                | Call::Requests
                | Call::RequestApprove { .. }
                | Call::RequestDeny { .. }
                | Call::Revoke { .. }
                | Call::Registry
                | Call::RunProgram { .. }
                | Call::Inbox
                | Call::ScheduleAdd { .. }
                | Call::Schedules
                | Call::SchedulePause { .. }
                | Call::ScheduleResume { .. }
                | Call::ScheduleRemove { .. }
                | Call::SessionLook { .. }
                | Call::SessionBegin { .. }
                | Call::SessionFinish { .. }
                | Call::SessionKeep { .. }
                | Call::SessionRenew { .. }
                | Call::SessionEnd { .. }
                | Call::Sessions
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> RpcError {
        RpcError {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Result(Value),
    Error(RpcError),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(flatten)]
    pub outcome: Outcome,
}

impl Response {
    pub fn result(id: u64, value: Value) -> Response {
        Response {
            jsonrpc: "2.0".to_owned(),
            id: json!(id),
            outcome: Outcome::Result(value),
        }
    }

    pub fn error(id: Value, error: RpcError) -> Response {
        Response {
            jsonrpc: "2.0".to_owned(),
            id,
            outcome: Outcome::Error(error),
        }
    }

    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: u64,
    pub call: Call,
}

fn invalid(id: Value, message: impl Into<String>) -> Response {
    Response::error(id, RpcError::new(INVALID_REQUEST, message))
}

impl Request {
    pub fn to_line(&self) -> String {
        let mut value = serde_json::to_value(&self.call).unwrap_or_default();
        if let Value::Object(object) = &mut value {
            object.insert("jsonrpc".to_owned(), json!("2.0"));
            object.insert("id".to_owned(), json!(self.id));
        }
        value.to_string()
    }

    pub fn parse(line: &str) -> Result<Request, Response> {
        let value: Value = serde_json::from_str(line).map_err(|error| {
            Response::error(
                Value::Null,
                RpcError::new(PARSE_ERROR, format!("invalid JSON: {error}")),
            )
        })?;
        let Value::Object(object) = value else {
            return Err(invalid(Value::Null, "a request must be a JSON object"));
        };
        let id_value = object.get("id").cloned().unwrap_or(Value::Null);
        let Some(id) = id_value.as_u64() else {
            return Err(invalid(id_value, "a request needs a numeric id"));
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(invalid(id_value, "the jsonrpc version must be \"2.0\""));
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return Err(invalid(id_value, "a request needs a method"));
        };
        if !METHODS.contains(&method) {
            return Err(Response::error(
                id_value,
                RpcError::new(METHOD_NOT_FOUND, format!("unknown method `{method}`")),
            ));
        }
        let mut call = Map::new();
        call.insert("method".to_owned(), json!(method));
        if let Some(params) = object.get("params").filter(|params| !params.is_null())
            && method != "ps"
            && method != "watch"
            && method != "notes"
            && method != "programs"
            && method != "requests"
            && method != "registry"
            && method != "inbox"
            && method != "isolation"
            && method != "commands"
            && method != "schedules"
            && method != "sessions"
        {
            call.insert("params".to_owned(), params.clone());
        }
        serde_json::from_value(Value::Object(call))
            .map(|call| Request { id, call })
            .map_err(|error| {
                Response::error(
                    id_value,
                    RpcError::new(
                        INVALID_PARAMS,
                        format!("invalid params for `{method}`: {error}"),
                    ),
                )
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum JobEvent {
    TurnStarted {
        job: JobId,
        core: CoreId,
    },
    ToolStarted {
        job: JobId,
        tool: String,
    },
    ToolFinished {
        job: JobId,
        tool: String,
    },
    Question {
        job: JobId,
        pid: Pid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
        question: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        public_only: bool,
    },
    Approval {
        job: JobId,
        pid: Pid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
        request: String,
        call: String,
        #[serde(default)]
        operation: String,
        #[serde(default)]
        confidentiality: Confidentiality,
    },
    Resolved {
        job: JobId,
        id: String,
    },
    InstructionStarted {
        job: JobId,
        line: u32,
        pid: Pid,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
    },
    LoopAdvanced {
        job: JobId,
        line: u32,
        text: String,
        done: u32,
        total: u32,
    },
    InstructionEnded {
        job: JobId,
        line: u32,
        pid: Pid,
        ok: bool,
        core: Option<CoreId>,
        elapsed_ms: u64,
        cost_micros: u64,
        excerpt: String,
        confidential: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
    },
    ScopeDenied {
        job: JobId,
        pid: Pid,
        line: Option<u32>,
        op: String,
        target: String,
        #[serde(default)]
        confidentiality: Confidentiality,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
    },
    Blocked {
        job: JobId,
        pid: Pid,
        line: Option<u32>,
        block: Block,
        #[serde(default)]
        confidentiality: Confidentiality,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
    },
    ActionStarted {
        job: JobId,
        pid: Pid,
        line: Option<u32>,
        op: String,
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<u32>,
        confidentiality: Confidentiality,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
    },
    ActionEnded {
        job: JobId,
        pid: Pid,
        line: Option<u32>,
        op: String,
        target: String,
        outcome: ActionOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<u32>,
        confidentiality: Confidentiality,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
    },
    Migrated {
        job: JobId,
        pid: Pid,
        line: Option<u32>,
        from: CoreId,
        to: CoreId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
    },
    Told {
        job: JobId,
        line: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<Pid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
        text: String,
        confidential: bool,
    },
    ServerStartedAgain {
        job: JobId,
        node: String,
    },
}

impl JobEvent {
    pub fn to_line(&self) -> String {
        PlacedEvent::from(self.clone()).to_line()
    }

    pub fn confidentiality(&self) -> Confidentiality {
        match self {
            JobEvent::ScopeDenied {
                confidentiality, ..
            }
            | JobEvent::Blocked {
                confidentiality, ..
            }
            | JobEvent::ActionStarted {
                confidentiality, ..
            }
            | JobEvent::ActionEnded {
                confidentiality, ..
            }
            | JobEvent::Approval {
                confidentiality, ..
            } => *confidentiality,
            JobEvent::InstructionEnded {
                confidential: false,
                ..
            }
            | JobEvent::Told {
                confidential: false,
                ..
            }
            | JobEvent::ServerStartedAgain { .. } => Confidentiality::Public,
            _ => Confidentiality::Confidential,
        }
    }

    pub fn job(&self) -> JobId {
        match self {
            JobEvent::TurnStarted { job, .. }
            | JobEvent::ToolStarted { job, .. }
            | JobEvent::ToolFinished { job, .. }
            | JobEvent::Question { job, .. }
            | JobEvent::Approval { job, .. }
            | JobEvent::Resolved { job, .. }
            | JobEvent::InstructionStarted { job, .. }
            | JobEvent::LoopAdvanced { job, .. }
            | JobEvent::InstructionEnded { job, .. }
            | JobEvent::ScopeDenied { job, .. }
            | JobEvent::Blocked { job, .. }
            | JobEvent::ActionStarted { job, .. }
            | JobEvent::ActionEnded { job, .. }
            | JobEvent::Migrated { job, .. }
            | JobEvent::Told { job, .. }
            | JobEvent::ServerStartedAgain { job, .. } => *job,
        }
    }

    pub fn line(&self) -> Option<u32> {
        match self {
            JobEvent::InstructionStarted { line, .. }
            | JobEvent::LoopAdvanced { line, .. }
            | JobEvent::InstructionEnded { line, .. }
            | JobEvent::Told { line, .. } => Some(*line),
            JobEvent::ScopeDenied { line, .. }
            | JobEvent::Blocked { line, .. }
            | JobEvent::ActionStarted { line, .. }
            | JobEvent::ActionEnded { line, .. }
            | JobEvent::Migrated { line, .. } => *line,
            JobEvent::TurnStarted { .. }
            | JobEvent::ToolStarted { .. }
            | JobEvent::ToolFinished { .. }
            | JobEvent::Question { .. }
            | JobEvent::Approval { .. }
            | JobEvent::Resolved { .. }
            | JobEvent::ServerStartedAgain { .. } => None,
        }
    }
}

impl From<JobEvent> for PlacedEvent {
    fn from(event: JobEvent) -> PlacedEvent {
        PlacedEvent { event, place: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacedEvent {
    #[serde(flatten)]
    pub event: JobEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
}

impl PlacedEvent {
    pub fn new(event: JobEvent, table: &LineTable) -> PlacedEvent {
        PlacedEvent {
            place: event.line().and_then(|line| table.place(line)),
            event,
        }
    }

    pub fn to_line(&self) -> String {
        json!({ "jsonrpc": "2.0", "method": "event", "params": self }).to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WatchEvent {
    Admitted {
        job: JobId,
        title: String,
    },
    Question {
        job: JobId,
        pid: Pid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
        question: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        public_only: bool,
    },
    Suspended {
        job: JobId,
        pid: Pid,
    },
    Resumed {
        job: JobId,
        pid: Pid,
    },
    BudgetWarned {
        job: JobId,
    },
    Stalled {
        job: JobId,
        pid: Pid,
    },
    Approval {
        job: JobId,
        pid: Pid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
        request: String,
        call: String,
    },
    Leak {
        job: JobId,
        tool: String,
    },
    Finished {
        job: JobId,
        ok: bool,
        tokens: u64,
        calls: u64,
        cost_micros: u64,
    },
}

impl WatchEvent {
    pub fn job(&self) -> JobId {
        match self {
            WatchEvent::Admitted { job, .. }
            | WatchEvent::Question { job, .. }
            | WatchEvent::Suspended { job, .. }
            | WatchEvent::Resumed { job, .. }
            | WatchEvent::BudgetWarned { job }
            | WatchEvent::Stalled { job, .. }
            | WatchEvent::Approval { job, .. }
            | WatchEvent::Leak { job, .. }
            | WatchEvent::Finished { job, .. } => *job,
        }
    }

    pub fn to_line(&self) -> String {
        json!({ "jsonrpc": "2.0", "method": WATCH_EVENT, "params": self }).to_string()
    }
}

const WATCH_EVENT: &str = "watch_event";

#[derive(Clone, Debug, PartialEq)]
pub enum ServerLine {
    Response(Response),
    Event(PlacedEvent),
    Watch(WatchEvent),
}

impl ServerLine {
    pub fn parse(line: &str) -> Result<ServerLine, String> {
        let value: Value =
            serde_json::from_str(line).map_err(|error| format!("invalid JSON: {error}"))?;
        let params = || value.get("params").cloned().unwrap_or(Value::Null);
        match value.get("method").and_then(Value::as_str) {
            Some("event") => {
                return serde_json::from_value(params())
                    .map(ServerLine::Event)
                    .map_err(|error| format!("invalid event: {error}"));
            }
            Some(WATCH_EVENT) => {
                return serde_json::from_value(params())
                    .map(ServerLine::Watch)
                    .map_err(|error| format!("invalid watch event: {error}"));
            }
            _ => {}
        }
        serde_json::from_value(value)
            .map(ServerLine::Response)
            .map_err(|error| format!("invalid response: {error}"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Client {
    pub uid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
}

impl Client {
    pub fn covers(&self, peer: &Client) -> bool {
        self.uid == peer.uid && (self.exe.is_none() || self.exe == peer.exe)
    }

    pub fn is_same_owner(&self, other: &Client) -> bool {
        self == other
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Describe,
    #[default]
    Launch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permit {
    #[serde(flatten)]
    pub client: Client,
    #[serde(default)]
    pub access: Access,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramState {
    Approved,
    Pending,
    Stale,
}

impl ProgramState {
    pub fn label(self) -> &'static str {
        match self {
            ProgramState::Approved => "approved",
            ProgramState::Pending => "pending",
            ProgramState::Stale => "stale",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launched {
    pub job: JobId,
    pub program: String,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub name: String,
    pub digest: String,
    pub can: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    pub state: ProgramState,
    #[serde(default)]
    pub request: Option<String>,
    #[serde(default)]
    pub previous_can: Option<Vec<String>>,
    #[serde(default)]
    pub pending_digest: Option<String>,
    #[serde(default)]
    pub unoffered: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_review: Option<Review>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pauses: Vec<Pausing>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramRow {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<Input>,
    pub digest: String,
    pub can: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    pub allowed: Vec<Client>,
    #[serde(default)]
    pub readers: Vec<Client>,
    pub state: ProgramState,
    #[serde(default)]
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pauses: Vec<Pausing>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRemoved {
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRow {
    pub job: JobId,
    pub title: String,
    pub state: String,
    pub core: Option<CoreId>,
    pub tokens: u64,
    pub age_ms: u64,
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
    #[serde(default)]
    pub warned: bool,
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub cost_micros: u64,
    #[serde(default)]
    pub stalled: bool,
    #[serde(default)]
    pub faults: u64,
    #[serde(default)]
    pub turns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceRow {
    pub class: String,
    #[serde(default)]
    pub holders: Vec<JobId>,
    #[serde(default)]
    pub waiters: Vec<JobId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRow {
    pub pid: Pid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ppid: Option<Pid>,
    pub job: JobId,
    pub kind: String,
    pub state: String,
    pub tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteRow {
    pub id: String,
    pub job: JobId,
    pub pid: Pid,
    pub program: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<u32>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoreRow {
    pub id: CoreId,
    pub size: CoreSize,
    pub online: bool,
    pub in_flight: u32,
    pub concurrency: u32,
    pub context_window: u64,
    pub input_cost: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PsResult {
    pub jobs: Vec<JobRow>,
    #[serde(default)]
    pub resources: Vec<ResourceRow>,
    #[serde(default)]
    pub processes: Vec<ProcessRow>,
    #[serde(default)]
    pub cores: Vec<CoreRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taint: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operators: Option<OperatorsReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorsReport {
    #[serde(default)]
    pub uids: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Done,
    Failed,
    Killed,
    Lost,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSummary {
    pub job: JobId,
    pub status: JobStatus,
    pub failure: Option<String>,
    pub dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<JobBlock>,
    #[serde(default = "unless_stated")]
    pub confidential_failure: bool,
}

fn unless_stated() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeReport {
    pub name: String,
    pub driver: String,
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "Isolation::is_full")]
    pub isolation: Isolation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretReport {
    pub name: String,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigReport {
    pub nodes: Vec<NodeReport>,
    pub secrets: Vec<SecretReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_folders: Vec<(String, String)>,
}

pub fn config_path(config_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let base = match (config_home, home) {
        (Some(config_home), _) => config_home.to_path_buf(),
        (None, Some(home)) => home.join(".config"),
        (None, None) => return None,
    };
    Some(base.join(USER_FOLDER).join("daemon.toml"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub state_dir: PathBuf,
    pub socket: PathBuf,
    pub api_socket: PathBuf,
}

impl Paths {
    pub fn resolve(
        data_home: Option<&Path>,
        runtime_dir: Option<&Path>,
        home: Option<&Path>,
    ) -> Result<Paths, String> {
        let data_home = match (data_home, home) {
            (Some(data_home), _) => data_home.to_path_buf(),
            (None, Some(home)) => home.join(".local").join("share"),
            (None, None) => return Err("neither XDG_DATA_HOME nor HOME is set".to_owned()),
        };
        let state_dir = data_home.join(USER_FOLDER);
        Ok(Paths::of_state(state_dir, runtime_dir))
    }

    pub fn of_state(state_dir: PathBuf, runtime_dir: Option<&Path>) -> Paths {
        let sockets_dir =
            runtime_dir.map_or_else(|| state_dir.clone(), |dir| dir.join(USER_FOLDER));
        Paths {
            socket: sockets_dir.join(SOCKET_NAME),
            api_socket: sockets_dir.join(API_SOCKET_NAME),
            state_dir,
        }
    }

    pub fn from_env() -> Result<Paths, String> {
        let variable = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Paths::resolve(
            variable("XDG_DATA_HOME").as_deref(),
            variable("XDG_RUNTIME_DIR").as_deref(),
            variable("HOME").as_deref(),
        )
    }
}
