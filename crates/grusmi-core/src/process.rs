use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use grusmi_abi::{Budget, CloneMode, JobId, Pid};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    Children(BTreeSet<Pid>),
    Pipe {
        pipe: u64,
        receiving: bool,
        peers: BTreeSet<Pid>,
    },
}

pub type Waits = BTreeMap<Pid, Wait>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Life {
    Alive,
    Zombie,
    Reaped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    Again(String),
    Invalid(String),
    NoChild(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Kill(Pid),
    Wake { waiter: Pid, child: Pid },
    Reparented(Pid),
    JobEnded(JobId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    Ready(Pid),
    Blocked,
    Deadlock(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaped {
    pub ok: bool,
    pub code: u8,
    pub result: String,
    pub forsaken: Vec<Pid>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: Pid,
    pub ppid: Option<Pid>,
    pub tgid: Pid,
    pub job: JobId,
    pub mode: Option<CloneMode>,
    pub life: Life,
}

pub type Check<'a> = &'a dyn Fn(Pid, &Wait, &Waits) -> Option<String>;

struct Entry {
    job: JobId,
    ppid: Option<Pid>,
    tgid: Pid,
    mode: Option<CloneMode>,
    life: Life,
    ok: bool,
    code: u8,
    result: String,
}

struct Job {
    root: Pid,
    limit: u32,
    budget: Budget,
    warned: bool,
    notified: BTreeSet<Pid>,
    used: u64,
    usage: Usage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub tokens: u64,
    pub turns: u64,
    pub calls: u64,
    pub cost_micros: u64,
    pub faults: u64,
}

struct Node {
    parent: Option<Pid>,
    used: u64,
    limit: Option<u64>,
}

#[derive(Default)]
pub struct Table {
    jobs: BTreeMap<JobId, Job>,
    processes: BTreeMap<Pid, Entry>,
    pending: BTreeMap<Pid, BTreeSet<Pid>>,
    nodes: BTreeMap<Pid, Node>,
}

impl Table {
    pub fn admit(&mut self, job: JobId, pid: Pid, limit: u32, budget: Budget) {
        self.jobs.insert(
            job,
            Job {
                root: pid,
                limit,
                budget,
                warned: false,
                notified: BTreeSet::new(),
                used: 0,
                usage: Usage::default(),
            },
        );
        self.job_step(job, pid);
    }

    pub fn job_step(&mut self, job: JobId, pid: Pid) {
        self.processes.insert(
            pid,
            Entry {
                job,
                ppid: None,
                tgid: pid,
                mode: None,
                life: Life::Alive,
                ok: false,
                code: 0,
                result: String::new(),
            },
        );
        self.nodes.insert(
            pid,
            Node {
                parent: None,
                used: 0,
                limit: None,
            },
        );
    }

    fn alive(&self, job: JobId) -> impl Iterator<Item = Pid> + '_ {
        self.processes
            .iter()
            .filter(move |(_, entry)| entry.job == job && entry.life == Life::Alive)
            .map(|(id, _)| *id)
    }

    pub fn clone_process(
        &mut self,
        parent: Pid,
        child: Pid,
        mode: CloneMode,
        max_tokens: Option<u64>,
    ) -> Result<(), Refused> {
        let entry = self
            .processes
            .get(&parent)
            .filter(|entry| entry.life == Life::Alive)
            .ok_or_else(|| Refused::Invalid(format!("agent {} is not alive", parent.0)))?;
        let job = entry.job;
        let process = entry.tgid;
        let limit = self.jobs.get(&job).map_or(1, |entry| entry.limit);
        if self.alive(job).count() >= limit as usize {
            return Err(Refused::Again(format!(
                "the job already runs {limit} agents (max_processes)"
            )));
        }
        if mode == CloneMode::Thread && max_tokens.is_some() {
            return Err(Refused::Invalid(
                "a thread shares the budget of its process".to_owned(),
            ));
        }
        if let Some(wanted) = max_tokens {
            let left = self.remaining(parent);
            if wanted > left {
                return Err(Refused::Again(format!(
                    "max_tokens {wanted} exceeds the {left} tokens the parent has left"
                )));
            }
        }
        let tgid = if mode == CloneMode::Thread {
            process
        } else {
            child
        };
        self.processes.insert(
            child,
            Entry {
                job,
                ppid: (mode != CloneMode::Thread).then_some(process),
                tgid,
                mode: Some(mode),
                life: Life::Alive,
                ok: false,
                code: 0,
                result: String::new(),
            },
        );
        if mode != CloneMode::Thread {
            self.nodes.insert(
                child,
                Node {
                    parent: Some(process),
                    used: 0,
                    limit: max_tokens,
                },
            );
        }
        Ok(())
    }

    pub fn root(&self, job: JobId) -> Option<Pid> {
        self.jobs.get(&job).map(|entry| entry.root)
    }

    fn forget(&mut self, child: Pid) -> Vec<Pid> {
        let mut forsaken = Vec::new();
        for (waiter, targets) in &mut self.pending {
            if targets.remove(&child) && targets.is_empty() {
                forsaken.push(*waiter);
            }
        }
        for waiter in &forsaken {
            self.pending.remove(waiter);
        }
        forsaken
    }

    fn is_zombie(&self, child: Pid) -> bool {
        self.processes
            .get(&child)
            .is_some_and(|entry| entry.life == Life::Zombie)
    }

    fn notify(&mut self, child: Pid) -> Option<Event> {
        if !self.is_zombie(child) {
            return None;
        }
        let waiter = self
            .pending
            .iter()
            .find(|(_, targets)| targets.contains(&child))
            .map(|(waiter, _)| *waiter)?;
        self.pending.remove(&waiter);
        Some(Event::Wake { waiter, child })
    }

    pub fn exit(&mut self, pid: Pid, ok: bool, code: u8, result: String) -> Vec<Event> {
        let Some(entry) = self.processes.get_mut(&pid) else {
            return Vec::new();
        };
        if entry.life != Life::Alive {
            return Vec::new();
        }
        entry.ok = ok;
        entry.code = code;
        entry.result = result;
        entry.life = Life::Zombie;
        let job = entry.job;
        let tgid = entry.tgid;
        let thread = entry.mode == Some(CloneMode::Thread);
        let ppid = entry.ppid;
        self.pending.remove(&pid);
        let mut events = Vec::new();
        if thread {
            let leader_alive = self
                .processes
                .get(&tgid)
                .is_some_and(|leader| leader.life == Life::Alive);
            if !leader_alive {
                self.set_life(pid, Life::Reaped);
            }
            events.extend(self.notify(pid));
        } else {
            let members: Vec<(Pid, Life)> = self
                .processes
                .iter()
                .filter(|(id, entry)| {
                    **id != pid && entry.tgid == pid && entry.mode == Some(CloneMode::Thread)
                })
                .map(|(id, entry)| (*id, entry.life))
                .collect();
            for (member, life) in members {
                match life {
                    Life::Alive => events.push(Event::Kill(member)),
                    Life::Zombie => self.set_life(member, Life::Reaped),
                    Life::Reaped => {}
                }
            }
            let children: Vec<Pid> = self
                .processes
                .iter()
                .filter(|(_, entry)| entry.ppid == Some(pid) && entry.life != Life::Reaped)
                .map(|(id, _)| *id)
                .collect();
            for child in children {
                if let Some(entry) = self.processes.get_mut(&child) {
                    entry.ppid = None;
                }
                events.push(Event::Reparented(child));
                if self.is_zombie(child) {
                    self.set_life(child, Life::Reaped);
                }
            }
            match ppid {
                None => self.set_life(pid, Life::Reaped),
                Some(_) => events.extend(self.notify(pid)),
            }
        }
        if !self.open(job) {
            events.push(Event::JobEnded(job));
        }
        events
    }

    fn open(&self, job: JobId) -> bool {
        self.alive(job).next().is_some()
    }

    fn set_life(&mut self, pid: Pid, life: Life) {
        if let Some(entry) = self.processes.get_mut(&pid) {
            entry.life = life;
            if life == Life::Reaped {
                entry.result = String::new();
            }
        }
    }

    pub fn wait(
        &mut self,
        pid: Pid,
        target: Option<Pid>,
        check: Check<'_>,
    ) -> Result<WaitOutcome, Refused> {
        let entry = self
            .processes
            .get(&pid)
            .filter(|entry| entry.life == Life::Alive)
            .ok_or_else(|| Refused::Invalid(format!("agent {} is not alive", pid.0)))?;
        if self.pending.contains_key(&pid) {
            return Err(Refused::Invalid("the agent is already waiting".to_owned()));
        }
        let process = entry.tgid;
        let targets: BTreeSet<Pid> = match target {
            Some(target) => {
                let known = self.processes.get(&target).filter(|child| {
                    target != pid
                        && child.life != Life::Reaped
                        && match child.mode {
                            Some(CloneMode::Thread) => child.tgid == process,
                            Some(_) => child.ppid == Some(process),
                            None => false,
                        }
                });
                if known.is_none() {
                    return Err(Refused::NoChild(format!(
                        "agent {} is not a child of agent {}",
                        target.0, pid.0
                    )));
                }
                BTreeSet::from([target])
            }
            None => self
                .processes
                .iter()
                .filter(|(_, child)| {
                    child.ppid == Some(process)
                        && child.life != Life::Reaped
                        && child.mode != Some(CloneMode::Thread)
                })
                .map(|(id, _)| *id)
                .collect(),
        };
        if targets.is_empty() {
            return Err(Refused::NoChild("no child to wait for".to_owned()));
        }
        if let Some(ready) = targets.iter().copied().find(|id| self.is_zombie(*id)) {
            return Ok(WaitOutcome::Ready(ready));
        }
        let wait = Wait::Children(targets.clone());
        if let Some(cycle) = check(pid, &wait, &self.waits()) {
            return Ok(WaitOutcome::Deadlock(cycle));
        }
        self.pending.insert(pid, targets);
        Ok(WaitOutcome::Blocked)
    }

    pub fn cancel(&mut self, pid: Pid) {
        self.pending.remove(&pid);
    }

    pub fn reap(&mut self, waiter: Pid, child: Pid) -> Result<Reaped, String> {
        let entry = self
            .processes
            .get_mut(&child)
            .filter(|entry| entry.life == Life::Zombie)
            .ok_or_else(|| format!("process {} is not a zombie", child.0))?;
        entry.life = Life::Reaped;
        let (ok, code, result) = (entry.ok, entry.code, mem::take(&mut entry.result));
        self.pending.remove(&waiter);
        Ok(Reaped {
            ok,
            code,
            result,
            forsaken: self.forget(child),
        })
    }

    fn path(&self, pid: Pid) -> Vec<Pid> {
        let mut path = Vec::new();
        let mut next = self.processes.get(&pid).map(|entry| entry.tgid);
        while let Some(node) = next {
            path.push(node);
            next = self.nodes.get(&node).and_then(|entry| entry.parent);
        }
        path
    }

    pub fn descends_from(&self, pid: Pid, ancestor: Pid) -> bool {
        self.path(pid).contains(&ancestor)
    }

    pub fn children(&self, pid: Pid) -> Vec<Pid> {
        self.processes
            .iter()
            .filter(|(id, entry)| {
                **id != pid
                    && match entry.mode {
                        Some(CloneMode::Thread) => entry.tgid == pid,
                        _ => self.nodes.get(id).and_then(|node| node.parent) == Some(pid),
                    }
            })
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn remaining(&self, pid: Pid) -> u64 {
        let job = self
            .processes
            .get(&pid)
            .and_then(|entry| self.jobs.get(&entry.job))
            .map_or(u64::MAX, |job| {
                job.budget.hard_tokens.saturating_sub(job.used)
            });
        self.path(pid)
            .iter()
            .filter_map(|node| self.nodes.get(node))
            .filter_map(|node| node.limit.map(|limit| limit.saturating_sub(node.used)))
            .min()
            .unwrap_or(u64::MAX)
            .min(job)
    }

    pub fn exhausted(&self, job: JobId) -> bool {
        self.jobs
            .get(&job)
            .is_some_and(|entry| entry.used >= entry.budget.hard_tokens)
    }

    pub fn charge(&mut self, pid: Pid, tokens: u64) -> Vec<Pid> {
        let path = self.path(pid);
        for node in &path {
            if let Some(entry) = self.nodes.get_mut(node) {
                entry.used = entry.used.saturating_add(tokens);
            }
        }
        let job = self.processes.get(&pid).map(|entry| entry.job);
        if let Some(entry) = job.and_then(|job| self.jobs.get_mut(&job)) {
            entry.used = entry.used.saturating_add(tokens);
        }
        if let Some(job) = job.filter(|job| self.exhausted(*job)) {
            let (mut spenders, others): (Vec<Pid>, Vec<Pid>) =
                self.alive(job).partition(|id| path.contains(id));
            spenders.reverse();
            spenders.extend(others);
            return spenders;
        }
        let exceeded = path.iter().rev().copied().find(|node| {
            self.nodes
                .get(node)
                .is_some_and(|entry| entry.limit.is_some_and(|limit| entry.used >= limit))
        });
        let Some(top) = exceeded else {
            return Vec::new();
        };
        self.processes
            .iter()
            .filter(|(id, entry)| entry.life == Life::Alive && self.path(**id).contains(&top))
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn cross_soft(&mut self, job: JobId) -> bool {
        let Some(entry) = self.jobs.get_mut(&job) else {
            return false;
        };
        if entry.warned || entry.used < entry.budget.soft_tokens {
            return false;
        }
        entry.warned = true;
        true
    }

    pub fn take_warning(&mut self, pid: Pid) -> bool {
        let Some(job) = self.processes.get(&pid).map(|entry| entry.job) else {
            return false;
        };
        let Some(entry) = self.jobs.get_mut(&job) else {
            return false;
        };
        entry.warned && entry.notified.insert(pid)
    }

    pub fn inherit_warning(&mut self, parent: Pid, child: Pid) {
        let Some(job) = self.processes.get(&parent).map(|entry| entry.job) else {
            return;
        };
        if let Some(entry) = self.jobs.get_mut(&job)
            && entry.notified.contains(&parent)
        {
            entry.notified.insert(child);
        }
    }

    pub fn budget(&self, job: JobId) -> Option<(Budget, bool)> {
        self.jobs
            .get(&job)
            .map(|entry| (entry.budget, entry.warned))
    }

    pub fn used(&self, job: JobId) -> u64 {
        self.jobs.get(&job).map_or(0, |entry| entry.used)
    }

    pub fn account(&mut self, job: JobId, calls: u64, cost_micros: u64) {
        if let Some(entry) = self.jobs.get_mut(&job) {
            entry.usage.turns += 1;
            entry.usage.calls += calls;
            entry.usage.cost_micros = entry.usage.cost_micros.saturating_add(cost_micros);
        }
    }

    pub fn account_call(&mut self, job: JobId) {
        if let Some(entry) = self.jobs.get_mut(&job) {
            entry.usage.calls += 1;
        }
    }

    pub fn fault(&mut self, job: JobId) {
        if let Some(entry) = self.jobs.get_mut(&job) {
            entry.usage.faults += 1;
        }
    }

    pub fn usage(&self, job: JobId) -> Usage {
        self.jobs
            .get(&job)
            .map_or_else(Usage::default, |entry| Usage {
                tokens: entry.used,
                ..entry.usage
            })
    }

    pub fn waits(&self) -> Waits {
        self.pending
            .iter()
            .map(|(pid, targets)| (*pid, Wait::Children(targets.clone())))
            .collect()
    }

    pub fn info(&self, pid: Pid) -> Option<ProcessInfo> {
        self.processes.get(&pid).map(|entry| ProcessInfo {
            pid,
            ppid: entry.ppid,
            tgid: entry.tgid,
            job: entry.job,
            mode: entry.mode,
            life: entry.life,
        })
    }

    pub fn processes(&self) -> Vec<ProcessInfo> {
        self.processes
            .keys()
            .filter_map(|pid| self.info(*pid))
            .collect()
    }

    pub fn check(&self) -> Result<(), String> {
        for (id, entry) in &self.processes {
            if let Some(ppid) = entry.ppid
                && !self.processes.contains_key(&ppid)
            {
                return Err(format!("process {} has an unknown parent", id.0));
            }
            let leader = self
                .processes
                .get(&entry.tgid)
                .ok_or_else(|| format!("process {} has an unknown leader", id.0))?;
            if leader.tgid != entry.tgid {
                return Err(format!(
                    "process {} follows a leader that is a thread",
                    id.0
                ));
            }
        }
        for (waiter, targets) in &self.pending {
            let alive = self
                .processes
                .get(waiter)
                .is_some_and(|entry| entry.life == Life::Alive);
            if !alive {
                return Err(format!("process {} waits but is not alive", waiter.0));
            }
            if targets
                .iter()
                .any(|target| !self.processes.contains_key(target))
            {
                return Err(format!("process {} waits for an unknown process", waiter.0));
            }
        }
        for (job, entry) in &self.jobs {
            if self.alive(*job).count() > entry.limit as usize {
                return Err(format!("job {} runs more than max_processes", job.0));
            }
        }
        Ok(())
    }
}
