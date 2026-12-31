use std::collections::BTreeMap;

use grusmi_abi::exe::{Limits, counted};
use grusmi_abi::{ActionOutcome, Dur, FailReason, Pid, TimerId, ToolCall, TraceEvent, Ts, excerpt};
use serde_json::Value;

use super::{Kernel, TimerPurpose};
use crate::pcb::{Allowance, OpenAction, Quota};

const PLACES: [&str; 2] = ["path", "url"];
const WARNED_WITH_ONE_OF_EVERY: u64 = 5;
const LAST_TURN: &str = "You have no actions left. Call sys_exit now, with outcome \"done\" and the result, or with outcome \"failed\" and the reason.";

const ONE_BLOCKING_CALL: &str = "rejected: only one blocking call is allowed per turn";

pub(super) const NO_ACTIONS_LEFT: &str = "error: EDQUOT: no actions left";

impl Quota {
    fn new(limits: Limits) -> Quota {
        Quota {
            actions: limits.actions.map(u32::from),
            minutes: limits.minutes.map(u32::from),
            messages: limits.messages.map_or(0, u32::from),
            used: 0,
            sent: 0,
            timer: None,
        }
    }

    fn left(&self) -> Option<u32> {
        Some(self.actions?.saturating_sub(self.used))
    }

    fn is_spent(&self) -> bool {
        self.actions.is_some_and(|limit| self.used >= limit)
    }
}

impl Allowance {
    fn notice(&mut self, limit: u32, left: u32) -> Option<String> {
        if left == 0 {
            return (!std::mem::replace(&mut self.closing, true)).then(|| LAST_TURN.to_owned());
        }
        if self.warned || u64::from(left) * WARNED_WITH_ONE_OF_EVERY > u64::from(limit) {
            return None;
        }
        self.warned = true;
        Some(format!(
            "You have {left} of your {} left. Finish what matters and call sys_exit with your result.",
            counted(limit, "action")
        ))
    }
}

fn said(arguments: &Value) -> String {
    let named = |name: &str| arguments.get(name).is_some();
    let Some(object) = arguments
        .as_object()
        .filter(|_| !PLACES.into_iter().any(named))
    else {
        return String::new();
    };
    let told: Vec<String> = object
        .iter()
        .map(|(name, value)| match value {
            Value::String(text) => format!("{name} {text}"),
            other => format!("{name} {other}"),
        })
        .collect();
    excerpt(&told.join(", "))
}

impl Kernel {
    pub fn is_agent(&self, pid: Pid) -> bool {
        self.allowance(pid).is_some()
    }

    pub(super) fn allowance(&self, pid: Pid) -> Option<&Allowance> {
        self.processes.get(&pid)?.allowance.as_ref()
    }

    pub(super) fn allowance_mut(&mut self, pid: Pid) -> Option<&mut Allowance> {
        self.processes.get_mut(&pid)?.allowance.as_mut()
    }

    pub(super) fn quota(&self, pid: Pid) -> Option<&Quota> {
        self.quotas.get(&self.allowance(pid)?.owner)
    }

    pub(super) fn quota_mut(&mut self, pid: Pid) -> Option<&mut Quota> {
        let owner = self.allowance(pid)?.owner;
        self.quotas.get_mut(&owner)
    }

    pub(super) fn limit(&mut self, pid: Pid, limits: Limits) {
        self.quotas.insert(pid, Quota::new(limits));
        if let Some(pcb) = self.processes.get_mut(&pid) {
            pcb.allowance = Some(Allowance {
                owner: pid,
                warned: false,
                closing: false,
                open: BTreeMap::new(),
            });
        }
    }

    pub(super) fn share_limits(&mut self, parent: Pid, child: Pid) {
        let shared = self.allowance(parent).map(|allowance| Allowance {
            owner: allowance.owner,
            warned: allowance.warned,
            closing: false,
            open: BTreeMap::new(),
        });
        if let Some(pcb) = self.processes.get_mut(&child) {
            pcb.allowance = shared;
        }
    }

    fn sharing(&self, owner: Pid) -> Vec<Pid> {
        let shares = |pid: Pid| {
            self.allowance(pid)
                .is_some_and(|allowance| allowance.owner == owner)
        };
        self.processes
            .values()
            .filter(|pcb| !pcb.state.is_final() && shares(pcb.id))
            .map(|pcb| pcb.id)
            .collect()
    }

    pub(super) fn unneeded_deadline(&mut self, leaving: Pid) -> Option<TimerId> {
        let owner = self.allowance(leaving)?.owner;
        let is_needed = self.sharing(owner).into_iter().any(|pid| pid != leaving);
        if is_needed {
            return None;
        }
        self.quotas.get_mut(&owner)?.timer.take()
    }

    pub(super) fn has_spent_its_actions(&self, pid: Pid) -> bool {
        self.quota(pid).is_some_and(Quota::is_spent)
    }

