use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use grusmi_abi::control::{Client, JobEvent, JobStatus, JobSummary};
use grusmi_abi::{
    Confidentiality, Input, InstructionTracker, JobId, LogLine, Output, Pid, TraceEvent,
};
use grusmi_runtime::{LOST_FILE, LostJob, SUMMARY_FILE, jobs_root, write_durably as write};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const OWNER_FILE: &str = "owner.json";
const UNRECORDED: &str = "the result of the job was not recorded";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerRecord {
    pub client: Client,
    pub request_id: String,
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub digest: String,
    #[serde(default)]
    pub arguments: BTreeMap<String, Value>,
    #[serde(default)]
    pub public: Vec<String>,
    #[serde(default)]
    pub confidential: Vec<String>,
}

impl OwnerRecord {
    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let text = serde_json::to_string(self).map_err(|error| error.to_string())?;
        write(&dir.join(OWNER_FILE), &text)
    }

    pub fn read(dir: &Path) -> Result<OwnerRecord, String> {
        let path = dir.join(OWNER_FILE);
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
        serde_json::from_str(&text).map_err(|error| format!("`{}`: {error}", path.display()))
    }
}

pub fn only_person(state_dir: &Path, uid: u32) -> Option<u32> {
    fs::read_dir(jobs_root(state_dir))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| dir.join(OWNER_FILE).exists())
        .all(|dir| OwnerRecord::read(&dir).is_ok_and(|owner| owner.client.uid == uid))
        .then_some(uid)
}

pub fn write_summary(dir: &Path, summary: &JobSummary) -> Result<(), String> {
    let text = serde_json::to_string(summary).map_err(|error| error.to_string())?;
    write(&dir.join(SUMMARY_FILE), &text)
}

pub fn lost_jobs(state_dir: &Path) -> Vec<(JobId, LostJob)> {
    let mut lost: Vec<(JobId, LostJob)> = fs::read_dir(jobs_root(state_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let job = JobId(entry.file_name().to_str()?.parse().ok()?);
            if read_summary(&entry.path()).is_some() {
                return None;
            }
            let text = fs::read_to_string(entry.path().join(LOST_FILE)).ok()?;
            Some((job, serde_json::from_str(&text).ok()?))
        })
        .collect();
    lost.sort_by_key(|(job, _)| *job);
    lost
}

pub(crate) fn lost_summary(job: JobId, dir: &Path, lost: LostJob) -> JobSummary {
    JobSummary {
        job,
        status: JobStatus::Lost,
        failure: Some(lost.reason),
        dir: dir.display().to_string(),
        output: None,
        value: None,
        denied: Vec::new(),
        blocked: Vec::new(),
        confidential_failure: lost.confidentiality == Confidentiality::Confidential,
    }
}

