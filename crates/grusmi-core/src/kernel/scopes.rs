use grusmi_abi::command::command_of;
use grusmi_abi::exe::{Scope, lists_a_folder, takes_a_folder};
use grusmi_abi::{
    BlockCause, Confidentiality, Pid, ToolCall, TraceEvent, Ts, excerpt, normalize_path,
    operation_label,
};
use serde_json::Value;

use super::Kernel;
use super::addresses::address_reaches;
use super::instructions::scopes_of;
use super::turns::Answered;
use crate::config::ToolInfo;
use crate::refusal::{Target, lexical_host, subject};

const UNKNOWN_OPERATION: &str = "unknown operation";

pub(super) fn out_of_scope_text(op: &str, target: &str) -> String {
    format!(
        "error: EPERM: out of scope: {}",
        operation_label(op, target)
    )
}

pub(super) fn not_granted_text(op: &str) -> String {
    format!("error: EPERM: tool `{op}` is not granted")
}

fn covers(path: &str, scopes: &[Scope], folder: bool) -> bool {
    let target: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    scopes.iter().any(|scope| scope.covers(&target, folder))
}

fn path_reaches(call: &ToolCall, scopes: &[Scope]) -> bool {
    let folder = takes_a_folder(&call.name);
    let written = match call.arguments.get("path") {
        None if lists_a_folder(&call.name) => Some(""),
        Some(Value::String(path)) => Some(path.as_str()),
        _ => None,
    };
    written
        .and_then(normalize_path)
        .is_some_and(|normalized| covers(&normalized, scopes, folder))
}

fn host_reaches(call: &ToolCall, scopes: &[Scope]) -> bool {
    let url = call.arguments.get("url").and_then(Value::as_str);
    let Some(host) = url.and_then(lexical_host) else {
        return false;
    };
    scopes
        .iter()
        .any(|scope| matches!(scope, Scope::Host(allowed) if *allowed == host))
}

pub(super) fn admits<'r>(
    info: &ToolInfo,
    call: &ToolCall,
    resolved: Option<&'r str>,
    scopes: &[Scope],
) -> Result<(), Option<&'r str>> {
    if scopes.is_empty() || command_of(&call.name).is_some() {
        return Ok(());
    }
    if let Some(reaches) = address_reaches(info, call, scopes) {
        return if reaches { Ok(()) } else { Err(None) };
    }
    let reaches = if scopes.iter().all(|scope| matches!(scope, Scope::Host(_))) {
        host_reaches
    } else {
        path_reaches
    };
    if !reaches(call, scopes) {
        return Err(None);
    }
    let folder = takes_a_folder(&call.name);
    match resolved {
        Some(path) if !covers(path, scopes, folder) => Err(resolved),
        _ => Ok(()),
    }
}

pub(super) fn reached<'s>(
    info: &ToolInfo,
    call: &ToolCall,
    resolved: Option<&str>,
    scopes: &'s [Scope],
) -> Vec<Option<&'s Scope>> {
    let folder = takes_a_folder(&call.name);
    let is_reached = |scope: &Scope| {
        let alone = std::slice::from_ref(scope);
        admits(info, call, None, alone).is_ok()
            || resolved.is_some_and(|path| covers(path, alone, folder))
    };
    let named: Vec<Option<&Scope>> = scopes
        .iter()
        .filter(|scope| is_reached(scope))
        .map(Some)
        .collect();
    if named.is_empty() {
        return vec![None];
    }
    named
}

impl Kernel {
    pub(super) fn scopes(&self, pid: Pid, op: &str) -> Option<Vec<Scope>> {
        self.processes
            .get(&pid)
            .and_then(|pcb| scopes_of(&pcb.can, op))
    }

    pub(super) fn deny_leak(
        &mut self,
        pid: Pid,
        call: &ToolCall,
        resolved: Option<&str>,
        sources: Vec<String>,
    ) {
        self.trace.push(TraceEvent::LeakBlocked {
            pid,
            tool: call.name.clone(),
            sources,
        });
        let target = Target {
            shown: String::new(),
            ..self.target_of(pid, call, resolved)
        };
        self.block(pid, &call.name, target, BlockCause::Leak);
        let text = format!(
            "error: EPERM: confidential data cannot leave through `{}`",
            call.name
        );
        self.reply(pid, call.id.clone(), text);
    }

    pub(super) fn shown_op(&self, pid: Pid, op: &str) -> String {
        let exists = self.tool_specs.iter().any(|tool| tool.name == op);
        if exists || self.label_of(pid) == Confidentiality::Public {
            excerpt(op)
        } else {
            UNKNOWN_OPERATION.to_owned()
        }
    }

    pub(super) fn deny_grant(&mut self, pid: Pid, call: &ToolCall, resolved: Option<&str>) {
        let is_known = self.tools.contains_key(&call.name);
        let op = self.shown_op(pid, &call.name);
        let target = self.target_of(pid, call, resolved);
        let shown = if is_known {
            target.shown.clone()
        } else {
            String::new()
        };
        self.trace.push(TraceEvent::GrantDenied {
            pid,
            op: op.clone(),
            target: shown,
            confidentiality: self.label_of(pid),
        });
        if is_known || self.acts(pid) {
            self.block(pid, &op, target, BlockCause::Grant);
        }
        self.reply(pid, call.id.clone(), not_granted_text(&call.name));
    }

    pub(super) fn deny_scope(&mut self, pid: Pid, call: ToolCall, target: Target) {
        let text = self.record_denial(pid, &call.name, target);
        self.reply(pid, call.id, text);
    }

