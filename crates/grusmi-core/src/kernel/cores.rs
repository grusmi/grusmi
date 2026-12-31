use grusmi_abi::{
    Confidentiality, CoreId, CoreSize, CpuResponse, FailReason, Finish, Pid, ProcessState, Ts,
    join_with,
};
use std::borrow::Cow;

use super::{CoreSlot, Kernel};
use crate::context::{
    conversation_tokens, likely_tokens, may_fit, output_limit, request_chars, room, surely_fits,
};
use crate::pcb::Misfit;

#[derive(Clone, Debug, PartialEq)]
pub struct CoreInfo {
    pub id: CoreId,
    pub size: CoreSize,
    pub online: bool,
    pub in_flight: u32,
    pub concurrency: u32,
    pub context_window: u64,
    pub input_cost: f64,
}

fn shown_tokens(needed: u64, room: u64) -> u64 {
    let rounded = (needed + 500) / 1_000 * 1_000;
    if rounded > room { rounded } else { needed }
}

impl Kernel {
    pub fn cores(&self) -> Vec<CoreInfo> {
        self.cores
            .values()
            .map(|slot| CoreInfo {
                id: slot.spec.id.clone(),
                size: slot.spec.size,
                online: slot.online,
                in_flight: slot.in_flight,
                concurrency: slot.spec.concurrency,
                context_window: slot.spec.context_window,
                input_cost: slot.spec.cost.input,
            })
            .collect()
    }

    pub fn request_tokens(&self, pid: Pid) -> u64 {
        conversation_tokens(self.request_chars(pid))
    }

    pub(super) fn request_chars(&self, pid: Pid) -> u64 {
        self.processes.get(&pid).map_or(0, |pcb| {
            let tools = self.tools_for(pid);
            request_chars(
                &pcb.memory.view(&pcb.messages),
                tools.iter().map(Cow::as_ref),
            )
        })
    }

    pub(super) fn thinks(&self, pid: Pid) -> bool {
        self.instruction_of(pid)
            .is_some_and(|instruction| instruction.order.is_none() && instruction.can.is_empty())
    }

    fn was_refused_by(&self, slot: &CoreSlot, pid: Pid) -> bool {
        self.processes
            .get(&pid)
            .is_some_and(|pcb| pcb.refused_by.contains_key(&slot.spec.id))
    }

    fn fits(&self, slot: &CoreSlot, pid: Pid, chars: u64) -> bool {
        let window = slot.spec.context_window;
        if self.was_refused_by(slot, pid) {
            false
        } else if self.thinks(pid) {
            may_fit(chars, window)
        } else {
            conversation_tokens(chars) <= window
        }
    }

    pub(super) fn output_limit(&self, core: &CoreId) -> Option<u32> {
        let spec = &self.cores.get(core)?.spec;
        Some(output_limit(spec.context_window, spec.max_output_tokens))
    }

    pub(super) fn cut_at(&self, core: &CoreId, response: &CpuResponse) -> Option<u64> {
        if response.finish != Finish::Length {
            return None;
        }
        let limit = || self.output_limit(core).map_or(0, u64::from);
        Some(match response.usage.output {
            0 => limit(),
            counted => counted,
        })
    }

    pub(super) fn overflows(&self, pid: Pid, core: &CoreId, counted: u64) -> bool {
        let Some(window) = self.cores.get(core).map(|slot| slot.spec.context_window) else {
            return false;
        };
        let is_wider = |slot: &CoreSlot| {
            slot.online && slot.spec.context_window > window && self.suits(slot, pid)
        };
        counted > room(window)
            && (self.thinks(pid) || self.looks(pid) && self.domain_slots(pid).any(is_wider))
    }

    fn looks(&self, pid: Pid) -> bool {
        self.processes
            .get(&pid)
            .is_some_and(|pcb| pcb.messages.iter().any(|told| !told.images.is_empty()))
    }

    pub(super) fn preferred_slots(&self, pid: Pid, chars: u64) -> Vec<&CoreSlot> {
        let mut slots: Vec<&CoreSlot> = self
            .domain_slots(pid)
            .filter(|slot| slot.online && self.serves(slot, pid, chars))
            .collect();
        if !self.thinks(pid) {
            return slots;
        }
        let window = |slot: &CoreSlot| slot.spec.context_window;
        if slots.iter().any(|slot| surely_fits(chars, window(slot))) {
            slots.retain(|slot| surely_fits(chars, window(slot)));
        } else {
            let widest = slots.iter().map(|slot| window(slot)).max();
            slots.retain(|slot| Some(window(slot)) == widest);
        }
        slots
    }

    fn needed_tokens(&self, slot: &CoreSlot, pid: Pid, chars: u64) -> String {
        let window = slot.spec.context_window;
        let refusal = self
            .processes
            .get(&pid)
            .and_then(|pcb| pcb.refused_by.get(&slot.spec.id));
        match refusal {
            Some(Some(counted)) => format!("about {counted}"),
            Some(None) => format!("more than {window}"),
            None => format!("about {}", shown_tokens(likely_tokens(chars), room(window))),
        }
    }