fn read_summary(dir: &Path) -> Option<JobSummary> {
    let text = fs::read_to_string(dir.join(SUMMARY_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn closed_jobs(state_dir: &Path) -> Vec<(JobId, OwnerRecord, JobSummary)> {
    let mut closed: Vec<(JobId, OwnerRecord, JobSummary)> = fs::read_dir(jobs_root(state_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let job = JobId(entry.file_name().to_str()?.parse().ok()?);
            let owner = OwnerRecord::read(&entry.path()).ok()?;
            let summary = read_summary(&entry.path()).unwrap_or_else(|| {
                lost_summary(
                    job,
                    &entry.path(),
                    LostJob::new(UNRECORDED, Confidentiality::Public),
                )
            });
            Some((job, owner, summary))
        })
        .collect();
    closed.sort_by_key(|(job, _, _)| *job);
    closed
}

const RETIRED_RECORD: &str = "record.toml";

pub fn retired_jobs(state_dir: &Path) -> usize {
    fs::read_dir(jobs_root(state_dir))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| dir.join(RETIRED_RECORD).exists() && !dir.join(OWNER_FILE).exists())
        .count()
}

const FIRST_JOB: JobId = JobId(1);

pub fn next_job(state_dir: &Path, known: impl Iterator<Item = JobId>) -> JobId {
    let on_disk = fs::read_dir(state_dir.join("jobs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u64>().ok());
    known
        .map(|job| job.0)
        .chain(on_disk)
        .max()
        .map_or(FIRST_JOB, |last| JobId(last + 1))
}

fn process_input(input: &Input) -> Option<Pid> {
    match input {
        Input::TurnCompleted { pid, .. }
        | Input::TurnFailed { pid, .. }
        | Input::ActionResolved { pid, .. }
        | Input::ToolCompleted { pid, .. }
        | Input::ToolOutOfScope { pid, .. }
        | Input::ToolInterrupted { pid, .. }
        | Input::External { pid, .. }
        | Input::Approval { pid, .. }
        | Input::NoteWritten { pid, .. } => Some(*pid),
        _ => None,
    }
}

fn process_output(output: &Output) -> Option<Pid> {
    match output {
        Output::InvokeCpu { pid, .. }
        | Output::ResolveAction { pid, .. }
        | Output::RunTool { pid, .. }
        | Output::AskOperator { pid, .. }
        | Output::AskApproval { pid, .. }
        | Output::WriteNote { pid, .. } => Some(*pid),
        Output::SetTimer { .. } | Output::CancelTimer { .. } => None,
    }
}

#[derive(Default)]
pub struct JobTrackers {
    trackers: BTreeMap<JobId, InstructionTracker>,
}

impl JobTrackers {
    pub fn start(&mut self, job: JobId) {
        self.trackers.insert(job, InstructionTracker::new(job));
    }

    pub fn resume(
        &mut self,
        jobs: impl IntoIterator<Item = JobId>,
        lines: &[LogLine],
        job_of: impl Fn(Pid) -> Option<JobId>,
    ) -> Vec<JobEvent> {
        for job in jobs {
            self.start(job);
        }
        lines
            .iter()
            .filter_map(|line| match line {
                LogLine::Trace { event, .. } => self.event(event, &job_of),
                _ => None,
            })
            .collect()
    }

    pub fn event(
        &mut self,
        event: &TraceEvent,
        job_of: impl Fn(Pid) -> Option<JobId>,
    ) -> Option<JobEvent> {
        let (owner, pid) = trace_owner(event);
        let job = owner.or_else(|| pid.and_then(job_of))?;
        self.trackers.get_mut(&job)?.event(event)
    }

    pub fn stop(&mut self, job: JobId) {
        self.trackers.remove(&job);
    }

    pub fn tracks(&self, job: JobId) -> bool {
        self.trackers.contains_key(&job)
    }
}

fn trace_owner(event: &TraceEvent) -> (Option<JobId>, Option<Pid>) {
    match event {
        TraceEvent::JobQueued { job }
        | TraceEvent::JobCancelled { job }
        | TraceEvent::BudgetWarned { job }
        | TraceEvent::JobAccounted { job, .. }
        | TraceEvent::OperatorTold { job, .. }
        | TraceEvent::LoopAdvanced { job, .. }
        | TraceEvent::ServerStartedAgain { job, .. }
        | TraceEvent::ProgramFinished { job, .. } => (Some(*job), None),
        TraceEvent::Admitted { job, pid }
        | TraceEvent::NoteSaved { job, pid, .. }
        | TraceEvent::JobFinished { job, pid, .. }
        | TraceEvent::InstructionStarted { job, pid, .. }
        | TraceEvent::InstructionEnded { job, pid, .. } => (Some(*job), Some(*pid)),
        TraceEvent::DomainAssigned { pid, .. }
        | TraceEvent::StateChanged { pid, .. }
        | TraceEvent::TurnStarted { pid, .. }
        | TraceEvent::TurnEnded { pid, .. }
        | TraceEvent::SwappedOut { pid }
        | TraceEvent::SwappedIn { pid }
        | TraceEvent::StaleIgnored { pid }
        | TraceEvent::Stalled { pid }
        | TraceEvent::PolicyDecided { pid, .. }
        | TraceEvent::LeakBlocked { pid, .. }
        | TraceEvent::GrantDenied { pid, .. }
        | TraceEvent::ResultRejected { pid, .. }
        | TraceEvent::ScopeDenied { pid, .. }
        | TraceEvent::Migrated { pid, .. }
        | TraceEvent::PolicyWouldBlock { pid, .. }
        | TraceEvent::ActionStarted { pid, .. }
        | TraceEvent::ActionEnded { pid, .. }
        | TraceEvent::ApprovalExpired { pid, .. }
        | TraceEvent::Reclaimed { pid, .. }
        | TraceEvent::PageFault { pid, .. }
        | TraceEvent::Retried { pid, .. }
        | TraceEvent::LockGranted { pid, .. }
        | TraceEvent::LockQueued { pid, .. }
        | TraceEvent::LockDeadlock { pid, .. }
        | TraceEvent::LockTimedOut { pid, .. }
        | TraceEvent::WaitDeadlock { pid, .. }
        | TraceEvent::Reparented { child: pid }
        | TraceEvent::Cloned { parent: pid, .. }
        | TraceEvent::Reaped { parent: pid, .. } => (None, Some(*pid)),
        TraceEvent::CoreChanged { .. } => (None, None),
    }
}

pub fn job_lines(log: &[LogLine], job: JobId) -> Vec<LogLine> {
    let mut processes: BTreeSet<Pid> = BTreeSet::new();
    for line in log {
        match line {
            LogLine::Trace {
                event:
                    TraceEvent::Admitted { job: owner, pid }
                    | TraceEvent::InstructionStarted {
                        job: owner, pid, ..
                    },
                ..
            } if *owner == job => {
                processes.insert(*pid);
            }
            LogLine::Trace {
                event: TraceEvent::Cloned { parent, child, .. },
                ..
            } if processes.contains(parent) => {
                processes.insert(*child);
            }
            _ => {}
        }
    }
    let mine = |pid: Option<Pid>| pid.is_some_and(|pid| processes.contains(&pid));
    log.iter()
        .filter(|line| match line {
            LogLine::Header { .. } => true,
            LogLine::Input { input, .. } => match input {
                Input::JobSubmitted { job: owner, .. }
                | Input::KillJob { job: owner }
                | Input::ServerStarted { job: owner, .. } => *owner == job,
                other => mine(process_input(other)),
            },
            LogLine::Output { output, .. } => mine(process_output(output)),
            LogLine::Invoked { pid, .. } => mine(Some(*pid)),
            LogLine::Trace { event, .. } => {
                let (owner, pid) = trace_owner(event);
                owner == Some(job) || mine(pid)
            }
        })
        .cloned()
        .collect()
}
