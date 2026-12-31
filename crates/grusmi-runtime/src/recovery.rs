use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use grusmi_abi::control::{JobStatus, JobSummary};
use grusmi_abi::{
    Confidentiality, Input, JobId, LOG_VERSION, LogKind, LogLine, NodeManifest, Output, Pid,
    ProcessState, TraceEvent, Ts,
};
use grusmi_core::{Kernel, Registry};
use grusmi_devices::DeviceTable;
use grusmi_sim::complete;
use serde::{Deserialize, Serialize};

use crate::clock::Clock;
use crate::config::{DaemonFile, External, WalConfig, build_devices, driver_digests};
use crate::durable::{private_folder, write_durably};
use crate::run_id::new_run_id;
use crate::wal::{Journal, Wal};

pub const ROTATE_AT: u64 = 64 << 20;

pub const LOST_FILE: &str = "lost.json";

pub const SUMMARY_FILE: &str = "summary.json";

const KILLED: &str = "the job was killed";

const IN_THE_RECORDS: &str = "the reason is confidential and stays in the record of every lost job";

pub struct Recovered {
    pub config: WalConfig,
    pub kernel: Kernel,
    pub devices: Arc<DeviceTable>,
    pub journal: Journal,
    pub clock: Clock,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostJob {
    pub reason: String,
    #[serde(default)]
    pub confidentiality: Confidentiality,
}

impl LostJob {
    pub fn new(reason: impl Into<String>, confidentiality: Confidentiality) -> LostJob {
        LostJob {
            reason: reason.into(),
            confidentiality,
        }
    }

