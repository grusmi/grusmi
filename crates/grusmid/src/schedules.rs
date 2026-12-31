use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use grusmi_abi::JobId;
use grusmi_abi::control::Client;
use grusmi_abi::gained::Fact;
use grusmi_abi::schedule::{RunState, ScheduleRow, ScheduleRun};
use grusmi_runtime::{private_folder, write_durably};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::every::Every;

const SUFFIX: &str = ".json";
const KEPT_RUNS: usize = 20;
pub const LATEST_START_MS: i64 = 60_000;
const SECOND_MS: i64 = 1_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub due_ms: i64,
    pub state: RunState,
    #[serde(default)]
    pub job: Option<JobId>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub name: String,
    #[serde(default)]
    pub id: String,
    pub program: String,
    pub every: String,
    pub zone: String,
    pub arguments: BTreeMap<String, String>,
    #[serde(default)]
    pub public: BTreeSet<String>,
    #[serde(default)]
    pub granted: Vec<Fact>,
    pub client: Client,
    pub next_ms: i64,
    #[serde(default)]
    pub paused: Option<String>,
    #[serde(default)]
    pub runs: Vec<Run>,
}

fn instant(ms: i64) -> Timestamp {
    Timestamp::from_millisecond(ms).unwrap_or(Timestamp::MAX)
}

pub fn find_zone(name: &str) -> Result<TimeZone, String> {
    TimeZone::get(name)
        .map_err(|_| format!("there is no time zone `{name}`; write a name such as America/Lima"))
}

impl Schedule {
    pub fn following(&self, now: Timestamp) -> Result<i64, String> {
        let every = Every::parse(&self.every)?;
        let zone = find_zone(&self.zone)?;
        let next = every.following(instant(self.next_ms), now, &zone);
        Ok(next.as_millisecond())
    }

    pub fn next_on_time(&self, now: Timestamp) -> Result<i64, String> {
        let earliest = now.as_millisecond().saturating_sub(LATEST_START_MS);
        self.following(instant(earliest.saturating_sub(1)))
    }

    pub fn after_the_clock_went_back(&self, now: Timestamp) -> Option<i64> {
        if self.paused.is_some() {
            return None;
        }
        let step = Every::parse(&self.every).ok()?.interval()? * SECOND_MS;
        let next = now.as_millisecond().saturating_add(step);
        (self.next_ms > next.saturating_add(LATEST_START_MS)).then_some(next)
    }

    pub fn is_due(&self, now: Timestamp) -> bool {
        self.paused.is_none() && self.next_ms <= now.as_millisecond()
    }

    pub fn record(&mut self, due_ms: i64, state: RunState, reason: Option<String>) {
        self.runs.push(Run {
            due_ms,
            state,
            job: None,
            reason,
        });
        while self.runs.len() > KEPT_RUNS {
            let oldest = self.runs.iter().position(|run| !run.state.is_open());
            self.runs.remove(oldest.unwrap_or(0));
        }
    }

    pub fn request_id(&self, due_ms: i64) -> String {
        if self.id.is_empty() {
            return format!("schedule/{}/{due_ms}", self.name);
        }
        format!("schedule/{}/{}/{due_ms}", self.name, self.id)
    }

    pub fn written(&self, ms: i64) -> String {
        let zone = find_zone(&self.zone).unwrap_or(TimeZone::UTC);
        let at = instant(ms);
        format!("{:.0}", at.display_with_offset(zone.to_offset(at)))
    }

    pub fn row(&self) -> ScheduleRow {
        let next_ms = self.paused.is_none().then_some(self.next_ms);
        ScheduleRow {
            name: self.name.clone(),
            program: self.program.clone(),
            every: self.every.clone(),
            zone: self.zone.clone(),
            inputs: self.arguments.keys().cloned().collect(),
            paused: self.paused.clone(),
            next_ms,
            next: next_ms.map(|ms| self.written(ms)),
            runs: self
                .runs
                .iter()
                .map(|run| ScheduleRun {
                    due_ms: run.due_ms,
                    due: self.written(run.due_ms),
                    state: run.state,
                    job: run.job,
                    reason: run.reason.clone(),
                })
                .collect(),
        }
    }
}

pub struct Schedules {
    dir: PathBuf,
    entries: BTreeMap<String, Schedule>,
    unreadable: BTreeMap<String, String>,
}

