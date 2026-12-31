use grusmi_abi::{CoreSize, Pid, ReclaimCause, SYS_MEM_READ, ToolCall, TraceEvent};

use super::Kernel;
use crate::context::message_tokens;
use crate::memory::{PageState, page_content, page_kind, wanted_page};
use crate::policy::{PageView, PagerView};

impl Kernel {
    pub(super) fn sync_memory(&mut self, pid: Pid) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.memory.sync(pid, &pcb.messages);
        }
    }

    fn smallest_window(&self, pid: Pid) -> Option<(u64, bool)> {
        let requires = &self.processes.get(&pid)?.requires;
        let serving: Vec<_> = self
            .domain_slots(pid)
            .filter(|slot| slot.spec.supports(requires))
            .collect();
        let window = serving.iter().map(|slot| slot.spec.context_window).min()?;
        let small_only = serving.iter().all(|slot| slot.spec.size == CoreSize::Small);
        Some((window, small_only))
    }

    pub(super) fn mark_phase(&mut self, pid: Pid) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.memory.phase = Some(pcb.messages.len());
        }
    }

    pub(super) fn reclaim(&mut self, pid: Pid) {
        self.sync_memory(pid);
        let Some((window, small_only)) = self.smallest_window(pid) else {
            return;
        };
        let phase = self
            .processes
            .get_mut(&pid)
            .and_then(|pcb| pcb.memory.phase.take());
        if let Some(mark) = phase {
            let total = self.request_tokens(pid);
            self.shrink(
                pid,
                ReclaimCause::Phase,
                total,
                total,
                small_only,
                Some(mark),
            );
        }
        let total = self.request_tokens(pid);
        let high = (window as f64 * self.config.context_high) as u64;
        if total <= high {
            return;
        }
        let target = (window as f64 * self.config.context_target) as u64;
        self.shrink(pid, ReclaimCause::Pressure, total, target, small_only, None);
    }

    fn pager_view(
        &self,
        pid: Pid,
        cause: ReclaimCause,
        total: u64,
        target: u64,
        small_only: bool,
        mark: Option<usize>,
    ) -> Option<PagerView> {
        let pcb = self.processes.get(&pid)?;
        let pages = pcb
            .memory
            .entries
            .iter()
            .zip(&pcb.messages)
            .enumerate()
            .map(|(index, (entry, message))| PageView {
                address: entry.address.clone(),
                kind: page_kind(message),
                tokens: message_tokens(message),
                stub_tokens: pcb.memory.stub_tokens(&pcb.messages, index),
                last_used: entry.last_used,
                pinned: pcb.memory.pinned(&pcb.messages, index),
                state: entry.state,
                previous_phase: mark.is_some_and(|mark| index < mark),
            })
            .collect();
        Some(PagerView {
            pid,
            cause,
            total,
            target,
            small_only,
            pages,
        })
    }

    fn shrink(
        &mut self,
        pid: Pid,
        cause: ReclaimCause,
        total: u64,
        target: u64,
        small_only: bool,
        mark: Option<usize>,
    ) {
        let Some(view) = self.pager_view(pid, cause, total, target, small_only, mark) else {
            return;
        };
        let evicted = self.pager.evict(&view);
        let mut expected = total;
        for address in &evicted {
            let page = view.pages.iter().find(|page| &page.address == address);
            assert!(
                page.is_some_and(|page| page.evictable()),
                "pager evicted a page it may not evict: {address}"
            );
            if let Some(page) = page {
                expected -= page.tokens - page.stub_tokens;
            }
        }
        if cause == ReclaimCause::Pressure && expected > target {
            let stuck = view
                .pages
                .iter()
                .filter(|page| !evicted.contains(&page.address))
                .all(|page| !page.evictable());
            assert!(stuck, "pager left the context above its target");
        }
        if evicted.is_empty() {
            return;
        }
        if let Some(pcb) = self.processes.get_mut(&pid) {
            for entry in &mut pcb.memory.entries {
                if evicted.contains(&entry.address) {
                    entry.state = PageState::Evicted;
                }
            }
        }
        let after = self.request_tokens(pid);
        self.trace.push(TraceEvent::Reclaimed {
            pid,
            cause,
            evicted,
            before: total,
            after,
        });
    }

    pub(super) fn brings_back_a_page(&mut self, pid: Pid, call: &ToolCall) -> bool {
        call.name == SYS_MEM_READ
            && self
                .processes
                .get_mut(&pid)
                .is_some_and(|pcb| pcb.memory.takes_its_free_return(wanted_page(call)))
    }

    pub(super) fn sys_mem_read(&mut self, pid: Pid, call: ToolCall) {
        self.sync_memory(pid);
        let address = wanted_page(&call).to_owned();
        if self.grants_tool(pid, SYS_MEM_READ)
            && let Some((note, origins)) = self.read_note(pid, &address)
        {
            self.bring(pid, &origins);
            return self.reply(pid, call.id, note);
        }
        let page = self.processes.get(&pid).and_then(|pcb| {
            let index = pcb.memory.find(&address)?;
            let outside = pcb.memory.state(index) != PageState::Resident;
            Some((page_content(&pcb.messages[index]), outside))
        });
        let Some((content, outside)) = page else {
            let text = format!("error: EINVAL: no page at address `{address}`");
            return self.reply(pid, call.id, text);
        };
        if outside {
            if let Some(pcb) = self.processes.get_mut(&pid) {
                pcb.memory.faults += 1;
                let job = pcb.job;
                self.table.fault(job);
            }
            self.trace.push(TraceEvent::PageFault { pid, address });
            self.found_an_answer(pid, &call.id);
        }
        self.reply(pid, call.id, content);
    }

    pub fn process_page_addresses(&self, pid: Pid) -> Option<Vec<String>> {
        self.processes.get(&pid).map(|pcb| {
            pcb.memory
                .entries
                .iter()
                .map(|entry| entry.address.clone())
                .collect()
        })
    }

    pub fn process_faults(&self, pid: Pid) -> Option<(u32, u32)> {
        self.processes
            .get(&pid)
            .map(|pcb| (pcb.memory.faults, pcb.memory.turns))
    }
}