    fn told(&self) -> &str {
        match self.confidentiality {
            Confidentiality::Public => &self.reason,
            Confidentiality::Confidential => IN_THE_RECORDS,
        }
    }
}

pub fn jobs_root(state_dir: &Path) -> PathBuf {
    state_dir.join("jobs")
}

pub fn job_dir(state_dir: &Path, job: JobId) -> PathBuf {
    jobs_root(state_dir).join(job.0.to_string())
}

fn owner(output: &Output) -> Option<Pid> {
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

fn forget_question(open: &mut Vec<Output>, asker: Pid) {
    open.retain(|entry| !matches!(entry, Output::AskOperator { pid, .. } if *pid == asker));
}

pub fn pending(log: &[LogLine], kernel: &Kernel) -> Vec<Output> {
    let mut open: Vec<Output> = Vec::new();
    for line in log {
        match line {
            LogLine::Header { .. } => {}
            LogLine::Invoked {
                pid, turn, core, ..
            } => {
                if let Some(request) = kernel.turn_request(*pid, *turn) {
                    open.push(Output::InvokeCpu {
                        pid: *pid,
                        turn: *turn,
                        core: core.clone(),
                        request,
                    });
                }
            }
            LogLine::Output { output, .. } => match output {
                Output::InvokeCpu { .. }
                | Output::ResolveAction { .. }
                | Output::RunTool { .. }
                | Output::SetTimer { .. }
                | Output::AskApproval { .. }
                | Output::WriteNote { .. } => open.push(output.clone()),
                Output::AskOperator { pid, .. } => {
                    forget_question(&mut open, *pid);
                    open.push(output.clone());
                }
                Output::CancelTimer { timer } => open.retain(
                    |entry| !matches!(entry, Output::SetTimer { timer: set, .. } if set == timer),
                ),
            },
            LogLine::Trace { event, .. } => match event {
                TraceEvent::ApprovalExpired { pid, call_id, .. } => open.retain(|entry| {
                    !matches!(entry, Output::AskApproval { pid: a, call_id: c, .. } if a == pid && c == call_id)
                }),
                TraceEvent::TurnEnded { pid, turn, .. } => open.retain(|entry| {
                    !matches!(entry, Output::InvokeCpu { pid: a, turn: t, .. } if a == pid && t == turn)
                }),
                TraceEvent::JobFinished { pid, .. } => {
                    open.retain(|entry| owner(entry) != Some(*pid));
                }
                TraceEvent::StateChanged {
                    pid,
                    to: ProcessState::Done | ProcessState::Failed(_),
                    ..
                } => {
                    open.retain(|entry| owner(entry) != Some(*pid));
                }
                _ => {}
            },
            LogLine::Input { input, .. } => match input {
                Input::Approval { pid, call_id, .. } => open.retain(|entry| {
                    !matches!(entry, Output::AskApproval { pid: a, call_id: c, .. } if a == pid && c == call_id)
                }),
                Input::ActionResolved { pid, call_id, .. } => open.retain(|entry| {
                    !matches!(entry, Output::ResolveAction { pid: a, call_id: c, .. } if a == pid && c == call_id)
                }),
                Input::ToolCompleted { pid, call_id, .. }
                | Input::ToolOutOfScope { pid, call_id, .. }
                | Input::ToolInterrupted { pid, call_id, .. } => open.retain(|entry| {
                    !matches!(entry, Output::RunTool { pid: a, call_id: c, .. } if a == pid && c == call_id)
                }),
                Input::NoteWritten { pid, call_id, .. } => open.retain(|entry| {
                    !matches!(entry, Output::WriteNote { pid: a, call_id: c, .. } if a == pid && c == call_id)
                }),
                Input::TimerFired { timer } => open.retain(
                    |entry| !matches!(entry, Output::SetTimer { timer: set, .. } if set == timer),
                ),
                Input::External { pid, .. } => forget_question(&mut open, *pid),
                _ => {}
            },
        }
    }
    open.retain(|entry| match entry {
        Output::AskOperator { pid, .. } => kernel.awaits_operator(*pid),
        _ => true,
    });
    open
}

pub fn still_pending(log: &[LogLine], recovered: usize, kernel: &Kernel) -> Vec<Output> {
    let before = pending(&log[..recovered.min(log.len())], kernel);
    pending(log, kernel)
        .into_iter()
        .filter(|output| before.contains(output))
        .collect()
}

fn closed(state_dir: &Path, job: JobId) -> bool {
    job_dir(state_dir, job).join(SUMMARY_FILE).exists()
}

fn fresh(
    path: &Path,
    config: WalConfig,
    devices: Arc<DeviceTable>,
    wall_ms: u64,
    registry: &Registry,
    warnings: Vec<String>,
) -> Result<Recovered, String> {
    let header = LogLine::Header {
        version: LOG_VERSION,
        run: new_run_id(),
        kind: LogKind::Daemon,
        seed: 0,
        workload: config.to_toml()?,
    };
    let wal = Wal::create(path, &header)?;
    Ok(Recovered {
        kernel: config.build_kernel_with_devices(registry, &devices)?,
        devices,
        journal: Journal::durable(wal, vec![header]),
        clock: Clock::resume(config.epoch_ms, wall_ms, Ts::ZERO),
        config,
        warnings,
    })
}

type Replayed = (WalConfig, Arc<DeviceTable>, Kernel, Vec<LogLine>);

fn check_nodes(workload: &str, file: &DaemonFile) -> Result<(), String> {
    let Ok(recorded) = WalConfig::from_toml(workload) else {
        return Ok(());
    };
    for node in &recorded.nodes {
        let changed = file
            .nodes
            .iter()
            .find(|current| current.name == node.name)
            .is_some_and(|current| current.digest() != node.digest());
        if changed {
            return Err(format!(
                "node `{}` changed since the state was written",
                node.name
            ));
        }
    }
    Ok(())
}

fn changed_driver(
    workload: &str,
    file: &DaemonFile,
    devices: &DeviceTable,
    external: &External,
) -> Option<String> {
    let recorded = WalConfig::from_toml(workload).ok()?;
    let current = driver_digests(&file.nodes, devices, external);
    recorded
        .driver_digests
        .into_iter()
        .find(|(driver, digest)| current.get(driver).is_some_and(|now| now != digest))
        .map(|(driver, _)| driver)
}

fn check_nothing_is_lost(state_dir: &Path, log: &[LogLine], reason: &str) -> Result<(), String> {
    let (_, unfinished) = Ledger::read(log).unrecorded(state_dir);
    if unfinished.is_empty() {
        return Ok(());
    }
    let named: Vec<String> = unfinished
        .iter()
        .map(|job| format!("job {}", job.0))
        .collect();
    Err(format!(
        "{reason}, and it is in use: finish or cancel first, with the previous version, {}",
        named.join(", ")
    ))
}

fn replay(
    lines: &[LogLine],
    workload: &str,
    registry: &Registry,
    file: &DaemonFile,
    external: &External,
) -> Result<Replayed, String> {
    let recorded = WalConfig::from_toml(workload).map_err(|error| format!("line 1: {error}"))?;
    let active: Vec<NodeManifest> = recorded
        .nodes
        .iter()
        .filter(|node| file.nodes.iter().any(|current| current.name == node.name))
        .cloned()
        .collect();
    let devices = Arc::new(build_devices(&active, external)?);
    let kernel = recorded.build_kernel_with_devices(registry, &devices)?;
    let (kernel, missing) = complete(lines, kernel)?;
    Ok((recorded, devices, kernel, missing))
}

fn recorded_epoch(workload: &str) -> Option<u64> {
    let table: toml::Table = toml::from_str(workload).ok()?;
    table.get("epoch_ms")?.as_integer()?.try_into().ok()
}

fn free_archive(state_dir: &Path, epoch_ms: u64) -> PathBuf {
    let mut archive = state_dir.join(format!("wal-{epoch_ms}.jsonl"));
    let mut copy = 0_u64;
    while archive
        .symlink_metadata()
        .is_ok_and(|taken| !taken.is_dir())
    {
        copy += 1;
        archive = state_dir.join(format!("wal-{epoch_ms}-{copy}.jsonl"));
    }
    archive
}

fn archive(state_dir: &Path, path: &Path, epoch_ms: u64) -> Result<PathBuf, String> {
    let archive = free_archive(state_dir, epoch_ms);
    fs::rename(path, &archive)
        .map_err(|error| format!("cannot archive `{}`: {error}", path.display()))?;
    Ok(archive)
}

fn write_killed(state_dir: &Path, job: JobId) -> Result<(), String> {
    let summary = JobSummary {
        job,
        status: JobStatus::Killed,
        failure: Some(KILLED.to_owned()),
        dir: job_dir(state_dir, job).display().to_string(),
        output: None,
        value: None,
        denied: Vec::new(),
        blocked: Vec::new(),
        confidential_failure: false,
    };
    write_record(state_dir, job, SUMMARY_FILE, &summary)
}

fn write_record(
    state_dir: &Path,
    job: JobId,
    file: &str,
    record: &impl Serialize,
) -> Result<(), String> {
    let dir = job_dir(state_dir, job);
    private_folder(&dir)?;
    let text = serde_json::to_string(record).map_err(|error| error.to_string())?;
    write_durably(&dir.join(file), &text)
}

pub fn abandon(
    state_dir: &Path,
    log: &[LogLine],
    lost: &LostJob,
    fallback_ms: u64,
) -> Result<String, String> {
    let epoch_ms = match log.first() {
        Some(LogLine::Header { workload, .. }) => recorded_epoch(workload),
        _ => None,
    };
    let ledger = Ledger::read(log);
    set_aside(state_dir, &ledger, lost, epoch_ms.unwrap_or(fallback_ms))
}

fn set_aside(
    state_dir: &Path,
    ledger: &Ledger,
    lost: &LostJob,
    epoch_ms: u64,
) -> Result<String, String> {
    let jobs = strand(state_dir, ledger, lost)?;
    let archived = archive(state_dir, &state_dir.join("wal.jsonl"), epoch_ms)?;
    Ok(format!(
        "{}; the log is now `{}` and {} jobs are lost",
        lost.told(),
        archived.display(),
        jobs.len()
    ))
}

#[derive(Deserialize)]
#[serde(tag = "line", rename_all = "snake_case")]
enum Mark {
    Input {
        input: InputMark,
    },
    Trace {
        event: TraceMark,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum InputMark {
    JobSubmitted {
        job: JobId,
    },
    KillJob {
        job: JobId,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum TraceMark {
    JobFinished {
        job: JobId,
    },
    JobCancelled {
        job: JobId,
    },
    #[serde(other)]
    Other,
}

impl Mark {
    fn of(line: &LogLine) -> Mark {
        match line {
            LogLine::Input { input, .. } => Mark::Input {
                input: match input {
                    Input::JobSubmitted { job, .. } => InputMark::JobSubmitted { job: *job },
                    Input::KillJob { job } => InputMark::KillJob { job: *job },
                    _ => InputMark::Other,
                },
            },
            LogLine::Trace { event, .. } => Mark::Trace {
                event: match event {
                    TraceEvent::JobFinished { job, .. } => TraceMark::JobFinished { job: *job },
                    TraceEvent::JobCancelled { job } => TraceMark::JobCancelled { job: *job },
                    _ => TraceMark::Other,
                },
            },
            _ => Mark::Other,
        }
    }
}

#[derive(Default)]
struct Ledger {
    arrived: BTreeSet<JobId>,
    ended: BTreeSet<JobId>,
    asked_to_stop: BTreeSet<JobId>,
    cancelled: BTreeSet<JobId>,
}

impl Ledger {
    fn read(log: &[LogLine]) -> Ledger {
        Ledger::of(log.iter().map(Mark::of))
    }

    fn scan(text: &str) -> Ledger {
        Ledger::of(
            text.lines()
                .filter_map(|line| serde_json::from_str(line).ok()),
        )
    }

    fn of(marks: impl Iterator<Item = Mark>) -> Ledger {
        let mut ledger = Ledger::default();
        for mark in marks {
            match mark {
                Mark::Input {
                    input: InputMark::JobSubmitted { job },
                } => {
                    ledger.arrived.insert(job);
                }
                Mark::Input {
                    input: InputMark::KillJob { job },
                } if !ledger.ended.contains(&job) => {
                    ledger.asked_to_stop.insert(job);
                }
                Mark::Trace {
                    event: TraceMark::JobFinished { job },
                } => {
                    ledger.ended.insert(job);
                }
                Mark::Trace {
                    event: TraceMark::JobCancelled { job },
                } => {
                    ledger.cancelled.insert(job);
                }
                _ => {}
            }
        }
        ledger
    }

    fn stopped(&self, job: JobId) -> bool {
        self.cancelled.contains(&job)
            || (self.asked_to_stop.contains(&job) && self.ended.contains(&job))
    }

    fn unsettled(&self, state_dir: &Path) -> usize {
        self.ended
            .union(&self.cancelled)
            .filter(|job| !closed(state_dir, **job))
            .count()
    }

    fn unrecorded(&self, state_dir: &Path) -> (Vec<JobId>, Vec<JobId>) {
        self.arrived
            .iter()
            .filter(|job| !closed(state_dir, **job))
            .partition(|job| self.stopped(**job))
    }
}

fn strand(state_dir: &Path, ledger: &Ledger, lost: &LostJob) -> Result<Vec<JobId>, String> {
    let (stopped, unfinished) = ledger.unrecorded(state_dir);
    for job in stopped {
        write_killed(state_dir, job)?;
    }
    for job in &unfinished {
        write_record(state_dir, *job, LOST_FILE, lost)?;
    }
    Ok(unfinished)
}

fn outdated(text: &str) -> Option<(String, Option<u64>)> {
    #[derive(Deserialize)]
    struct Header {
        kind: String,
        workload: String,
    }
    let header: Header = serde_json::from_str(text.lines().next()?).ok()?;
    if header.kind != "daemon" {
        return None;
    }
    let error = WalConfig::from_toml(&header.workload).err()?;
    Some((
        format!("the daemon could not replay its log: line 1: {error}"),
        recorded_epoch(&header.workload),
    ))
}

pub fn retire_unready(
    state_dir: &Path,
    ready: &[NodeManifest],
    external: &External,
    wall_ms: u64,
) -> Result<Option<String>, String> {
    let path = state_dir.join("wal.jsonl");
    if !path.exists() {
        return Ok(None);
    }
    let opened = Wal::read(&path)?;
    if outdated(opened.text()).is_some() {
        return Ok(None);
    }
    let (wal, lines) = opened.parse()?;
    let Some(LogLine::Header {
        kind: LogKind::Daemon,
        workload,
        ..
    }) = lines.first()
    else {
        return Ok(None);
    };
    let Ok(recorded) = WalConfig::from_toml(workload) else {
        return Ok(None);
    };
    let unready: Vec<String> = recorded
        .nodes
        .iter()
        .filter(|node| {
            !ready
                .iter()
                .any(|current| current.name == node.name && current.digest() == node.digest())
        })
        .map(|node| format!("`{}`", node.name))
        .collect();
    let replaced = recorded.driver_digests.iter().find(|(driver, digest)| {
        external
            .digests
            .get(*driver)
            .is_some_and(|current| current != *digest)
    });
    let reason = match replaced {
        _ if !unready.is_empty() => format!(
            "node {} is not ready at the digest the log recorded",
            unready.join(", ")
        ),
        Some((driver, _)) => format!("driver `{driver}` changed since the state was written"),
        None => return Ok(None),
    };
    drop(wal);
    let lost = LostJob::new(reason, Confidentiality::Public);
    abandon(state_dir, &lines, &lost, wall_ms).map(Some)
}

pub fn recover(
    state_dir: &Path,
    file: &DaemonFile,
    external: &External,
    wall_ms: u64,
    registry: &Registry,
    rotate_at: u64,
) -> Result<Recovered, String> {
    fs::create_dir_all(state_dir)
        .map_err(|error| format!("cannot create `{}`: {error}", state_dir.display()))?;
    fs::set_permissions(state_dir, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("cannot protect `{}`: {error}", state_dir.display()))?;
    let path = state_dir.join("wal.jsonl");
    let devices = Arc::new(build_devices(&file.nodes, external)?);
    let current = WalConfig::with_devices(file, wall_ms, &devices, external)?;
    if !path.exists() {
        return fresh(&path, current, devices, wall_ms, registry, Vec::new());
    }
    let opened = Wal::read(&path)?;
    if let Some((reason, epoch_ms)) = outdated(opened.text()) {
        let ledger = Ledger::scan(opened.text());
        drop(opened);
        let lost = LostJob::new(reason, Confidentiality::Public);
        let warning = set_aside(state_dir, &ledger, &lost, epoch_ms.unwrap_or(wall_ms))?;
        return fresh(&path, current, devices, wall_ms, registry, vec![warning]);
    }
    let (mut wal, mut lines) = opened.parse()?;
    if lines.is_empty() {
        drop(wal);
        fs::remove_file(&path)
            .map_err(|error| format!("cannot remove `{}`: {error}", path.display()))?;
        return fresh(&path, current, devices, wall_ms, registry, Vec::new());
    }
    let Some(LogLine::Header {
        kind: LogKind::Daemon,
        workload,
        ..
    }) = lines.first()
    else {
        return Err(format!("{}: line 1: not a daemon log", path.display()));
    };
    let workload = workload.clone();
    check_nodes(&workload, file)?;
    if let Some(driver) = changed_driver(&workload, file, &devices, external) {
        let reason = format!("driver `{driver}` changed since the state was written");
        check_nothing_is_lost(state_dir, &lines, &reason)?;
        drop(wal);
        let lost = LostJob::new(reason, Confidentiality::Public);
        let warning = abandon(state_dir, &lines, &lost, wall_ms)?;
        return fresh(&path, current, devices, wall_ms, registry, vec![warning]);
    }
    let (recorded, recorded_devices, kernel, missing) =
        match replay(&lines, &workload, registry, file, external) {
            Ok(replayed) => replayed,
            Err(error) => {
                drop(wal);
                let reason = format!("the daemon could not replay its log: {error}");
                let lost = LostJob::new(reason, Confidentiality::Public);
                let warning = abandon(state_dir, &lines, &lost, wall_ms)?;
                return fresh(&path, current, devices, wall_ms, registry, vec![warning]);
            }
        };
    for (index, line) in missing.iter().enumerate() {
        wal.append(line, index + 1 == missing.len())?;
    }
    lines.extend(missing);
    let ledger = Ledger::read(&lines);
    let live = kernel.live_processes() + kernel.queued_jobs() + ledger.unsettled(state_dir);
    let size = fs::metadata(&path)
        .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?
        .len();
    let changed = !recorded.same_setup(&current);
    let retire = if changed {
        Some("the configuration changed".to_owned())
    } else if size > rotate_at {
        Some(format!("the log passed {rotate_at} bytes"))
    } else {
        None
    };
    let mut warnings = Vec::new();
    if let Some(why) = retire.filter(|_| live == 0) {
        drop(wal);
        let archived = archive(state_dir, &path, recorded.epoch_ms)?;
        warnings.push(format!(
            "{why}; the previous log is now `{}`",
            archived.display()
        ));
        return fresh(&path, current, devices, wall_ms, registry, warnings);
    }
    if changed {
        warnings.push(format!(
            "{live} jobs still use the recorded configuration; the new one applies at the next start without jobs"
        ));
    }
    let last = lines
        .iter()
        .filter_map(LogLine::ts)
        .max()
        .unwrap_or(Ts::ZERO);
    Ok(Recovered {
        clock: Clock::resume(recorded.epoch_ms, wall_ms, last),
        kernel,
        devices: recorded_devices,
        journal: Journal::durable(wal, lines),
        config: recorded,
        warnings,
    })
}
