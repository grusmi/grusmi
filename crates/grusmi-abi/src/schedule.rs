use serde::{Deserialize, Serialize};

use crate::JobId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Starting,
    Running,
    Done,
    Failed,
    Killed,
    Lost,
    Skipped,
}

impl RunState {
    pub fn label(self) -> &'static str {
        match self {
            RunState::Starting => "starting",
            RunState::Running => "running",
            RunState::Done => "done",
            RunState::Failed => "failed",
            RunState::Killed => "killed",
            RunState::Lost => "lost",
            RunState::Skipped => "skipped",
        }
    }

    pub fn is_failure(self) -> bool {
        matches!(self, RunState::Failed | RunState::Lost)
    }

    pub fn is_open(self) -> bool {
        matches!(self, RunState::Starting | RunState::Running)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRun {
    pub due_ms: i64,
    pub due: String,
    pub state: RunState,
    #[serde(default)]
    pub job: Option<JobId>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRow {
    pub name: String,
    pub program: String,
    pub every: String,
    pub zone: String,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub paused: Option<String>,
    #[serde(default)]
    pub next_ms: Option<i64>,
    #[serde(default)]
    pub next: Option<String>,
    #[serde(default)]
    pub runs: Vec<ScheduleRun>,
}

impl ScheduleRow {
    pub fn last_failure(&self) -> Option<&ScheduleRun> {
        self.runs
            .iter()
            .rev()
            .find(|run| run.state != RunState::Skipped)
            .filter(|run| run.state.is_failure())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pausing {
    pub schedule: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleAdded {
    pub schedule: ScheduleRow,
    #[serde(default)]
    pub notes: Vec<String>,
}
