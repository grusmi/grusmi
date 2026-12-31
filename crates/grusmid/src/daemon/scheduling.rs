use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use grusmi_abi::control::{Call, Client, INVALID_INPUT, JobStatus, NOT_FOUND, RpcError};
use grusmi_abi::gained::{Fact, Grant, gained};
use grusmi_abi::schedule::{Pausing, RunState, ScheduleAdded};
use grusmi_abi::{Confidentiality, Executable, JobId, join_with, valid_name};
use grusmi_hal::BoxFuture;
use grusmi_runtime::new_run_id;
use jiff::Timestamp;
use serde_json::{Value, json};
use tracing::{info, warn};

use super::{Arguments, Daemon, Launch, api_rpc_error, rejected};
use crate::every::Every;
use crate::programs::ProgramStore;
use crate::schedules::{LATEST_START_MS, Schedule, find_zone};

const LOOK_AGAIN: Duration = Duration::from_secs(30);
const PAUSED_BY_HAND: &str = "an operator paused it";
const STOPPED_BEFORE_LAUNCH: &str = "the daemon stopped before it launched";

struct NewSchedule {
    program: String,
    every: String,
    name: Option<String>,
    zone: Option<String>,
    arguments: BTreeMap<String, String>,
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(INVALID_INPUT, message)
}

fn ended_as(status: JobStatus) -> RunState {
    match status {
        JobStatus::Done => RunState::Done,
        JobStatus::Failed => RunState::Failed,
        JobStatus::Killed => RunState::Killed,
        JobStatus::Lost => RunState::Lost,
    }
}

fn check_saved(executable: &Executable, saved: &BTreeMap<String, String>) -> Result<(), String> {
    if executable.read_arguments(saved).is_ok() {
        return Ok(());
    }
    let program = &executable.name;
    for input in &executable.inputs {
        let name = &input.name;
        let Some(value) = saved.get(name) else {
            return Err(format!("`{program}` now asks for input `{name}`"));
        };
        if input.schema.read(value).is_err() {
            let expected = input.schema.describe();
            return Err(format!(
                "the saved input `{name}` no longer fits `{program}`: it must be {expected}"
            ));
        }
    }
    let extra = saved
        .keys()
        .find(|name| !executable.inputs.iter().any(|input| input.name == **name));
    Err(match extra {
        Some(name) => format!("`{program}` no longer asks for input `{name}`"),
        None => format!("the saved inputs no longer fit `{program}`"),
    })
}

fn public_inputs(executable: &Executable) -> BTreeSet<String> {
    let inputs = executable.inputs.iter();
    inputs
        .filter(|input| input.level() == Confidentiality::Public)
        .map(|input| input.name.clone())
        .collect()
}

fn check_still_secret(executable: &Executable, schedule: &Schedule) -> Result<(), String> {
    let public = public_inputs(executable);
    let revealed: Vec<String> = public
        .difference(&schedule.public)
        .map(|name| format!("`{name}`"))
        .collect();
    let (inputs, they, them) = match revealed.len() {
        0 => return Ok(()),
        1 => ("input", "it was", "that value"),
        _ => ("inputs", "they were", "those values"),
    };
    Err(format!(
        "`{}` now makes the saved {inputs} {} public, and {they} confidential when this schedule was saved; resuming the schedule makes {them} public",
        executable.name,
        join_with(&revealed, "and")
    ))
}

fn check_gained(granted: &[Grant], schedule: &Schedule) -> Result<(), String> {
    let gained = gained(granted, &schedule.granted);
    if gained.is_empty() {
        return Ok(());
    }
    Err(format!(
        "`{}` can now do more than when this schedule was accepted: {}; resuming the schedule accepts it",
        schedule.program,
        gained.join("; ")
    ))
}

fn slept_until(schedule: &Schedule, now: Timestamp) -> String {
    format!(
        "nothing ran until {}: the daemon was stopped or the machine suspended",
        schedule.written(now.as_millisecond())
    )
}

impl Daemon {
    fn granted_facts(&self, executable: &Executable) -> Vec<Fact> {
        let granted = self.granted(executable).into_iter();
        granted.map(|grant| grant.fact).collect()
    }

