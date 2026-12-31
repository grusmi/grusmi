use grusmi_abi::{
    BlockReason, CLI_USER, Dur, Grant, JobSpec, LockMode, Pid, ProcessState, SYS_ACQUIRE, SYS_EXIT,
    SYS_MEM_READ, ToolCall, TraceEvent, Ts, uncovered,
};
use serde_json::Value;

use super::instructions::with_pairs;
use super::{Kernel, TimerPurpose};
use crate::pcb::Blocking;
use crate::refusal::Target;
use crate::resources::{Acquired, Granted, LockInfo, Wanted};

const DEFAULT_TIMEOUT_SECS: u64 = 300;
const MAX_TIMEOUT_SECS: u64 = 3_600;

fn mode(arguments: &Value) -> Result<Option<LockMode>, String> {
    match arguments.get("mode") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => match text.as_str() {
            "read" => Ok(Some(LockMode::Read)),
            "write" => Ok(Some(LockMode::Write)),
            "use" => Ok(Some(LockMode::Use)),
            other => Err(format!("unknown mode `{other}`")),
        },
        Some(_) => Err("`mode` must be a string".to_owned()),
    }
}

fn name(arguments: &Value) -> Result<String, String> {
    arguments
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "`name` is required".to_owned())
}

impl Kernel {
    pub(super) fn ceiling(&self, user: &str) -> Vec<Grant> {
        match self.config.users.get(user) {
            Some(grants) => with_pairs(grants.clone()),
            None if user == CLI_USER => Grant::everything(),
            None => Vec::new(),
        }
    }

    pub(super) fn grants_for(&self, job_spec: &JobSpec) -> Vec<Grant> {
        match &job_spec.capabilities {
            Some(grants) => with_pairs(grants.clone()),
            None => self.ceiling(&job_spec.user),
        }
    }

    pub(super) fn denied(&self, job_spec: &JobSpec) -> Option<String> {
        let granted = self.grants_for(job_spec);
        uncovered(&self.ceiling(&job_spec.user), &granted).map(|extra| {
            format!(
                "capability `{extra}` is not granted to user `{}`",
                job_spec.user
            )
        })
    }

    pub(super) fn names_a_lock(&self, name: &str) -> bool {
        self.config.classes.iter().any(|class| class.name == name)
    }

    pub(super) fn offers(&self, pid: Pid, tool: &str) -> bool {
        self.processes.get(&pid).is_some_and(|pcb| {
            tool == SYS_EXIT
                || (tool == SYS_MEM_READ && pcb.memory.has_outside())
                || Grant::allows_tool(&pcb.grants, tool)
        }) && (tool == SYS_EXIT || !self.has_spent_its_actions(pid))
            && !self.has_sent_its_messages(pid, tool)
    }

    fn give(&mut self, now: Ts, grants: Vec<Granted>) {
        for Granted {
            pid,
            lock,
            owner_died,
        } in grants
        {
            self.lock_granted(now, pid, lock, owner_died);
        }
    }

    pub(super) fn drop_locks(&mut self, now: Ts, pid: Pid) {
        let grants = self.manager.process_gone(pid);
        self.give(now, grants);
    }

    pub fn locks(&self) -> Vec<LockInfo> {
        self.manager.locks()
    }

    pub(super) fn check_locks(&self) -> Result<(), String> {
        self.manager.check()?;
        for pcb in self.processes.values() {
            let waits_for_lock = matches!(
                pcb.state,
                ProcessState::Blocked(BlockReason::Resource)
                    | ProcessState::Suspended(BlockReason::Resource)
            );
            if waits_for_lock
                && self.manager.waiting(pcb.id).is_none()
                && !self.wakeups.contains(&pcb.id)
            {
                return Err(format!(
                    "process {} is blocked on a lock it does not wait for",
                    pcb.id.0
                ));
            }
        }
        Ok(())
    }