    pub(super) fn fail_without_room(&mut self, now: Ts, pid: Pid, chars: u64) {
        let misfit = self.misfit(pid, chars);
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.misfit = misfit.map(Misfit::said_by_the_kernel);
        }
        let tokens = self.request_tokens(pid);
        self.fail(now, pid, FailReason::ContextExceeded { tokens });
    }

    fn misfit(&self, pid: Pid, chars: u64) -> Option<String> {
        if !self.thinks(pid) {
            return None;
        }
        let names: Vec<String> = self
            .instruction_of(pid)?
            .reads
            .iter()
            .map(|name| format!("{{{name}}}"))
            .collect();
        let subject = if names.is_empty() {
            "this step".to_owned()
        } else {
            join_with(&names, "and")
        };
        let is_plural = names.len() > 1;
        if self.label_of(pid) == Confidentiality::Confidential {
            let verb = if is_plural { "do" } else { "does" };
            return Some(format!("{subject} {verb} not fit in any core allowed here"));
        }
        let largest = self
            .domain_slots(pid)
            .filter(|slot| self.suits(slot, pid))
            .max_by_key(|slot| slot.spec.context_window)?;
        let room = room(largest.spec.context_window);
        let needed = self.needed_tokens(largest, pid, chars);
        let verb = if is_plural { "need" } else { "needs" };
        Some(format!(
            "{subject} {verb} {needed} tokens and the largest core allowed here takes {room}"
        ))
    }

    pub(super) fn serves(&self, slot: &CoreSlot, pid: Pid, chars: u64) -> bool {
        self.suits(slot, pid) && self.fits(slot, pid, chars)
    }

    fn suits(&self, slot: &CoreSlot, pid: Pid) -> bool {
        self.processes.get(&pid).is_some_and(|pcb| {
            slot.spec.supports(&pcb.requires)
                && slot.spec.max_confidentiality >= self.level_for_a_core(pid)
        })
    }

    pub fn needs_public_reply(&self, pid: Pid) -> bool {
        !self.acts(pid)
            && self.level_for_a_core(pid) == Confidentiality::Public
            && self
                .domain_slots(pid)
                .all(|slot| slot.spec.max_confidentiality == Confidentiality::Public)
    }

    pub fn has_only_public_cores(&self, pid: Pid, attached: impl Fn(&CoreId) -> bool) -> bool {
        let ceiling = self
            .domain_slots(pid)
            .filter(|slot| attached(&slot.spec.id))
            .map(|slot| slot.spec.max_confidentiality)
            .max();
        ceiling == Some(Confidentiality::Public)
            && self.level_for_a_core(pid) == Confidentiality::Public
    }

    pub(super) fn permits_somewhere(&self, pid: Pid) -> bool {
        self.domain_slots(pid).any(|slot| self.suits(slot, pid))
    }

    pub(super) fn domain_slots(&self, pid: Pid) -> impl Iterator<Item = &CoreSlot> {
        let domain = self.processes.get(&pid).and_then(|pcb| pcb.domain);
        domain
            .and_then(|index| self.domains.get(index))
            .into_iter()
            .flat_map(|domain| domain.cores.iter())
            .filter_map(|core| self.cores.get(core))
    }

    pub(super) fn fits_somewhere(&self, pid: Pid, chars: u64) -> bool {
        self.domain_slots(pid)
            .any(|slot| self.serves(slot, pid, chars))
    }

    pub fn lacks_core(&self, pid: Pid) -> bool {
        if self
            .processes
            .get(&pid)
            .is_none_or(|pcb| pcb.state != ProcessState::Ready)
        {
            return false;
        }
        let chars = self.request_chars(pid);
        !self
            .domain_slots(pid)
            .any(|slot| slot.online && self.serves(slot, pid, chars))
    }

    pub fn stranded(&self, now: Ts, attached: impl Fn(&CoreId) -> bool) -> Vec<Pid> {
        let ready = self
            .processes
            .values()
            .filter(|pcb| pcb.state == ProcessState::Ready);
        ready
            .filter(|pcb| {
                let suitable: Vec<&CoreSlot> = self
                    .domain_slots(pcb.id)
                    .filter(|slot| attached(&slot.spec.id) && self.suits(slot, pcb.id))
                    .collect();
                let was_tried = pcb.not_before <= now
                    && pcb
                        .domain
                        .is_some_and(|index| self.domain_has_free_core(index));
                let fits = || {
                    let chars = self.request_chars(pcb.id);
                    suitable.iter().any(|slot| self.fits(slot, pcb.id, chars))
                };
                suitable.is_empty() || (was_tried && !fits())
            })
            .map(|pcb| pcb.id)
            .collect()
    }
}
