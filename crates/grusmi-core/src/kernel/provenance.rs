use grusmi_abi::device::OpClass;
use grusmi_abi::exe::Scope;
use grusmi_abi::flows::{Mark, OpFacts, Source, Taint, leaks, node_of};
use grusmi_abi::{Confidentiality, Executable, JobSpec, Note, Pid, ToolCall, Trust};

use super::clearance::{Cargo, Denial, judge};
use super::scopes::reached;
use super::{Kernel, Place};
use crate::config::ToolInfo;
use crate::pcb::Expected;

fn brought(info: &ToolInfo, scopes: &[Option<&Scope>]) -> Taint {
    let mark = Mark::new(info.confidentiality, Trust::Untrusted);
    let mut origins = Taint::default();
    for scope in scopes {
        origins.add(Source::at(&info.name, *scope), mark);
    }
    origins
}

impl Kernel {
    pub fn process_origins(&self, pid: Pid) -> Option<Taint> {
        self.processes.get(&pid).map(|pcb| pcb.origins.clone())
    }

    pub(super) fn origins_of(&self, pid: Pid) -> Taint {
        self.process_origins(pid).unwrap_or_else(|| {
            let mark = Mark::new(Confidentiality::Confidential, Trust::Untrusted);
            Taint::of(Source::Unknown, mark)
        })
    }

    pub(super) fn label_of(&self, pid: Pid) -> Confidentiality {
        self.processes
            .get(&pid)
            .map_or(Confidentiality::Confidential, |pcb| {
                pcb.origins.confidentiality()
            })
    }

    pub(super) fn level_for_a_core(&self, pid: Pid) -> Confidentiality {
        self.processes
            .get(&pid)
            .map_or(Confidentiality::Confidential, |pcb| {
                pcb.origins.read_confidentiality()
            })
    }

    pub(super) fn bring(&mut self, pid: Pid, origins: &Taint) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.origins.absorb(origins);
            for node in &self.sealed {
                pcb.origins.seal(node);
            }
        }
    }

    pub(super) fn vouch_for(&mut self, pid: Pid) {
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.origins = std::mem::take(&mut pcb.origins).trusting(Trust::Trusted);
        }
    }

    pub fn is_sealed(&self, node: &str) -> bool {
        self.sealed.contains(node)
    }

    pub(super) fn seal_node(&mut self, node: String) {
        for info in self.tools.values_mut() {
            if node_of(&info.name) == node {
                info.confidentiality = Confidentiality::Confidential;
            }
        }
        for pcb in self.processes.values_mut() {
            pcb.origins.seal(&node);
        }
        for flow in self.flows.values_mut() {
            let notes = flow.notes.iter_mut().chain(flow.pending_notes.values_mut());
            for note in notes {
                note.origins.seal(&node);
            }
        }
        self.sealed.insert(node);
    }

    pub(super) fn seal_note(&self, note: &mut Note) {
        for info in self.tools.values() {
            if info.confidentiality == Confidentiality::Confidential {
                note.origins.seal(node_of(&info.name));
            }
        }
    }

    pub(super) fn as_launched(&self, job_spec: &JobSpec) -> Executable {
        let mut executable = (*job_spec.executable).clone();
        for input in &mut executable.inputs {
            input.public &= !job_spec.confidential.contains(&input.name);
        }
        executable
    }

    pub(super) fn leaks(&self, job_spec: &JobSpec) -> Option<String> {
        self.leak_of(&self.as_launched(job_spec))
    }

    pub(super) fn facts_of(&self, executable: &Executable, op: &str) -> OpFacts {
        self.tools
            .get(op)
            .map(ToolInfo::facts)
            .or_else(|| executable.approved_facts(op))
            .unwrap_or_else(OpFacts::unknown)
    }

    pub fn leak_of(&self, executable: &Executable) -> Option<String> {
        leaks(executable, &|op| Some(self.facts_of(executable, op)))
            .into_iter()
            .next()
    }

    pub(super) fn judged(
        &self,
        pid: Pid,
        call: &ToolCall,
        scopes: &[Scope],
        resolved: Option<&str>,
    ) -> Result<(), Denial> {
        let info = self.tools.get(&call.name);
        let pcb = self.processes.get(&pid);
        let flow = pcb.and_then(|pcb| self.flows.get(&pcb.job));
        let (Some(info), Some(pcb), Some(flow)) = (info, pcb, flow) else {
            return Err(Denial::Leak(Vec::new()));
        };
        let cargo = Cargo {
            origins: &pcb.origins,
            shares: flow.execution.shares(),
            written: pcb.act.as_ref().map(|act| &act.written),
        };
        judge(info, &cargo, scopes, call, resolved)
    }

    pub(super) fn expect_from(&mut self, pid: Pid, call: &ToolCall, resolved: Option<&str>) {
        let scopes = self.scopes(pid, &call.name).unwrap_or_default();
        let Some(info) = self.tools.get(&call.name) else {
            return;
        };
        let place = Place::of(call, resolved);
        let expected = Expected {
            origins: brought(info, &reached(info, call, resolved, &scopes)),
            place: place.clone(),
        };
        let leaves_a_mark = info.class != OpClass::Observe;
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        pcb.bringing.insert(call.id.clone(), expected);
        if leaves_a_mark && let Some(flow) = self.flows.get_mut(&pcb.job) {
            flow.kept.keep(place, pcb.origins.clone().at_rest());
        }
    }

    pub(super) fn bring_from(&mut self, pid: Pid, call_id: &str) {
        let Some(pcb) = self.processes.get_mut(&pid) else {
            return;
        };
        let Some(Expected { origins, place }) = pcb.bringing.remove(call_id) else {
            return;
        };
        let kept = self.flows.get(&pcb.job).map(|flow| flow.kept.found(&place));
        self.bring(pid, &origins.with(&kept.unwrap_or_default()));
    }
}