fn read(path: &Path, name: &str) -> Result<Schedule, String> {
    let shown = path.display();
    let text =
        fs::read_to_string(path).map_err(|error| format!("cannot read `{shown}`: {error}"))?;
    let schedule: Schedule = serde_json::from_str(&text)
        .map_err(|error| format!("`{shown}` is not a schedule: {error}"))?;
    if schedule.name != name {
        return Err(format!("`{shown}` holds the schedule of another name"));
    }
    Ok(schedule)
}

impl Schedules {
    pub fn open(dir: &Path) -> Result<Schedules, String> {
        let shown = dir.display();
        private_folder(dir)?;
        let listing =
            fs::read_dir(dir).map_err(|error| format!("cannot read `{shown}`: {error}"))?;
        let mut schedules = Schedules {
            dir: dir.to_path_buf(),
            entries: BTreeMap::new(),
            unreadable: BTreeMap::new(),
        };
        for item in listing {
            let path = item
                .map_err(|error| format!("cannot read `{shown}`: {error}"))?
                .path();
            let file = path.file_name().and_then(|file| file.to_str());
            let Some(name) = file.and_then(|file| file.strip_suffix(SUFFIX)) else {
                continue;
            };
            match read(&path, name) {
                Ok(schedule) => {
                    schedules.entries.insert(name.to_owned(), schedule);
                }
                Err(problem) => {
                    schedules.unreadable.insert(name.to_owned(), problem);
                }
            }
        }
        Ok(schedules)
    }

    pub fn problems(&self) -> impl Iterator<Item = &String> {
        self.unreadable.values()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name) || self.unreadable.contains_key(name)
    }

    pub fn get(&self, name: &str) -> Option<&Schedule> {
        self.entries.get(name)
    }

    pub fn all(&self) -> Vec<Schedule> {
        self.entries.values().cloned().collect()
    }

    pub fn due(&self, now: Timestamp) -> Vec<Schedule> {
        self.entries
            .values()
            .filter(|schedule| schedule.is_due(now))
            .cloned()
            .collect()
    }

    pub fn left_ahead(&self, now: Timestamp) -> Vec<(Schedule, i64)> {
        self.entries
            .values()
            .filter_map(|schedule| {
                let next = schedule.after_the_clock_went_back(now)?;
                Some((schedule.clone(), next))
            })
            .collect()
    }

    pub fn next_due(&self) -> Option<i64> {
        self.entries
            .values()
            .filter(|schedule| schedule.paused.is_none())
            .map(|schedule| schedule.next_ms)
            .min()
    }

    pub fn running(&self, job: JobId) -> Option<&Schedule> {
        self.entries.values().find(|schedule| {
            schedule
                .runs
                .iter()
                .any(|run| run.job == Some(job) && run.state.is_open())
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}{SUFFIX}"))
    }

    pub fn save(&mut self, schedule: Schedule) -> Result<(), String> {
        let text = serde_json::to_string(&schedule).map_err(|error| error.to_string())?;
        write_durably(&self.path(&schedule.name), &text)?;
        self.hold(schedule);
        Ok(())
    }

    pub fn hold(&mut self, schedule: Schedule) {
        self.entries.insert(schedule.name.clone(), schedule);
    }

    pub fn save_or_hold(&mut self, schedule: Schedule) {
        if let Err(error) = self.save(schedule.clone()) {
            warn!(schedule = schedule.name, "{error}");
            self.hold(schedule);
        }
    }

    pub fn remove(&mut self, name: &str) -> Result<(), String> {
        let path = self.path(name);
        fs::remove_file(&path)
            .map_err(|error| format!("cannot remove `{}`: {error}", path.display()))?;
        self.entries.remove(name);
        self.unreadable.remove(name);
        Ok(())
    }

    pub fn rows(&self) -> Vec<ScheduleRow> {
        let names: BTreeSet<&String> = self.entries.keys().chain(self.unreadable.keys()).collect();
        names
            .into_iter()
            .map(|name| match self.entries.get(name) {
                Some(schedule) => schedule.row(),
                None => ScheduleRow {
                    name: name.clone(),
                    paused: self.unreadable.get(name).cloned(),
                    ..ScheduleRow::default()
                },
            })
            .collect()
    }
}
