use std::collections::BTreeMap;

use grusmi_abi::exe::{Scope, Share};
use grusmi_abi::flows::{Mark, Source, Taint, Written, sinks_of, unshared};
use grusmi_abi::{
    Confidentiality, Grant, Pid, SYS_MEM_READ, SYS_RECV, SYS_WAIT, ToolCall, Trust,
    has_syscall_prefix,
};
use serde_json::Value;

use super::Kernel;
use super::notes::{note_id, origins_of};
use super::scopes::{admits, reached};
use crate::config::ToolInfo;

pub(super) enum Denial {
    Leak(Vec<String>),
    Scope(Option<String>),
}

pub(super) struct Cargo<'c> {
    pub(super) origins: &'c Taint,
    pub(super) shares: &'c [Share],
    pub(super) written: Option<&'c Written>,
}

impl Cargo<'_> {
    fn exceeds(&self, info: &ToolInfo) -> bool {
        info.leaks(self.origins.confidentiality())
    }

    fn unshared(&self, info: &ToolInfo, scopes: &[Option<&Scope>]) -> Vec<String> {
        if !info.facts().leaves() {
            return Vec::new();
        }
        let nothing = Written::new();
        let written = self.written.unwrap_or(&nothing);
        let sinks = sinks_of(&info.name, &info.destinations, written, scopes);
        unshared(self.origins, self.shares, &sinks)
            .into_iter()
            .map(Source::to_string)
            .collect()
    }
}

pub(super) fn judge(
    info: &ToolInfo,
    cargo: &Cargo,
    scopes: &[Scope],
    call: &ToolCall,
    resolved: Option<&str>,
) -> Result<(), Denial> {
    if cargo.exceeds(info) {
        return Err(Denial::Leak(Vec::new()));
    }
    admits(info, call, resolved, scopes).map_err(|at| Denial::Scope(at.map(str::to_owned)))?;
    let unshared = cargo.unshared(info, &reached(info, call, resolved, scopes));
    if unshared.is_empty() {
        Ok(())
    } else {
        Err(Denial::Leak(unshared))
    }
}

struct Granted {
    info: ToolInfo,
    scopes: Vec<Scope>,
}

pub struct Clearance {
    origins: Taint,
    shares: Vec<Share>,
    granted: BTreeMap<String, Granted>,
    notes: BTreeMap<String, Taint>,
}

impl Clearance {
    pub fn of_answer(&self, calls: &[ToolCall]) -> Vec<bool> {
        let mut origins = self.origins.clone();
        calls
            .iter()
            .map(|call| {
                if has_syscall_prefix(&call.name) {
                    origins.absorb(&self.brought_by(call));
                    return false;
                }
                let cargo = Cargo {
                    origins: &origins,
                    shares: &self.shares,
                    written: None,
                };
                self.granted.get(&call.name).is_some_and(|granted| {
                    judge(&granted.info, &cargo, &granted.scopes, call, None).is_ok()
                })
            })
            .collect()
    }

    fn brought_by(&self, call: &ToolCall) -> Taint {
        let unknown = || {
            let mark = Mark::new(Confidentiality::Confidential, Trust::Untrusted);
            Taint::of(Source::Unknown, mark)
        };
        match call.name.as_str() {
            SYS_MEM_READ => {
                let address = call.arguments.get("address").and_then(Value::as_str);
                address
                    .and_then(|address| self.notes.get(note_id(address)))
                    .cloned()
                    .unwrap_or_else(unknown)
            }
            SYS_RECV | SYS_WAIT => unknown(),
            _ => Taint::default(),
        }
    }
}

impl Kernel {
    pub fn clearance(&self, pid: Pid) -> Clearance {
        let process = self.processes.get(&pid);
        let grants = process.map_or(&[][..], |pcb| pcb.grants.as_slice());
        let flow = process.and_then(|pcb| self.flows.get(&pcb.job));
        let notes = flow.map_or(&[][..], |flow| flow.notes.as_slice());
        Clearance {
            origins: self.origins_of(pid),
            shares: flow.map_or_else(Vec::new, |flow| flow.execution.shares().to_vec()),
            granted: self
                .tools
                .iter()
                .filter(|(name, _)| Grant::allows_tool(grants, name))
                .filter_map(|(name, info)| {
                    let scopes = self.scopes(pid, name)?;
                    let info = info.clone();
                    Some((name.clone(), Granted { info, scopes }))
                })
                .collect(),
            notes: notes
                .iter()
                .map(|note| (note.id.clone(), origins_of(note)))
                .collect(),
        }
    }
}
