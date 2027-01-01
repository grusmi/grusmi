use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::control::JobEvent;
use grusmi_abi::server_box::started_again;
use grusmi_abi::{
    Action, ActionOutcome, CoreId, InstructionTracker, Item, JobId, LineTable, LogLine, Operation,
    Output, Pid, TraceEvent, Trust, TurnId, excerpt, operation_label,
};
use serde::Serialize;
use serde_json::Value;

use crate::live::{dollars, printable, seconds, told_lines};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum Entry {
    Instruction {
        line: u32,
        pid: Pid,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
        ok: Option<bool>,
        core: Option<CoreId>,
        elapsed_ms: u64,
        cost_micros: u64,
        excerpt: String,
        confidential: bool,
        trust: Trust,
    },
    Turn {
        line: Option<u32>,
        pid: Pid,
        turn: TurnId,
        core: CoreId,
        tokens: u64,
        cost_micros: u64,
    },
    Call {
        line: Option<u32>,
        pid: Pid,
        tool: String,
        target: String,
    },
    Action {
        line: Option<u32>,
        pid: Pid,
        tool: String,
        target: String,
        outcome: Option<ActionOutcome>,
        left: Option<u32>,
    },
    Policy {
        line: Option<u32>,
        pid: Pid,
        operation: Operation,
        rule: Option<String>,
        action: Action,
        would_block: bool,
    },
    Denied {
        line: Option<u32>,
        pid: Pid,
        op: String,
        target: String,
    },
    Leak {
        line: Option<u32>,
        pid: Pid,
        tool: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        sources: Vec<String>,
    },
    Ungranted {
        line: Option<u32>,
        pid: Pid,
        op: String,
        target: String,
    },
    Rejected {
        line: Option<u32>,
        pid: Pid,
        attempt: u8,
        problem: String,
    },
    Moved {
        line: Option<u32>,
        pid: Pid,
        from: CoreId,
        to: CoreId,
    },
    Question {
        line: Option<u32>,
        pid: Pid,
        question: String,
    },
    Told {
        line: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pid: Option<Pid>,
        text: String,
        confidential: bool,
    },
    ServerStartedAgain {
        line: Option<u32>,
        node: String,
    },
    Finished {
        ok: bool,
        excerpt: String,
        tokens: u64,
        turns: u64,
        calls: u64,
        cost_micros: u64,
    },
}

impl Entry {
    fn pid(&self) -> Option<Pid> {
        match self {
            Entry::Instruction { pid, .. }
            | Entry::Turn { pid, .. }
            | Entry::Call { pid, .. }
            | Entry::Action { pid, .. }
            | Entry::Policy { pid, .. }
            | Entry::Denied { pid, .. }
            | Entry::Leak { pid, .. }
            | Entry::Ungranted { pid, .. }
            | Entry::Rejected { pid, .. }
            | Entry::Moved { pid, .. }
            | Entry::Question { pid, .. } => Some(*pid),
            Entry::Told { pid, .. } => *pid,
            Entry::ServerStartedAgain { .. } | Entry::Finished { .. } => None,
        }
    }

    pub(crate) fn line(&self) -> Option<u32> {
        match self {
            Entry::Instruction { line, .. } => Some(*line),
            Entry::Turn { line, .. }
            | Entry::Call { line, .. }
            | Entry::Action { line, .. }
            | Entry::Policy { line, .. }
            | Entry::Denied { line, .. }
            | Entry::Leak { line, .. }
            | Entry::Ungranted { line, .. }
            | Entry::Rejected { line, .. }
            | Entry::Moved { line, .. }
            | Entry::Question { line, .. }
            | Entry::Told { line, .. }
            | Entry::ServerStartedAgain { line, .. } => *line,
            Entry::Finished { .. } => None,
        }
    }
}