    pub(super) fn schedule_call(&mut self, client: Client, call: Call) -> Result<Value, RpcError> {
        match call {
            Call::ScheduleAdd {
                program,
                every,
                name,
                zone,
                arguments,
            } => {
                let new = NewSchedule {
                    program,
                    every,
                    name,
                    zone,
                    arguments,
                };
                self.add_schedule(client, new).map(|added| json!(added))
            }
            Call::Schedules => Ok(json!(self.schedules.rows())),
            Call::SchedulePause { name } => {
                let mut schedule = self.schedule(&name)?;
                schedule
                    .paused
                    .get_or_insert_with(|| PAUSED_BY_HAND.to_owned());
                self.change_schedule(schedule)
            }
            Call::ScheduleResume { name } => {
                let mut schedule = self.schedule(&name)?;
                let cannot =
                    |reason: String| rejected(format!("schedule `{name}` cannot resume: {reason}"));
                let executable = self.runnable(&schedule).map_err(cannot)?;
                if let Err(reason) = self.check_accepted(&executable, &schedule)
                    && schedule.paused.as_ref() != Some(&reason)
                {
                    schedule.paused = Some(reason.clone());
                    self.change_schedule(schedule)?;
                    return Err(rejected(format!(
                        "schedule `{name}` is still paused: {reason}. To accept it, resume it again"
                    )));
                }
                schedule.public = public_inputs(&executable);
                schedule.granted = self.granted_facts(&executable);
                self.resume_schedule(&mut schedule).map_err(cannot)?;
                self.change_schedule(schedule)
            }
            Call::ScheduleRemove { name } => {
                if !self.schedules.contains(&name) {
                    return Err(no_such_schedule(&name));
                }
                self.schedules.remove(&name).map_err(rejected)?;
                Ok(json!({}))
            }
            _ => Err(rejected("this is not a schedule call")),
        }
    }

    fn schedule(&self, name: &str) -> Result<Schedule, RpcError> {
        self.schedules
            .get(name)
            .cloned()
            .ok_or_else(|| no_such_schedule(name))
    }

    fn change_schedule(&mut self, schedule: Schedule) -> Result<Value, RpcError> {
        let row = schedule.row();
        self.schedules.save(schedule).map_err(rejected)?;
        Ok(json!(row))
    }

    fn resume_schedule(&self, schedule: &mut Schedule) -> Result<(), String> {
        schedule.paused = None;
        let now = self.clock.now();
        if schedule.is_due(now) {
            schedule.next_ms = schedule.following(now)?;
        }
        Ok(())
    }

    fn add_schedule(
        &mut self,
        client: Client,
        new: NewSchedule,
    ) -> Result<ScheduleAdded, RpcError> {
        let every = Every::parse(&new.every).map_err(invalid)?;
        let executable = self.operator_executable(&new.program, None)?;
        self.check_installable(&executable).map_err(rejected)?;
        executable.read_arguments(&new.arguments).map_err(invalid)?;
        let name = new.name.unwrap_or_else(|| new.program.clone());
        if !valid_name(&name) {
            return Err(invalid(format!(
                "`{name}` cannot name a schedule: use lowercase letters, digits, - and _"
            )));
        }
        if self.schedules.contains(&name) {
            return Err(invalid(format!(
                "there is already a schedule `{name}`; give this one another name with --name"
            )));
        }
        let zone = match new.zone {
            Some(zone) => find_zone(&zone).map_err(invalid)?,
            None => self.machine_zone()?,
        };
        let zone_name = zone
            .iana_name()
            .ok_or_else(|| invalid("that time zone has no name"))?;
        let next = every.next(self.clock.now(), &zone);
        let schedule = Schedule {
            name,
            id: new_run_id(),
            program: new.program,
            every: every.to_string(),
            zone: zone_name.to_owned(),
            public: public_inputs(&executable),
            granted: self.granted_facts(&executable),
            arguments: new.arguments,
            client,
            next_ms: next.as_millisecond(),
            paused: None,
            runs: Vec::new(),
        };
        let added = ScheduleAdded {
            schedule: schedule.row(),
            notes: every.omits().into_iter().collect(),
        };
        self.schedules.save(schedule).map_err(rejected)?;
        Ok(added)
    }

    fn machine_zone(&self) -> Result<jiff::tz::TimeZone, RpcError> {
        self.clock
            .zone()
            .ok()
            .filter(|zone| !zone.is_unknown() && zone.iana_name().is_some())
            .ok_or_else(|| {
                invalid(
                    "the time zone of this machine has no known name; say one with --zone, such as America/Lima",
                )
            })
    }

    fn absent_node(&self, executable: &Executable) -> Option<String> {
        let devices = self.engine.devices();
        let missing = ProgramStore::unoffered(executable, |op| devices.knows(op));
        let missing: Vec<String> = missing.iter().map(|op| format!("`{op}`")).collect();
        (!missing.is_empty()).then(|| {
            format!(
                "`{}` uses {} and no node offers it",
                executable.name,
                join_with(&missing, "and")
            )
        })
    }