    pub(super) fn record_denial(&mut self, pid: Pid, op: &str, target: Target) -> String {
        let text = out_of_scope_text(op, &target.shown);
        self.trace.push(TraceEvent::ScopeDenied {
            pid,
            op: op.to_owned(),
            target: target.shown.clone(),
            confidentiality: self.label_of(pid),
        });
        self.block(pid, op, target, BlockCause::Scope);
        text
    }

    pub(super) fn on_tool_out_of_scope(
        &mut self,
        now: Ts,
        pid: Pid,
        call_id: &str,
        op: &str,
        target: &str,
    ) {
        let awaited = self.processes.get(&pid).is_some_and(|pcb| {
            pcb.pending_quick.contains(call_id)
                || pcb
                    .blocking
                    .as_ref()
                    .is_some_and(|blocking| blocking.call_id == call_id && !blocking.done)
        });
        if !awaited {
            self.trace.push(TraceEvent::StaleIgnored { pid });
            return;
        }
        let target = Target {
            shown: self.shown_target(pid, op, target),
            subject: match self.requested_call(pid, call_id) {
                Some(call) => subject(&call, None, target.to_owned()),
                None => target.to_owned(),
            },
        };
        let text = self.record_denial(pid, op, target);
        self.deliver(now, pid, call_id, Answered::Refused(text));
    }
}

#[cfg(test)]
mod tests {
    use grusmi_abi::{
        Action, Block, BlockCause, Dur, Input, JobSpec, Mode, Output, Pid, Policy, Rule, TraceEvent,
    };
    use serde_json::json;

    use crate::Step;
    use crate::support::{Run, Setup, call, submitted, task};

    const NOT_GRANTED: &str = "error: EPERM: tool `fs.read` is not granted";

    fn asking() -> Policy {
        Policy {
            profile: "careful".to_owned(),
            mode: Mode::Enforce,
            default: Action::Allow,
            rules: vec![Rule {
                name: "reads".to_owned(),
                op: "fs.read".to_owned(),
                path: None,
                kind: None,
                resource: None,
                action: Action::Ask,
                timeout: Some(Dur::from_mins(1)),
                otherwise: None,
            }],
        }
    }

    fn started(policy: Option<Policy>) -> Run {
        let mut run = Run::new(Setup::default().build());
        let job_spec = JobSpec {
            policy,
            ..task("fs.read in docs/")
        };
        run.step(submitted(0, job_spec));
        run
    }

    fn forget_capabilities(run: &mut Run) {
        let pcb = run.kernel.processes.get_mut(&Pid(0)).unwrap();
        pcb.can.clear();
        assert!(!pcb.grants.is_empty());
    }

    fn runs_nothing(step: &Step) -> bool {
        !step
            .outputs
            .iter()
            .any(|output| matches!(output, Output::RunTool { .. }))
    }

    fn blocked_by_grant() -> Vec<Block> {
        vec![Block {
            op: "fs.read".to_owned(),
            target: "docs/a.txt".to_owned(),
            cause: BlockCause::Grant,
        }]
    }

    #[test]
    fn a_grant_without_a_capability_reaches_nothing() {
        let mut run = started(None);
        let read = call("c", "fs.read", json!({ "path": "docs/a.txt" }));
        let answer = std::slice::from_ref(&read);
        assert_eq!(run.kernel.clearance(Pid(0)).of_answer(answer), [true]);
        forget_capabilities(&mut run);
        assert_eq!(run.kernel.clearance(Pid(0)).of_answer(answer), [false]);
        let step = run.call(0, "fs.read", json!({ "path": "docs/a.txt" }));
        assert!(runs_nothing(&step), "{:?}", step.outputs);
        assert_eq!(run.answer(0), NOT_GRANTED);
        assert_eq!(run.kernel.process_blocks(Pid(0)), blocked_by_grant());
    }

    #[test]
    fn an_approved_call_without_a_capability_reaches_nothing() {
        let mut run = started(Some(asking()));
        let step = run.call(0, "fs.read", json!({ "path": "docs/a.txt" }));
        let call_id = step
            .outputs
            .iter()
            .find_map(|output| match output {
                Output::AskApproval { call_id, .. } => Some(call_id.clone()),
                _ => None,
            })
            .unwrap();
        forget_capabilities(&mut run);
        let step = run.step(Input::Approval {
            pid: Pid(0),
            call_id,
            allow: true,
        });
        assert!(runs_nothing(&step), "{:?}", step.outputs);
        assert_eq!(run.answer(0), NOT_GRANTED);
        assert_eq!(run.kernel.process_blocks(Pid(0)), blocked_by_grant());
        assert!(
            step.trace
                .iter()
                .any(|event| matches!(event, TraceEvent::TurnStarted { .. }))
        );
    }

    #[test]
    fn an_approved_call_out_of_its_scope_reaches_nothing() {
        let mut run = started(Some(asking()));
        run.call(0, "fs.read", json!({ "path": "docs/a.txt" }));
        let pcb = run.kernel.processes.get_mut(&Pid(0)).unwrap();
        pcb.can = vec!["fs.read in other/".parse().unwrap()];
        let call_id = pcb.approval.as_ref().unwrap().call.id.clone();
        let step = run.step(Input::Approval {
            pid: Pid(0),
            call_id,
            allow: true,
        });
        assert!(runs_nothing(&step), "{:?}", step.outputs);
        assert_eq!(
            run.answer(0),
            "error: EPERM: out of scope: fs.read docs/a.txt"
        );
        let blocks = run.kernel.process_blocks(Pid(0));
        assert_eq!(blocks[0].cause, BlockCause::Scope);
    }
}