    pub(super) fn is_in_its_last_turn(&self, pid: Pid) -> bool {
        self.allowance(pid)
            .is_some_and(|allowance| allowance.closing)
    }

    pub(super) fn spend_action(&mut self, pid: Pid, call: &ToolCall, resolved: Option<&str>) {
        if !self.is_agent(pid) || self.brings_back_a_page(pid, call) {
            return;
        }
        let action = OpenAction {
            op: self.shown_op(pid, &call.name),
            target: self.told_target(pid, call, resolved),
            confidentiality: self.label_of(pid),
            has_started: false,
            outcome: ActionOutcome::Blocked,
        };
        if let Some(allowance) = self.allowance_mut(pid) {
            allowance.open.insert(call.id.clone(), action);
        }
        if let Some(quota) = self.quota_mut(pid) {
            quota.used += 1;
        }
    }

    pub(super) fn put_off(&mut self, pid: Pid, call_id: String) {
        if let Some(allowance) = self.allowance_mut(pid)
            && allowance.open.remove(&call_id).is_some()
            && let Some(quota) = self.quota_mut(pid)
        {
            quota.used -= 1;
        }
        self.reply(pid, call_id, ONE_BLOCKING_CALL);
    }

    fn told_target(&self, pid: Pid, call: &ToolCall, resolved: Option<&str>) -> String {
        if !self.tools.contains_key(&call.name) || self.exceeds(pid, &call.name) {
            return String::new();
        }
        let target = self.target_of(pid, call, resolved).shown;
        if self.emits(&call.name) {
            self.told_message(pid, call, target)
        } else if target.is_empty() {
            said(&call.arguments)
        } else {
            target
        }
    }

    pub(super) fn action_started(&mut self, pid: Pid, call_id: &str) {
        let left = self.quota(pid).and_then(Quota::left);
        let open = self
            .allowance_mut(pid)
            .and_then(|allowance| allowance.open.get_mut(call_id));
        let Some(action) = open else {
            return;
        };
        if std::mem::replace(&mut action.has_started, true) {
            return;
        }
        let event = TraceEvent::ActionStarted {
            pid,
            op: action.op.clone(),
            target: action.target.clone(),
            left,
            confidentiality: action.confidentiality,
        };
        self.trace.push(event);
    }

    pub(super) fn action_answered(&mut self, pid: Pid, call_id: &str, outcome: ActionOutcome) {
        let open = self
            .allowance_mut(pid)
            .and_then(|allowance| allowance.open.get_mut(call_id));
        if let Some(action) = open {
            action.outcome = outcome;
        }
    }

    pub(super) fn action_ended(&mut self, pid: Pid, call_id: &str) {
        let left = self.quota(pid).and_then(Quota::left);
        let open = self
            .allowance_mut(pid)
            .and_then(|allowance| allowance.open.remove(call_id));
        let Some(action) = open else {
            return;
        };
        self.trace.push(TraceEvent::ActionEnded {
            pid,
            op: action.op,
            target: action.target,
            outcome: action.outcome,
            left,
            confidentiality: action.confidentiality,
        });
    }

    pub(super) fn take_limit_notice(&mut self, pid: Pid) -> Option<String> {
        let quota = self.quota(pid)?;
        let (limit, left) = (quota.actions?, quota.left()?);
        self.allowance_mut(pid)?.notice(limit, left)
    }

    pub(super) fn arm_deadline(&mut self, now: Ts, pid: Pid) {
        let unarmed = self.quota(pid).filter(|quota| quota.timer.is_none());
        let Some(minutes) = unarmed.and_then(|quota| quota.minutes) else {
            return;
        };
        let at = now.plus(Dur::from_mins(u64::from(minutes)));
        let timer = self.set_timer(at, TimerPurpose::Deadline(pid));
        if let Some(quota) = self.quota_mut(pid) {
            quota.timer = Some(timer);
        }
    }

    pub(super) fn fail_without_actions(&mut self, now: Ts, pid: Pid) {
        let limit = self.quota(pid).and_then(|quota| quota.actions);
        let actions = limit.unwrap_or_default();
        self.fail(now, pid, FailReason::ActionsSpent { actions });
    }

    pub(super) fn deadline_passed(&mut self, now: Ts, owner: Pid) {
        let Some(quota) = self.quotas.get_mut(&owner) else {
            return;
        };
        quota.timer = None;
        let minutes = quota.minutes.unwrap_or_default();
        for pid in self.sharing(owner) {
            self.kill_process(now, pid, FailReason::MinutesSpent { minutes });
        }
    }
}

#[cfg(test)]
mod tests {
    use grusmi_abi::device::OpSpec;
    use grusmi_abi::{
        FailReason, Grant, Input, JobSpec, Output, Pid, ProcessState, SYS_CLONE, SYS_EXIT, TimerId,
    };
    use serde_json::json;

