mod locks;

use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::{ClassSpec, JobId, LockClass, LockMode, Pid, valid_class_name};

use locks::{Lock, LockKey, Request, deadlock};

use crate::process::{Wait, Waits};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Granted {
    pub pid: Pid,
    pub lock: String,
    pub owner_died: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Acquired {
    Granted { owner_died: bool },
    Queued,
    Busy,
    Held,
    Deadlock(String),
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockInfo {
    pub name: String,
    pub job: Option<JobId>,
    pub capacity: u32,
    pub holders: Vec<(Pid, LockMode)>,
    pub waiters: Vec<(Pid, LockMode)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted<'a> {
    pub name: &'a str,
    pub mode: Option<LockMode>,
    pub wait: bool,
}

pub struct Manager {
    classes: BTreeMap<String, LockClass>,
    locks: BTreeMap<LockKey, Lock>,
}

const JOB_LOCK: LockClass = LockClass {
    capacity: 1,
    rw: true,
};

fn granted(key: &LockKey, holders: Vec<(Pid, bool)>) -> Vec<Granted> {
    holders
        .into_iter()
        .map(|(pid, owner_died)| Granted {
            pid,
            lock: key.name(),
            owner_died,
        })
        .collect()
}

fn check_class(class: &ClassSpec) -> Result<(), String> {
    if !valid_class_name(&class.name) {
        return Err(format!(
            "invalid resource name `{}`: use letters, digits, `_`, `-` or `.`",
            class.name
        ));
    }
    if class.lock.capacity == 0 {
        return Err(format!("resource `{}` has zero capacity", class.name));
    }
    Ok(())
}

fn mode_of(name: &str, class: LockClass, mode: Option<LockMode>) -> Result<LockMode, String> {
    match (class.rw, mode) {
        (true, Some(LockMode::Read)) => Ok(LockMode::Read),
        (true, _) => Ok(LockMode::Write),
        (false, Some(LockMode::Read)) => Err(format!("`{name}` has no read mode")),
        (false, _) => Ok(LockMode::Use),
    }
}

impl Manager {
    pub fn new(specs: Vec<ClassSpec>) -> Result<Manager, String> {
        let mut classes = BTreeMap::new();
        let mut locks = BTreeMap::new();
        for class in specs {
            check_class(&class)?;
            locks.insert(LockKey::Class(class.name.clone()), Lock::new(class.lock));
            if classes.insert(class.name.clone(), class.lock).is_some() {
                return Err(format!("duplicate resource `{}`", class.name));
            }
        }
        Ok(Manager { classes, locks })
    }

    fn lock_key(&self, job: JobId, name: &str) -> Result<(LockKey, LockClass), String> {
        if let Some(rest) = name.strip_prefix("job/") {
            if !valid_class_name(rest) {
                return Err(format!("invalid job lock `{name}`"));
            }
            return Ok((LockKey::Job(job, rest.to_owned()), JOB_LOCK));
        }
        self.classes
            .get(name)
            .map(|class| (LockKey::Class(name.to_owned()), *class))
            .ok_or_else(|| format!("unknown lock `{name}`"))
    }

    pub fn would_deadlock(&self, pid: Pid, wait: &Wait, waits: &Waits) -> Option<String> {
        deadlock(&self.locks, pid, Request::Wait(wait), waits)
    }

    pub fn acquire_with(
        &mut self,
        job: JobId,
        pid: Pid,
        wanted: &Wanted<'_>,
        waits: &Waits,
    ) -> Acquired {
        let (key, class) = match self.lock_key(job, wanted.name) {
            Ok(found) => found,
            Err(reason) => return Acquired::Invalid(reason),
        };
        let mode = match mode_of(wanted.name, class, wanted.mode) {
            Ok(mode) => mode,
            Err(reason) => return Acquired::Invalid(reason),
        };
        let lock = self
            .locks
            .entry(key.clone())
            .or_insert_with(|| Lock::new(class));
        if lock.holds(pid) {
            return Acquired::Held;
        }
        if lock.queue.is_empty() && lock.fits(mode) {
            lock.holders.push((pid, mode));
            return Acquired::Granted {
                owner_died: std::mem::take(&mut lock.abandoned),
            };
        }
        if !wanted.wait {
            return Acquired::Busy;
        }
        if let Some(cycle) = deadlock(&self.locks, pid, Request::Lock(&key, mode), waits) {
            return Acquired::Deadlock(cycle);
        }
        if let Some(lock) = self.locks.get_mut(&key) {
            lock.queue.push_back((pid, mode));
        }
        Acquired::Queued
    }

    pub fn release(&mut self, job: JobId, pid: Pid, name: &str) -> Result<Vec<Granted>, String> {
        let (key, _) = self.lock_key(job, name)?;
        let lock = self
            .locks
            .get_mut(&key)
            .filter(|lock| lock.holds(pid))
            .ok_or_else(|| format!("`{name}` is not held"))?;
        lock.holders.retain(|(holder, _)| *holder != pid);
        Ok(granted(&key, lock.grant_queued()))
    }

    pub fn waiting(&self, pid: Pid) -> Option<(String, LockMode)> {
        self.locks.iter().find_map(|(key, lock)| {
            lock.queue
                .iter()
                .find(|(waiter, _)| *waiter == pid)
                .map(|(_, mode)| (key.name(), *mode))
        })
    }

    pub fn cancel_wait(&mut self, pid: Pid) -> Option<Vec<Granted>> {
        let (key, lock) = self
            .locks
            .iter_mut()
            .find(|(_, lock)| lock.queue.iter().any(|(waiter, _)| *waiter == pid))?;
        lock.queue.retain(|(waiter, _)| *waiter != pid);
        Some(granted(key, lock.grant_queued()))
    }

    pub fn process_gone(&mut self, pid: Pid) -> Vec<Granted> {
        let mut grants = Vec::new();
        for (key, lock) in &mut self.locks {
            lock.queue.retain(|(waiter, _)| *waiter != pid);
            let before = lock.holders.len();
            lock.holders.retain(|(holder, _)| *holder != pid);
            if lock.holders.len() != before {
                lock.abandoned = true;
            }
            grants.extend(granted(key, lock.grant_queued()));
        }
        grants
    }

    pub fn job_gone(&mut self, job: JobId) {
        self.locks
            .retain(|key, _| !matches!(key, LockKey::Job(owner, _) if *owner == job));
    }

    pub fn locks(&self) -> Vec<LockInfo> {
        self.locks
            .iter()
            .map(|(key, lock)| LockInfo {
                name: key.name(),
                job: match key {
                    LockKey::Class(_) => None,
                    LockKey::Job(job, _) => Some(*job),
                },
                capacity: lock.class.capacity,
                holders: lock.holders.clone(),
                waiters: lock.queue.iter().copied().collect(),
            })
            .collect()
    }

    pub fn check(&self) -> Result<(), String> {
        let mut waits = BTreeSet::new();
        for (key, lock) in &self.locks {
            lock.check(&key.name())?;
            for (waiter, _) in &lock.queue {
                if !waits.insert(*waiter) {
                    return Err(format!("process {} waits for two locks", waiter.0));
                }
            }
        }
        Ok(())
    }
}