    pub(super) fn sys_acquire(&mut self, now: Ts, pid: Pid, call: ToolCall) {
        let request = name(&call.arguments).and_then(|name| Ok((name, mode(&call.arguments)?)));
        let (lock, wanted) = match request {
            Ok(request) => request,
            Err(reason) => return self.reply(pid, call.id, format!("error: EINVAL: {reason}")),
        };
        let Some(pcb) = self.processes.get(&pid) else {
            return;
        };
        let job = pcb.job;
        let blocked = pcb.blocking.is_some();
        let granted = lock.starts_with("job/")
            || Grant::allows_resource(&pcb.grants, &lock, wanted.unwrap_or(LockMode::Use));
        if !granted {
            let text = if self.names_a_lock(&lock) {
                self.record_denial(pid, SYS_ACQUIRE, Target::plain(&lock))
            } else {
                format!("error: EPERM: `{lock}` is not granted")
            };
            return self.reply(pid, call.id, text);
        }
        if self.refuse(pid, &call) {
            return;
        }
        let timeout = call
            .arguments
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .min(MAX_TIMEOUT_SECS);
        let waits = self.waits();
        let request = Wanted {
            name: &lock,
            mode: wanted,
            wait: timeout > 0 && !blocked,
        };
        match self.manager.acquire_with(job, pid, &request, &waits) {
            Acquired::Granted { owner_died } => {
                self.trace.push(TraceEvent::LockGranted {
                    pid,
                    lock: lock.clone(),
                });
                self.reply(pid, call.id, granted_text(owner_died));
            }
            Acquired::Busy if timeout > 0 => self.put_off(pid, call.id),
            Acquired::Busy => self.reply(pid, call.id, format!("error: EBUSY: `{lock}` is held")),
            Acquired::Held => self.reply(
                pid,
                call.id,
                format!("error: EDEADLK: `{lock}` is already held by you"),
            ),
            Acquired::Deadlock(cycle) => {
                self.trace.push(TraceEvent::LockDeadlock {
                    pid,
                    lock: lock.clone(),
                });
                self.reply(
                    pid,
                    call.id,
                    format!("error: EDEADLK: waiting for `{lock}` would deadlock: {cycle}"),
                );
            }
            Acquired::Invalid(reason) => {
                self.reply(pid, call.id, format!("error: EINVAL: {reason}"));
            }
            Acquired::Queued => {
                self.trace.push(TraceEvent::LockQueued {
                    pid,
                    lock: lock.clone(),
                });
                let timer = self.set_timer(
                    now.plus(Dur::from_secs(timeout)),
                    TimerPurpose::Acquire(pid),
                );
                if let Some(pcb) = self.processes.get_mut(&pid) {
                    pcb.acquire_timer = Some(timer);
                    pcb.blocking = Some(Blocking {
                        call_id: call.id,
                        reason: BlockReason::Resource,
                        question: None,
                        done: false,
                        timeout_secs: timeout,
                    });
                }
            }
        }
    }

    pub(super) fn sys_release(&mut self, now: Ts, pid: Pid, call: ToolCall) {
        let lock = match name(&call.arguments) {
            Ok(lock) => lock,
            Err(reason) => return self.reply(pid, call.id, format!("error: EINVAL: {reason}")),
        };
        let Some(job) = self.processes.get(&pid).map(|pcb| pcb.job) else {
            return;
        };
        match self.manager.release(job, pid, &lock) {
            Ok(grants) => {
                self.reply(pid, call.id, "released");
                self.give(now, grants);
            }
            Err(reason) => self.reply(pid, call.id, format!("error: EPERM: {reason}")),
        }
    }

    fn lock_granted(&mut self, now: Ts, pid: Pid, lock: String, owner_died: bool) {
        self.trace.push(TraceEvent::LockGranted { pid, lock });
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        let timer = pcb.acquire_timer.take();
        let waiting = pcb
            .blocking
            .as_ref()
            .filter(|blocking| blocking.reason == BlockReason::Resource && !blocking.done)
            .map(|blocking| blocking.call_id.clone());
        if let Some(timer) = timer {
            self.cancel_timer(timer);
        }
        let Some(call_id) = waiting else {
            return;
        };
        self.reply(pid, call_id, granted_text(owner_died));
        self.resolve_block(now, pid);
    }

    pub(super) fn acquire_timed_out(&mut self, now: Ts, pid: Pid) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.acquire_timer = None;
        let Some((lock, _)) = self.manager.waiting(pid) else {
            return;
        };
        let Some(grants) = self.manager.cancel_wait(pid) else {
            return;
        };
        self.trace.push(TraceEvent::LockTimedOut {
            pid,
            lock: lock.clone(),
        });
        let waiting = self.processes.get(&pid).and_then(|pcb| {
            pcb.blocking
                .as_ref()
                .filter(|blocking| blocking.reason == BlockReason::Resource && !blocking.done)
                .map(|blocking| (blocking.call_id.clone(), blocking.timeout_secs))
        });
        if let Some((call_id, secs)) = waiting {
            self.reply(
                pid,
                call_id,
                format!("error: ETIMEDOUT: `{lock}` was not free within {secs} s"),
            );
            self.resolve_block(now, pid);
        }
        self.give(now, grants);
    }
}

fn granted_text(owner_died: bool) -> &'static str {
    if owner_died {
        "acquired (owner_died: the previous holder ended without releasing it; check what it protects)"
    } else {
        "acquired"
    }
}
