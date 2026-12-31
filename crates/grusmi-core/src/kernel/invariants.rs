use grusmi_abi::{BlockReason, ProcessState, RunPhase};

use super::Kernel;
use crate::memory::PageState;

impl Kernel {
    pub fn check_invariants(&self) -> Result<(), String> {
        let active = self.active_count();
        if active > self.config.multiprogramming {
            return Err(format!(
                "{active} active processes exceed multiprogramming {}",
                self.config.multiprogramming
            ));
        }
        for slot in self.cores.values() {
            let calling = self
                .processes
                .values()
                .filter(|pcb| matches!(&pcb.state, ProcessState::Running(RunPhase::Calling { core }) if *core == slot.spec.id))
                .count();
            if calling != slot.in_flight as usize {
                return Err(format!(
                    "core `{}` tracks {} calls but {calling} processes are calling it",
                    slot.spec.id.0, slot.in_flight
                ));
            }
            if slot.in_flight > slot.spec.concurrency {
                return Err(format!("core `{}` exceeds its concurrency", slot.spec.id.0));
            }
        }
        for pcb in self.processes.values() {
            let waiting = matches!(
                pcb.state,
                ProcessState::Ready | ProcessState::Blocked(_) | ProcessState::Suspended(_)
            );
            if waiting && self.table.remaining(pcb.id) == 0 {
                return Err(format!(
                    "process {} waits with its budget exhausted",
                    pcb.id.0
                ));
            }
            if pcb.state == ProcessState::Running(RunPhase::Resolving) {
                return Err(format!(
                    "process {} is still resolving after its step",
                    pcb.id.0
                ));
            }
            if pcb.state == ProcessState::Blocked(BlockReason::Tool)
                && pcb.pending_quick.is_empty()
                && pcb.blocking.is_none()
                && !self.wakeups.contains(&pcb.id)
            {
                return Err(format!(
                    "process {} waits for a tool it did not call",
                    pcb.id.0
                ));
            }
            let outside_pinned = pcb.memory.entries.iter().enumerate().any(|(index, entry)| {
                entry.state != PageState::Resident && pcb.memory.pinned(&pcb.messages, index)
            });
            if outside_pinned {
                return Err(format!(
                    "process {} has a pinned page out of its context",
                    pcb.id.0
                ));
            }
            if pcb.state == ProcessState::New {
                return Err(format!("process {} was never started", pcb.id.0));
            }
            if !pcb.state.is_final() && pcb.domain.is_none() && pcb.act.is_none() {
                return Err(format!("process {} has no domain", pcb.id.0));
            }
        }
        self.table.check()?;
        self.ipc.check()?;
        self.check_locks()
    }
}