    use crate::support::{Run, Setup, acting_with, core, submitted, tool_done, tool_runs};
    use crate::{Step, ToolInfo};

    fn tool(op: OpSpec) -> ToolInfo {
        ToolInfo {
            name: op.name,
            description: op.description,
            parameters: op.parameters,
            confidentiality: op.confidentiality,
            exports: op.exports,
            effects: op.effects,
            ceiling: op.confidentiality,
            class: op.class,
            destinations: op.destinations,
            lists_a_folder: false,
        }
    }

    fn cloned(limits: &str, mode: &str) -> (Run, TimerId) {
        cloned_with(
            Vec::new(),
            "inbox/",
            &format!("{limits} and 20 minutes"),
            mode,
        )
    }

    fn cloned_with(ops: Vec<OpSpec>, resources: &str, limits: &str, mode: &str) -> (Run, TimerId) {
        let source = format!(
            "Program job\n\nAgent using {resources}, up to {limits}, into it:\n  Look.\nReturn it\n"
        );
        let executable = acting_with(&ops, &source);
        let setup = Setup {
            cores: vec![core("c1", 4)],
            extra_tools: ops.into_iter().map(tool).collect(),
            ..Setup::default()
        };
        let mut run = Run::new(setup.build());
        let step = run.step(submitted(0, JobSpec::new(executable)));
        let deadline = step.outputs.iter().find_map(|output| match output {
            Output::SetTimer { timer, .. } => Some(*timer),
            _ => None,
        });
        let agent = run.kernel.processes.get_mut(&Pid(0)).unwrap();
        agent.grants.push(Grant::parse("tool:sys_clone").unwrap());
        run.call(0, SYS_CLONE, json!({ "mode": mode }));
        assert!(run.kernel.process_state(Pid(1)).is_some());
        (run, deadline.unwrap())
    }

    fn reads(run: &mut Run, pid: u64) -> Step {
        let step = run.call(pid, "fs.read", json!({ "path": "inbox/a.txt" }));
        let (_, call_id, _) = tool_runs(&step).remove(0);
        run.step(tool_done(pid, &call_id))
    }

    #[test]
    fn a_child_and_its_parent_spend_the_same_actions() {
        for mode in ["fork", "thread"] {
            let (mut run, _) = cloned("4 actions", mode);
            assert!(run.kernel.is_agent(Pid(1)), "{mode}");
            reads(&mut run, 1);
            reads(&mut run, 0);
            assert!(run.kernel.offers(Pid(1), "fs.read"), "{mode}");
            reads(&mut run, 1);
            for pid in [Pid(0), Pid(1)] {
                assert!(!run.kernel.offers(pid, "fs.read"), "{mode}");
            }
            run.call(1, "fs.read", json!({ "path": "inbox/a.txt" }));
            assert_eq!(
                run.state(1),
                ProcessState::Failed(FailReason::ActionsSpent { actions: 4 }),
                "{mode}"
            );
        }
    }

    #[test]
    fn a_child_and_its_parent_spend_the_same_messages() {
        for mode in ["fork", "thread"] {
            let mut ops = grusmi_testkit::mail_manifest().ops;
            ops.retain(|op| op.name == "mail.send");
            let resources = "mail to send to team@example.com";
            let (mut run, _) =
                cloned_with(ops, resources, "9 actions, 20 minutes and 2 messages", mode);
            for (pid, is_sent) in [(1, true), (0, true), (1, false), (0, false)] {
                let step = run.call(pid, "mail.send", json!({ "content": "x" }));
                assert_eq!(tool_runs(&step).len(), usize::from(is_sent), "{mode} {pid}");
                for (_, call_id, _) in tool_runs(&step) {
                    run.step(tool_done(pid, &call_id));
                }
            }
        }
    }

    #[test]
    fn a_child_and_its_parent_have_the_same_deadline() {
        let (mut run, timer) = cloned("9 actions", "fork");
        run.step(Input::TimerFired { timer });
        for pid in [0, 1] {
            assert_eq!(
                run.state(pid),
                ProcessState::Failed(FailReason::MinutesSpent { minutes: 20 })
            );
        }
    }

    #[test]
    fn the_deadline_goes_on_for_a_child_that_outlives_its_parent() {
        let (mut run, timer) = cloned("9 actions", "fork");
        let closing = json!({ "outcome": "done", "result": "ok" });
        let step = run.call(0, SYS_EXIT, closing.clone());
        let cancel = Output::CancelTimer { timer };
        assert!(!step.outputs.contains(&cancel));
        run.step(Input::TimerFired { timer });
        assert_eq!(
            run.state(1),
            ProcessState::Failed(FailReason::MinutesSpent { minutes: 20 })
        );
        let (mut run, timer) = cloned("9 actions", "fork");
        run.call(0, SYS_EXIT, closing.clone());
        let step = run.call(1, SYS_EXIT, closing);
        assert!(step.outputs.contains(&Output::CancelTimer { timer }));
    }
}
