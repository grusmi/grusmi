use std::collections::BTreeMap;

use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::{
    Action, Confidentiality, CoreId, CpuError, CpuRequest, CpuResponse, DomainId, Feature, Grant,
    Item, JobId, Operation, Pid, Policy, Prefer, TimerId, Trust, Ts, TurnId, Usage,
    exe::Executable, exe::Scope, origin::Taint,
};

pub const CLI_USER: &str = "cli";

fn cli_user() -> String {
    CLI_USER.to_owned()
}

fn is_cli(user: &str) -> bool {
    user == CLI_USER
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub soft_tokens: u64,
    pub hard_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    pub executable: Box<Executable>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub arguments: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confidential: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<Policy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_processes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<Grant>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<Feature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer: Option<Prefer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidentiality: Option<Confidentiality>,
    #[serde(default = "cli_user", skip_serializing_if = "is_cli")]
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system_prompt: String,
}

impl JobSpec {
    pub fn new(executable: Executable) -> JobSpec {
        JobSpec {
            executable: Box::new(executable),
            arguments: BTreeMap::new(),
            confidential: Vec::new(),
            notes: Vec::new(),
            policy: None,
            budget: None,
            max_processes: None,
            capabilities: None,
            requires: Vec::new(),
            prefer: None,
            confidentiality: None,
            user: cli_user(),
            owner: None,
            system_prompt: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloneMode {
    Thread,
    Fork,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExternalEvent {
    OperatorReply {
        text: String,
        #[serde(default)]
        confidentiality: Confidentiality,
    },
}

fn by_position<'de, D: Deserializer<'de>>(source: D) -> Result<BTreeMap<u32, String>, D::Error> {
    BTreeMap::<String, String>::deserialize(source)?
        .into_iter()
        .map(|(position, path)| Ok((position.parse().map_err(D::Error::custom)?, path)))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    JobSubmitted {
        job: JobId,
        job_spec: Box<JobSpec>,
    },
    TurnCompleted {
        pid: Pid,
        turn: TurnId,
        response: CpuResponse,
        #[serde(
            default,
            skip_serializing_if = "BTreeMap::is_empty",
            deserialize_with = "by_position"
        )]
        resolved: BTreeMap<u32, String>,
        #[serde(
            default,
            skip_serializing_if = "BTreeMap::is_empty",
            deserialize_with = "by_position"
        )]
        unresolved: BTreeMap<u32, String>,
    },
    TurnFailed {
        pid: Pid,
        turn: TurnId,
        error: CpuError,
    },
    ActionResolved {
        pid: Pid,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unresolved: Option<String>,
    },
    ToolCompleted {
        pid: Pid,
        call_id: String,
        output: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        failed: bool,
    },
    ToolOutOfScope {
        pid: Pid,
        call_id: String,
        op: String,
        target: String,
    },
    ToolInterrupted {
        pid: Pid,
        call_id: String,
        call_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved: Option<String>,
    },
    External {
        pid: Pid,
        event: ExternalEvent,
    },
    TimerFired {
        timer: TimerId,
    },
    CoreStatus {
        core: CoreId,
        online: bool,
    },
    KillJob {
        job: JobId,
    },
    Approval {
        pid: Pid,
        call_id: String,
        allow: bool,
    },
    NoteWritten {
        pid: Pid,
        call_id: String,
        note: String,
    },
    NodeSealed {
        node: String,
    },
    ServerStarted {
        job: JobId,
        node: String,
    },
}