fn target_of(arguments: &Value, resolved: Option<&String>) -> String {
    if let Some(resolved) = resolved {
        return resolved.clone();
    }
    ["path", "url", "host"]
        .iter()
        .find_map(|key| arguments.get(key).and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

struct Teller {
    tracker: InstructionTracker,
    job: JobId,
    entries: Vec<Entry>,
    open: BTreeMap<Pid, usize>,
    agents: BTreeSet<Pid>,
    ok: Option<bool>,
    output: String,
}

impl Teller {
    fn of_process(&self, pid: Pid, make: impl FnOnce(Option<u32>) -> Entry) -> Option<Entry> {
        self.tracker.line_of(pid).map(make)
    }

    fn telling(&self, line: u32) -> Option<Pid> {
        self.open
            .iter()
            .find(|(_, index)| self.entries[**index].line() == Some(line))
            .map(|(pid, _)| *pid)
    }

    fn only_open_line(&self) -> Option<u32> {
        let mut open = self.open.values();
        let only = open.next().filter(|_| open.next().is_none())?;
        self.entries[*only].line()
    }

    fn close_action(&mut self, ended: &Entry) -> bool {
        let Entry::Action {
            pid,
            tool,
            target,
            outcome: fate,
            left: rest,
            ..
        } = ended
        else {
            return false;
        };
        for entry in &mut self.entries {
            if let Entry::Action {
                pid: of,
                tool: known,
                target: at,
                outcome: outcome @ None,
                left,
                ..
            } = entry
                && (&*of, &*known, &*at) == (pid, tool, target)
            {
                *outcome = *fate;
                *left = *rest;
                return true;
            }
        }
        false
    }

    fn trace(&mut self, event: &TraceEvent) {
        let entry = match event {
            TraceEvent::TurnEnded {
                pid,
                turn,
                core,
                usage,
                cost,
            } => self.of_process(*pid, |line| Entry::Turn {
                line,
                pid: *pid,
                turn: *turn,
                core: core.clone(),
                tokens: usage.map_or(0, |usage| usage.total()),
                cost_micros: (cost * 1_000_000.0).round() as u64,
            }),
            TraceEvent::PolicyDecided {
                pid,
                operation,
                rule,
                action,
                ..
            }
            | TraceEvent::PolicyWouldBlock {
                pid,
                operation,
                rule,
                action,
            } => self.of_process(*pid, |line| Entry::Policy {
                line,
                pid: *pid,
                operation: operation.clone(),
                rule: rule.clone(),
                action: *action,
                would_block: matches!(event, TraceEvent::PolicyWouldBlock { .. }),
            }),
            TraceEvent::LeakBlocked { pid, tool, sources } => {
                self.of_process(*pid, |line| Entry::Leak {
                    line,
                    pid: *pid,
                    tool: tool.clone(),
                    sources: sources.clone(),
                })
            }
            TraceEvent::GrantDenied {
                pid, op, target, ..
            } => self.of_process(*pid, |line| Entry::Ungranted {
                line,
                pid: *pid,
                op: op.clone(),
                target: target.clone(),
            }),
            TraceEvent::ResultRejected {
                pid,
                attempt,
                problem,
            } => self.of_process(*pid, |line| Entry::Rejected {
                line,
                pid: *pid,
                attempt: *attempt,
                problem: problem.clone(),
            }),
            TraceEvent::ProgramFinished {
                job, ok, output, ..
            } if *job == self.job => {
                self.ok = Some(*ok);
                self.output.clone_from(output);
                None
            }
            TraceEvent::JobFinished { job, ok, .. } if *job == self.job => {
                self.ok.get_or_insert(*ok);
                None
            }
            TraceEvent::JobAccounted {
                job,
                tokens,
                turns,
                calls,
                cost_micros,
            } if *job == self.job => Some(Entry::Finished {
                ok: self.ok.unwrap_or(false),
                excerpt: excerpt(&self.output),
                tokens: *tokens,
                turns: *turns,
                calls: *calls,
                cost_micros: *cost_micros,
            }),
            _ => None,
        };
        self.entries.extend(entry);
        let used = match event {
            TraceEvent::InstructionEnded { trust, .. } => *trust,
            _ => Trust::Untrusted,
        };
        match self.tracker.event(event) {
            Some(JobEvent::InstructionStarted {
                line,
                pid,
                text,
                item,
                ..
            }) => {
                self.open.insert(pid, self.entries.len());
                self.entries.push(Entry::Instruction {
                    line,
                    pid,
                    text,
                    item,
                    ok: None,
                    core: None,
                    elapsed_ms: 0,
                    cost_micros: 0,
                    excerpt: String::new(),
                    confidential: false,
                    trust: Trust::Trusted,
                });
            }
            Some(JobEvent::InstructionEnded {
                pid,
                ok: ended,
                core: ran_on,
                elapsed_ms: took,
                cost_micros: spent,
                excerpt: result,
                confidential: private,
                ..
            }) => {
                if let Some(Entry::Instruction {
                    ok,
                    core,
                    elapsed_ms,
                    cost_micros,
                    excerpt,
                    confidential,
                    trust,
                    ..
                }) = self
                    .open
                    .remove(&pid)
                    .and_then(|index| self.entries.get_mut(index))
                {
                    *ok = Some(ended);
                    *core = ran_on;
                    *elapsed_ms = took;
                    *cost_micros = spent;
                    *excerpt = result;
                    *confidential = private;
                    *trust = used;
                }
            }
            Some(JobEvent::ScopeDenied {
                line,
                pid,
                op,
                target,
                ..
            }) => self.entries.push(Entry::Denied {
                line,
                pid,
                op,
                target,
            }),
            Some(JobEvent::ActionStarted {
                line,
                pid,
                op,
                target,
                left,
                ..
            }) => {
                self.agents.insert(pid);
                self.entries.push(Entry::Action {
                    line,
                    pid,
                    tool: op,
                    target,
                    outcome: None,
                    left,
                });
            }
            Some(JobEvent::ActionEnded {
                line,
                pid,
                op,
                target,
                outcome,
                left,
                ..
            }) => {
                let ended = Entry::Action {
                    line,
                    pid,
                    tool: op,
                    target,
                    outcome: Some(outcome),
                    left,
                };
                if !self.close_action(&ended) {
                    self.entries.push(ended);
                }
            }
            Some(JobEvent::Migrated {
                line,
                pid,
                from,
                to,
                ..
            }) => self.entries.push(Entry::Moved {
                line,
                pid,
                from,
                to,
            }),
            Some(JobEvent::Told {
                line,
                pid,
                text,
                confidential,
                ..
            }) => self.entries.push(Entry::Told {
                line: Some(line),
                pid: pid.or_else(|| self.telling(line)),
                text,
                confidential,
            }),
            Some(JobEvent::ServerStartedAgain { node, .. }) => {
                self.entries.push(Entry::ServerStartedAgain {
                    line: self.only_open_line(),
                    node,
                });
            }
            _ => {}
        }
    }

    fn output(&mut self, output: &Output) {
        let entry = match output {
            Output::RunTool { pid, .. } if self.agents.contains(pid) => None,
            Output::RunTool {
                pid,
                tool,
                arguments,
                resolved,
                ..
            } => self.of_process(*pid, |line| Entry::Call {
                line,
                pid: *pid,
                tool: tool.clone(),
                target: target_of(arguments, resolved.as_ref()),
            }),
            Output::AskOperator { pid, question } => {
                self.of_process(*pid, |line| Entry::Question {
                    line,
                    pid: *pid,
                    question: question.clone(),
                })
            }
            _ => None,
        };
        self.entries.extend(entry);
    }
}

pub fn story(lines: &[LogLine], job: JobId) -> Vec<Entry> {
    let mut teller = Teller {
        tracker: InstructionTracker::new(job),
        job,
        entries: Vec::new(),
        open: BTreeMap::new(),
        agents: BTreeSet::new(),
        ok: None,
        output: String::new(),
    };
    for line in lines {
        match line {
            LogLine::Trace { event, .. } => teller.trace(event),
            LogLine::Output { output, .. } => teller.output(output),
            _ => {}
        }
    }
    teller.entries
}

fn operation_text(operation: &Operation) -> String {
    let detail = [&operation.path, &operation.resource, &operation.kind]
        .into_iter()
        .find_map(Option::as_deref);
    match detail {
        Some(detail) => format!("{} {detail}", operation.op),
        None => operation.op.clone(),
    }
}

fn action_text(action: Action) -> &'static str {
    match action {
        Action::Allow => "allow",
        Action::Ask => "ask",
        Action::Deny => "deny",
    }
}

fn result_text(excerpt: &str) -> String {
    if excerpt.is_empty() {
        String::new()
    } else {
        format!(" → \"{excerpt}\"")
    }
}

fn header(entry: &Entry, table: &LineTable) -> String {
    let Entry::Instruction {
        line,
        text,
        item,
        ok,
        core,
        elapsed_ms,
        cost_micros,
        excerpt,
        trust,
        ..
    } = entry
    else {
        return String::new();
    };
    let label = match table.place(*line) {
        Some(place) => format!("{place} "),
        None => format!("{:<4}", format!("L{line}")),
    };
    let text = match item {
        Some(item) => format!("{text} ({item})"),
        None => text.clone(),
    };
    let Some(ok) = ok else {
        return format!("{label}… {text} (did not finish)");
    };
    let mark = if *ok { '✓' } else { '✗' };
    let mut parts = vec![format!("{label}{mark} {text}{}", result_text(excerpt))];
    parts.extend(core.as_ref().map(|core| core.0.clone()));
    parts.push(seconds(*elapsed_ms));
    parts.push(dollars(*cost_micros));
    if *trust == Trust::Untrusted {
        parts.push("untrusted data".to_owned());
    }
    parts.join(" · ")
}

fn detail(entry: &Entry) -> String {
    match entry {
        Entry::Turn {
            turn,
            core,
            tokens,
            cost_micros,
            ..
        } => format!(
            "turn {} on {} · {tokens} tokens · {}",
            turn.0,
            core.0,
            dollars(*cost_micros)
        ),
        Entry::Call { tool, target, .. } => format!("call {tool} {target}").trim_end().to_owned(),
        Entry::Action {
            tool,
            target,
            outcome,
            left,
            ..
        } => {
            let fate = outcome.map_or("did not finish", ActionOutcome::label);
            let left = left.map(|left| format!(" · {left} left"));
            format!(
                "action {}: {fate}{}",
                operation_label(tool, target),
                left.unwrap_or_default()
            )
        }
        Entry::Policy {
            operation,
            rule,
            action,
            would_block,
            ..
        } => {
            let rule = rule
                .as_ref()
                .map(|rule| format!(" (rule {rule})"))
                .unwrap_or_default();
            let verdict = if *would_block {
                format!("would {}", action_text(*action))
            } else {
                action_text(*action).to_owned()
            };
            format!("policy {}: {verdict}{rule}", operation_text(operation))
        }
        Entry::Denied { op, target, .. } => {
            format!("blocked: {} (out of scope)", operation_label(op, target))
        }
        Entry::Leak { tool, sources, .. } if sources.is_empty() => format!("leak blocked: {tool}"),
        Entry::Leak { tool, sources, .. } => format!(
            "leak blocked: {tool}, no Share covers {}",
            sources.join(", ")
        ),
        Entry::Ungranted { op, target, .. } => {
            format!("blocked: {} (not declared)", operation_label(op, target))
        }
        Entry::Rejected {
            attempt, problem, ..
        } => format!("repair {attempt}: {problem}"),
        Entry::Moved { from, to, .. } => {
            format!("moved {} → {}: confidential data", from.0, to.0)
        }
        Entry::Question { question, .. } => format!("question: {question}"),
        Entry::ServerStartedAgain { node, .. } => started_again(node),
        Entry::Told { .. } | Entry::Instruction { .. } | Entry::Finished { .. } => String::new(),
    }
}

fn details(entry: &Entry) -> Vec<String> {
    match entry {
        Entry::Told { text, .. } => told_lines(text),
        _ => vec![detail(entry)],
    }
}

fn totals(entry: &Entry) -> String {
    let Entry::Finished {
        ok,
        excerpt,
        tokens,
        turns,
        calls,
        cost_micros,
    } = entry
    else {
        return String::new();
    };
    let status = if *ok { "done" } else { "failed" };
    format!(
        "total: {status} · {tokens} tokens · {turns} turns · {calls} calls · {}{}",
        dollars(*cost_micros),
        result_text(excerpt)
    )
}

fn blocked_line(entry: &Entry) -> Option<u32> {
    match entry {
        Entry::Denied { line, .. }
        | Entry::Leak { line, .. }
        | Entry::Ungranted { line, .. }
        | Entry::Policy {
            line,
            action: Action::Deny,
            would_block: false,
            ..
        } => *line,
        _ => None,
    }
}

pub(crate) fn blocked_steps(entries: &[Entry], table: &LineTable) -> Vec<String> {
    let step = |entry| {
        let line = blocked_line(entry)?;
        let text = detail(entry);
        let what = text.strip_prefix("blocked: ").unwrap_or(&text);
        Some(format!("{}: {}", table.label(line), printable(what)))
    };
    entries.iter().filter_map(step).collect()
}

pub fn story_lines(entries: &[Entry], table: &LineTable) -> Vec<String> {
    let mut loose: Vec<&Entry> = Vec::new();
    let mut groups: Vec<(&Entry, Vec<&Entry>)> = Vec::new();
    let mut by_line: BTreeMap<u32, usize> = BTreeMap::new();
    let mut by_pid: BTreeMap<Pid, usize> = BTreeMap::new();
    let mut finished = None;
    for entry in entries {
        match entry {
            Entry::Instruction { line, pid, .. } => {
                by_line.insert(*line, groups.len());
                by_pid.insert(*pid, groups.len());
                groups.push((entry, Vec::new()));
            }
            Entry::Finished { .. } => finished = Some(entry),
            other => {
                let own = other.pid().and_then(|pid| by_pid.get(&pid));
                match own.or_else(|| by_line.get(&other.line()?)) {
                    Some(index) => groups[*index].1.push(other),
                    None => loose.push(other),
                }
            }
        }
    }
    let indent = |entry: &&Entry| {
        details(entry)
            .into_iter()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
    };
    let mut lines = Vec::new();
    if !loose.is_empty() {
        lines.push("job".to_owned());
        lines.extend(loose.iter().flat_map(indent));
    }
    for (instruction, children) in &groups {
        lines.push(header(instruction, table));
        lines.extend(children.iter().flat_map(indent));
    }
    lines.extend(finished.map(totals));
    lines.iter().map(|line| printable(line)).collect()
}