    fn check_installable(&self, executable: &Executable) -> Result<(), String> {
        if let Some(reason) = self.absent_node(executable) {
            return Err(reason);
        }
        let refused = self
            .check_leave(executable)
            .err()
            .map(|problem| problem.to_string());
        let leak = || self.engine.kernel().leak_of(executable);
        refused.or_else(leak).map_or(Ok(()), |problem| {
            Err(format!("program `{}`: {problem}", executable.name))
        })
    }

    fn check_accepted(&self, executable: &Executable, schedule: &Schedule) -> Result<(), String> {
        let reasons: Vec<String> = [
            check_still_secret(executable, schedule),
            check_gained(&self.granted(executable), schedule),
        ]
        .into_iter()
        .filter_map(Result::err)
        .collect();
        if reasons.is_empty() {
            return Ok(());
        }
        Err(reasons.join(". "))
    }

    fn check_operator(&self, schedule: &Schedule) -> Result<(), String> {
        let uid = schedule.client.uid;
        if self.operators.admits(uid) {
            return Ok(());
        }
        Err(format!(
            "uid {uid} created it and is no longer an operator; an operator can remove it and create it again"
        ))
    }

    fn approved(&self, schedule: &Schedule) -> Result<Executable, String> {
        self.check_operator(schedule)?;
        self.operator_executable(&schedule.program, None)
            .map_err(|error| error.message)
    }

    fn runnable(&self, schedule: &Schedule) -> Result<Executable, String> {
        let executable = self.approved(schedule)?;
        self.check_installable(&executable)?;
        check_saved(&executable, &schedule.arguments)?;
        Ok(executable)
    }

    fn launchable(&self, schedule: &Schedule) -> Result<Executable, String> {
        let executable = self.runnable(schedule)?;
        self.check_accepted(&executable, schedule)?;
        Ok(executable)
    }

    fn waits_for_a_node(&self, schedule: &Schedule) -> Option<String> {
        let executable = self.approved(schedule).ok().filter(|_| self.reload)?;
        let reason = self.absent_node(&executable)?;
        Some(format!("{reason} until the running jobs end"))
    }

    fn pause_schedule(&mut self, mut schedule: Schedule, reason: String) {
        warn!(schedule = schedule.name, "paused: {reason}");
        schedule.paused = Some(reason);
        self.schedules.save_or_hold(schedule);
    }

    pub(super) fn paused_by(&self, executable: &Executable) -> Vec<Pausing> {
        let schedules = self.schedules.all().into_iter();
        schedules
            .filter(|schedule| schedule.paused.is_none() && schedule.program == executable.name)
            .filter_map(|schedule| {
                let reason = check_saved(executable, &schedule.arguments)
                    .and_then(|()| self.check_accepted(executable, &schedule))
                    .err()?;
                Some(Pausing {
                    schedule: schedule.name,
                    reason,
                })
            })
            .collect()
    }

    pub(super) fn review_schedules(&mut self) {
        for schedule in self.schedules.all() {
            if schedule.paused.is_some() || self.waits_for_a_node(&schedule).is_some() {
                continue;
            }
            if let Err(reason) = self.launchable(&schedule) {
                self.pause_schedule(schedule, reason);
            }
        }
    }

    pub(super) fn restore_schedules(&mut self) {
        for mut schedule in self.schedules.all() {
            let mut runs = std::mem::take(&mut schedule.runs);
            let mut changed = false;
            for run in runs.iter_mut().filter(|run| run.state.is_open()) {
                changed = true;
                run.job = run.job.or_else(|| {
                    self.requested(&schedule.client, &schedule.request_id(run.due_ms))
                        .map(|(job, _)| job)
                });
                match run.job {
                    Some(job) => run.state = self.run_state(job),
                    None => {
                        run.state = RunState::Skipped;
                        run.reason = Some(STOPPED_BEFORE_LAUNCH.to_owned());
                    }
                }
            }
            schedule.runs = runs;
            if changed {
                self.schedules.save_or_hold(schedule);
            }
        }
        self.review_schedules();
        let now = self.clock.now();
        for schedule in self.schedules.due(now) {
            let next = schedule.following(now);
            self.skip_run(schedule, next, |schedule| slept_until(schedule, now));
        }
    }

    fn run_state(&self, job: JobId) -> RunState {
        match self.settled(job) {
            Some(summary) => ended_as(summary.status),
            None if self.jobs.contains_key(&job) => RunState::Running,
            None => RunState::Lost,
        }
    }