impl Input {
    pub fn kind(&self) -> &'static str {
        match self {
            Input::JobSubmitted { .. } => "job_submitted",
            Input::TurnCompleted { .. } => "turn_completed",
            Input::TurnFailed { .. } => "turn_failed",
            Input::ActionResolved { .. } => "action_resolved",
            Input::ToolCompleted { .. } => "tool_completed",
            Input::ToolOutOfScope { .. } => "tool_out_of_scope",
            Input::ToolInterrupted { .. } => "tool_interrupted",
            Input::External { .. } => "external",
            Input::TimerFired { .. } => "timer_fired",
            Input::CoreStatus { .. } => "core_status",
            Input::KillJob { .. } => "kill_job",
            Input::Approval { .. } => "approval",
            Input::NoteWritten { .. } => "note_written",
            Input::NodeSealed { .. } => "node_sealed",
            Input::ServerStarted { .. } => "server_started",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Output {
    InvokeCpu {
        pid: Pid,
        turn: TurnId,
        core: CoreId,
        request: CpuRequest,
    },
    ResolveAction {
        pid: Pid,
        call_id: String,
        tool: String,
        arguments: Value,
    },
    RunTool {
        pid: Pid,
        call_id: String,
        #[serde(default)]
        call_seq: u64,
        tool: String,
        arguments: Value,
        #[serde(default)]
        confidentiality: Confidentiality,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scope: Vec<Scope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        image: bool,
    },
    AskOperator {
        pid: Pid,
        question: String,
    },
    AskApproval {
        pid: Pid,
        call_id: String,
        operation: Operation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupted: bool,
        #[serde(default)]
        confidentiality: Confidentiality,
    },
    SetTimer {
        timer: TimerId,
        at: Ts,
    },
    CancelTimer {
        timer: TimerId,
    },
    WriteNote {
        pid: Pid,
        call_id: String,
        note: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    Calling { core: CoreId },
    Resolving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    Tool,
    Operator,
    Resource,
    Child,
    Pipe,
    Approval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailReason {
    NoCapableCore,
    BudgetExceeded,
    RetriesExhausted,
    Permanent,
    Killed,
    ContextExceeded { tokens: u64 },
    Stalled,
    NoPermittedCore,
    ReplyNotPermitted,
    ResultRejected,
    ActionsSpent { actions: u32 },
    MinutesSpent { minutes: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockCause {
    Scope,
    Leak,
    Policy,
    Grant,
}

impl BlockCause {
    pub fn describe(self) -> &'static str {
        match self {
            BlockCause::Scope => "out of scope",
            BlockCause::Leak => "confidential data",
            BlockCause::Policy => "denied by policy",
            BlockCause::Grant => "not declared",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionOutcome {
    Done,
    Refused,
    Blocked,
}

impl ActionOutcome {
    pub fn label(self) -> &'static str {
        match self {
            ActionOutcome::Done => "done",
            ActionOutcome::Refused => "refused",
            ActionOutcome::Blocked => "blocked",
        }
    }
}

pub fn operation_label(op: &str, target: &str) -> String {
    if target.is_empty() {
        op.to_owned()
    } else {
        format!("{op} {target}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub op: String,
    #[serde(default)]
    pub target: String,
    pub cause: BlockCause,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobBlock {
    #[serde(flatten)]
    pub block: Block,
    #[serde(default)]
    pub confidentiality: Confidentiality,
}

impl Block {
    pub fn label(&self) -> String {
        operation_label(&self.op, &self.target)
    }

    pub fn describe(&self) -> String {
        format!("{} ({})", self.label(), self.cause.describe())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    New,
    Ready,
    Running(RunPhase),
    Blocked(BlockReason),
    Suspended(BlockReason),
    Done,
    Failed(FailReason),
}

impl ProcessState {
    pub fn is_final(&self) -> bool {
        matches!(self, ProcessState::Done | ProcessState::Failed(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub confidentiality: Confidentiality,
    #[serde(default, skip_serializing_if = "Taint::is_empty")]
    pub origins: Taint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReclaimCause {
    Pressure,
    Phase,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TraceEvent {
    JobQueued {
        job: JobId,
    },
    JobCancelled {
        job: JobId,
    },
    Admitted {
        job: JobId,
        pid: Pid,
    },
    DomainAssigned {
        pid: Pid,
        domain: DomainId,
    },
    StateChanged {
        pid: Pid,
        from: ProcessState,
        to: ProcessState,
    },
    TurnStarted {
        pid: Pid,
        turn: TurnId,
        core: CoreId,
    },
    TurnEnded {
        pid: Pid,
        turn: TurnId,
        core: CoreId,
        usage: Option<Usage>,
        cost: f64,
    },
    BudgetWarned {
        job: JobId,
    },
    SwappedOut {
        pid: Pid,
    },
    SwappedIn {
        pid: Pid,
    },
    JobFinished {
        job: JobId,
        pid: Pid,
        ok: bool,
    },
    JobAccounted {
        job: JobId,
        tokens: u64,
        turns: u64,
        calls: u64,
        cost_micros: u64,
    },
    Stalled {
        pid: Pid,
    },
    PolicyDecided {
        pid: Pid,
        operation: Operation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<String>,
        action: Action,
        #[serde(default)]
        confidentiality: Confidentiality,
    },
    ActionStarted {
        pid: Pid,
        op: String,
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<u32>,
        confidentiality: Confidentiality,
    },
    ActionEnded {
        pid: Pid,
        op: String,
        target: String,
        outcome: ActionOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<u32>,
        confidentiality: Confidentiality,
    },
    PolicyWouldBlock {
        pid: Pid,
        operation: Operation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<String>,
        action: Action,
    },
    ApprovalExpired {
        pid: Pid,
        call_id: String,
        allow: bool,
    },
    Reclaimed {
        pid: Pid,
        cause: ReclaimCause,
        evicted: Vec<String>,
        before: u64,
        after: u64,
    },
    PageFault {
        pid: Pid,
        address: String,
    },
    NoteSaved {
        job: JobId,
        pid: Pid,
        program: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<u32>,
        note: String,
        text: String,
        #[serde(default)]
        confidentiality: Confidentiality,
        #[serde(default, skip_serializing_if = "Taint::is_empty")]
        origins: Taint,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<String>,
    },
    StaleIgnored {
        pid: Pid,
    },
    CoreChanged {
        core: CoreId,
        online: bool,
    },
    Retried {
        pid: Pid,
        attempt: u32,
    },
    LockGranted {
        pid: Pid,
        lock: String,
    },
    LockQueued {
        pid: Pid,
        lock: String,
    },
    LockDeadlock {
        pid: Pid,
        lock: String,
    },
    LockTimedOut {
        pid: Pid,
        lock: String,
    },
    Cloned {
        parent: Pid,
        child: Pid,
        mode: CloneMode,
    },
    Reaped {
        parent: Pid,
        child: Pid,
    },
    Reparented {
        child: Pid,
    },
    WaitDeadlock {
        pid: Pid,
        wait: String,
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
        #[serde(default)]
        trust: Trust,
    },
    OperatorTold {
        job: JobId,
        line: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<Pid>,
        text: String,
        confidential: bool,
    },
    ResultRejected {
        pid: Pid,
        attempt: u8,
        problem: String,
    },
    ProgramFinished {
        job: JobId,
        ok: bool,
        output: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocked: Vec<Block>,
    },
    LeakBlocked {
        pid: Pid,
        tool: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<String>,
    },
    GrantDenied {
        pid: Pid,
        op: String,
        #[serde(default)]
        target: String,
        #[serde(default)]
        confidentiality: Confidentiality,
    },
    ScopeDenied {
        pid: Pid,
        op: String,
        target: String,
        #[serde(default)]
        confidentiality: Confidentiality,
    },
    Migrated {
        pid: Pid,
        from: CoreId,
        to: CoreId,
    },
    ServerStartedAgain {
        job: JobId,
        node: String,
    },
}

pub const EXCERPT_CHARS: usize = 40;

pub fn excerpt(text: &str) -> String {
    let line: String = text
        .replace("\r\n", " ")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if line.chars().count() <= EXCERPT_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(EXCERPT_CHARS - 1).collect();
    cut.push('…');
    cut
}
