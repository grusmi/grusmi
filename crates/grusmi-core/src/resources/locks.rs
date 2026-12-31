use std::collections::{BTreeMap, BTreeSet, VecDeque};

use grusmi_abi::{JobId, LockClass, LockMode, Pid};

use crate::process::{Wait, Waits};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum LockKey {
    Class(String),
    Job(JobId, String),
}

impl LockKey {
    pub(super) fn name(&self) -> String {
        match self {
            LockKey::Class(name) => name.clone(),
            LockKey::Job(_, name) => format!("job/{name}"),
        }
    }

    fn name_for_others(&self) -> String {
        match self {
            LockKey::Class(name) => format!("`{name}`"),
            LockKey::Job(..) => "a job lock".to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Lock {
    pub(super) class: LockClass,
    pub(super) holders: Vec<(Pid, LockMode)>,
    pub(super) queue: VecDeque<(Pid, LockMode)>,
    pub(super) abandoned: bool,
}

impl Lock {
    pub(super) fn new(class: LockClass) -> Lock {
        Lock {
            class,
            holders: Vec::new(),
            queue: VecDeque::new(),
            abandoned: false,
        }
    }

    pub(super) fn fits(&self, mode: LockMode) -> bool {
        let room = self.holders.len() < self.class.capacity as usize;
        if !self.class.rw {
            return room;
        }
        match mode {
            LockMode::Read => {
                room && !self
                    .holders
                    .iter()
                    .any(|(_, held)| *held == LockMode::Write)
            }
            LockMode::Write | LockMode::Use => self.holders.is_empty(),
        }
    }

    pub(super) fn holds(&self, pid: Pid) -> bool {
        self.holders.iter().any(|(holder, _)| *holder == pid)
    }

    pub(super) fn grant_queued(&mut self) -> Vec<(Pid, bool)> {
        let mut granted = Vec::new();
        while let Some(&(pid, mode)) = self.queue.front() {
            if !self.fits(mode) {
                break;
            }
            self.queue.pop_front();
            self.holders.push((pid, mode));
            granted.push((pid, std::mem::take(&mut self.abandoned)));
        }
        granted
    }

    pub(super) fn check(&self, name: &str) -> Result<(), String> {
        let writers = self
            .holders
            .iter()
            .filter(|(_, mode)| *mode == LockMode::Write)
            .count();
        if self.holders.len() > self.class.capacity as usize {
            return Err(format!("lock `{name}` exceeds its capacity"));
        }
        if self.class.rw && writers > 0 && self.holders.len() > 1 {
            return Err(format!(
                "lock `{name}` has a writer alongside other holders"
            ));
        }
        if let Some((pid, _)) = self.queue.iter().find(|(pid, _)| self.holds(*pid)) {
            return Err(format!("process {} holds and waits for `{name}`", pid.0));
        }
        Ok(())
    }
}

pub(super) enum Request<'a> {
    Lock(&'a LockKey, LockMode),
    Wait(&'a Wait),
}

fn satisfied(wait: &Wait, blocked: &BTreeSet<Pid>) -> bool {
    let (Wait::Children(targets) | Wait::Pipe { peers: targets, .. }) = wait;
    targets.iter().any(|target| !blocked.contains(target))
}

pub(super) fn deadlock(
    locks: &BTreeMap<LockKey, Lock>,
    pid: Pid,
    request: Request<'_>,
    waits: &Waits,
) -> Option<String> {
    let mut future = locks.clone();
    let mut pending = waits.clone();
    match request {
        Request::Lock(key, mode) => future.get_mut(key)?.queue.push_back((pid, mode)),
        Request::Wait(wait) => {
            pending.insert(pid, wait.clone());
        }
    }
    loop {
        let blocked: BTreeSet<Pid> = future
            .values()
            .flat_map(|lock| lock.queue.iter().map(|(waiter, _)| *waiter))
            .chain(pending.keys().copied())
            .collect();
        let mut changed = false;
        for lock in future.values_mut() {
            let before = lock.holders.len();
            lock.holders.retain(|(holder, _)| blocked.contains(holder));
            changed |= lock.holders.len() != before;
            changed |= !lock.grant_queued().is_empty();
        }
        let done: Vec<Pid> = pending
            .iter()
            .filter(|(_, wait)| satisfied(wait, &blocked))
            .map(|(waiter, _)| *waiter)
            .collect();
        changed |= !done.is_empty();
        for waiter in done {
            pending.remove(&waiter);
        }
        if !changed {
            break;
        }
    }
    let stuck = match request {
        Request::Lock(key, _) => future
            .get(key)
            .is_some_and(|lock| lock.queue.iter().any(|(waiter, _)| *waiter == pid)),
        Request::Wait(_) => pending.contains_key(&pid),
    };
    if !stuck {
        return None;
    }
    let locked = future.iter().flat_map(|(key, lock)| {
        let holders: Vec<String> = lock
            .holders
            .iter()
            .map(|(holder, _)| format!("agent {}", holder.0))
            .collect();
        lock.queue.iter().map(move |(waiter, _)| {
            let by = if holders.is_empty() {
                "queued behind a writer".to_owned()
            } else {
                format!("held by {}", holders.join(", "))
            };
            format!(
                "agent {} waits for {} ({by})",
                waiter.0,
                key.name_for_others()
            )
        })
    });
    let processes = pending.iter().map(|(waiter, wait)| match wait {
        Wait::Children(targets) => {
            let targets: Vec<String> = targets
                .iter()
                .map(|target| format!("agent {}", target.0))
                .collect();
            format!("agent {} waits for {}", waiter.0, targets.join(" or "))
        }
        Wait::Pipe {
            pipe,
            receiving,
            peers,
        } => {
            let (verb, holders) = if *receiving {
                ("receive from", "writers")
            } else {
                ("send to", "readers")
            };
            let peers: Vec<String> = peers
                .iter()
                .map(|peer| format!("agent {}", peer.0))
                .collect();
            format!(
                "agent {} waits to {verb} pipe {pipe} ({holders}: {})",
                waiter.0,
                peers.join(", ")
            )
        }
    });
    let cycle: Vec<String> = locked.chain(processes).collect();
    Some(cycle.join("; "))
}