    fn skip_run(
        &mut self,
        mut schedule: Schedule,
        next: Result<i64, String>,
        reason: impl FnOnce(&Schedule) -> String,
    ) {
        let reason = reason(&schedule);
        match next {
            Ok(next) => {
                info!(schedule = schedule.name, "skipped a run: {reason}");
                schedule.record(schedule.next_ms, RunState::Skipped, Some(reason));
                schedule.next_ms = next;
                self.schedules.save_or_hold(schedule);
            }
            Err(problem) => self.pause_schedule(schedule, problem),
        }
    }

    pub(super) fn launch_due(&mut self) -> Result<(), String> {
        let now = self.clock.now();
        self.follow_the_clock(now);
        for schedule in self.schedules.due(now) {
            self.launch_schedule(schedule, now)?;
        }
        Ok(())
    }

    fn follow_the_clock(&mut self, now: Timestamp) {
        for (mut schedule, mut next) in self.schedules.left_ahead(now) {
            while self.has_run_at(&schedule, next) {
                next += 1_000;
            }
            info!(schedule = schedule.name, "the clock went back");
            schedule.next_ms = next;
            self.schedules.save_or_hold(schedule);
        }
    }

    fn has_run_at(&self, schedule: &Schedule, due_ms: i64) -> bool {
        schedule.runs.iter().any(|run| run.due_ms == due_ms)
            || self
                .requested(&schedule.client, &schedule.request_id(due_ms))
                .is_some()
    }

    fn launch_schedule(&mut self, mut schedule: Schedule, now: Timestamp) -> Result<(), String> {
        let due = schedule.next_ms;
        let next = schedule.next_on_time(now);
        if now.as_millisecond() - due > LATEST_START_MS {
            self.skip_run(schedule, next, |schedule| slept_until(schedule, now));
            return Ok(());
        }
        let previous = schedule
            .runs
            .iter()
            .filter(|run| run.state.is_open())
            .find_map(|run| run.job);
        if let Some(job) = previous {
            self.skip_run(schedule, next, |_| {
                format!("the previous run, job {}, had not ended", job.0)
            });
            return Ok(());
        }
        if let Some(reason) = self.waits_for_a_node(&schedule) {
            self.skip_run(schedule, next, |_| reason);
            return Ok(());
        }
        let ready = self
            .launchable(&schedule)
            .and_then(|executable| Ok((executable, next?)));
        let (executable, next) = match ready {
            Ok(ready) => ready,
            Err(reason) => {
                self.pause_schedule(schedule, reason);
                return Ok(());
            }
        };
        schedule.next_ms = next;
        schedule.record(due, RunState::Starting, None);
        if let Err(error) = self.schedules.save(schedule.clone()) {
            warn!(schedule = schedule.name, "did not run: {error}");
            if let Some(run) = schedule.runs.last_mut() {
                run.state = RunState::Failed;
                run.reason = Some(error);
            }
            self.schedules.hold(schedule);
            return Ok(());
        }
        let launch = Launch {
            program: schedule.program.clone(),
            digest: executable.digest(),
            arguments: Arguments::Text(schedule.arguments.clone()),
            request_id: schedule.request_id(due),
            public: Vec::new(),
            confidential: Vec::new(),
        };
        let started = self.start_executable(schedule.client.clone(), executable, launch)?;
        if let Some(run) = schedule.runs.last_mut() {
            match started {
                Ok(job) => {
                    info!(schedule = schedule.name, job = job.0, "launched a run");
                    run.job = Some(job);
                    run.state = self.run_state(job);
                }
                Err(error) => {
                    run.state = RunState::Failed;
                    run.reason = Some(api_rpc_error(error).message);
                }
            }
        }
        self.schedules.save_or_hold(schedule);
        Ok(())
    }

    pub(super) fn record_run_end(&mut self, job: JobId, status: JobStatus) {
        let Some(mut schedule) = self.schedules.running(job).cloned() else {
            return;
        };
        for run in &mut schedule.runs {
            if run.job == Some(job) {
                run.state = ended_as(status);
            }
        }
        self.schedules.save_or_hold(schedule);
    }

    pub(super) fn look_again(&self) -> BoxFuture<'static, ()> {
        let Some(next) = self.schedules.next_due() else {
            return Box::pin(std::future::pending());
        };
        let left = next.saturating_sub(self.clock.now().as_millisecond());
        let left = Duration::from_millis(u64::try_from(left).unwrap_or(0));
        self.clock.wait(left.min(LOOK_AGAIN))
    }
}

fn no_such_schedule(name: &str) -> RpcError {
    RpcError::new(NOT_FOUND, format!("there is no schedule `{name}`"))
}
