use std::collections::BTreeMap;

use crate::control::JobEvent;
use crate::{Action, Block, BlockCause, Confidentiality, Item, JobId, LogLine, Pid, TraceEvent};

pub struct InstructionTracker {
    job: JobId,
    processes: BTreeMap<Pid, Place>,
}

#[derive(Clone, Copy, Default)]
struct Place {
    line: Option<u32>,
    item: Option<Item>,
}

impl InstructionTracker {
    pub fn new(job: JobId) -> InstructionTracker {
        InstructionTracker {
            job,
            processes: BTreeMap::new(),
        }
    }

    pub fn line_of(&self, pid: Pid) -> Option<Option<u32>> {
        self.processes.get(&pid).map(|place| place.line)
    }

    fn blocked(
        &self,
        pid: Pid,
        block: Block,
        confidentiality: Confidentiality,
    ) -> Option<JobEvent> {
        let Place { line, item } = *self.processes.get(&pid)?;
        Some(JobEvent::Blocked {
            job: self.job,
            pid,
            line,
            block,
            confidentiality,
            item,
        })
    }

    pub fn event(&mut self, event: &TraceEvent) -> Option<JobEvent> {
        match event {
            TraceEvent::Admitted { job, pid } if *job == self.job => {
                self.processes.entry(*pid).or_default();
                None
            }
            TraceEvent::InstructionStarted {
                job,
                line,
                pid,
                text,
                item,
            } if *job == self.job => {
                let place = Place {
                    line: Some(*line),
                    item: *item,
                };
                self.processes.insert(*pid, place);
                Some(JobEvent::InstructionStarted {
                    job: *job,
                    line: *line,
                    pid: *pid,
                    text: text.clone(),
                    item: *item,
                })
            }
            TraceEvent::LoopAdvanced {
                job,
                line,
                text,
                done,
                total,
            } if *job == self.job => Some(JobEvent::LoopAdvanced {
                job: *job,
                line: *line,
                text: text.clone(),
                done: *done,
                total: *total,
            }),
            TraceEvent::Cloned { parent, child, .. } => {
                if let Some(place) = self.processes.get(parent).copied() {
                    self.processes.insert(*child, place);
                }
                None
            }
            TraceEvent::InstructionEnded {
                job,
                line,
                pid,
                ok,
                core,
                elapsed_ms,
                cost_micros,
                excerpt,
                confidential,
                ..
            } if *job == self.job => {
                let place = self.processes.remove(pid).unwrap_or_default();
                Some(JobEvent::InstructionEnded {
                    job: *job,
                    line: *line,
                    pid: *pid,
                    ok: *ok,
                    core: core.clone(),
                    elapsed_ms: *elapsed_ms,
                    cost_micros: *cost_micros,
                    excerpt: excerpt.clone(),
                    confidential: *confidential,
                    item: place.item,
                })
            }
            TraceEvent::ScopeDenied {
                pid,
                op,
                target,
                confidentiality,
            } => {
                let Place { line, item } = *self.processes.get(pid)?;
                Some(JobEvent::ScopeDenied {
                    job: self.job,
                    pid: *pid,
                    line,
                    op: op.clone(),
                    target: target.clone(),
                    confidentiality: *confidentiality,
                    item,
                })
            }
            TraceEvent::LeakBlocked { pid, tool, .. } => {
                let block = Block {
                    op: tool.clone(),
                    target: String::new(),
                    cause: BlockCause::Leak,
                };
                self.blocked(*pid, block, Confidentiality::Confidential)
            }
            TraceEvent::GrantDenied {
                pid,
                op,
                target,
                confidentiality,
            } => {
                let block = Block {
                    op: op.clone(),
                    target: target.clone(),
                    cause: BlockCause::Grant,
                };
                self.blocked(*pid, block, *confidentiality)
            }
            TraceEvent::PolicyDecided {
                pid,
                operation,
                action: Action::Deny,
                confidentiality,
                ..
            } => {
                let block = Block {
                    op: operation.op.clone(),
                    target: operation.target().to_owned(),
                    cause: BlockCause::Policy,
                };
                self.blocked(*pid, block, *confidentiality)
            }
            TraceEvent::ActionStarted {
                pid,
                op,
                target,
                left,
                confidentiality,
            } => {
                let Place { line, item } = *self.processes.get(pid)?;
                Some(JobEvent::ActionStarted {
                    job: self.job,
                    pid: *pid,
                    line,
                    op: op.clone(),
                    target: target.clone(),
                    left: *left,
                    confidentiality: *confidentiality,
                    item,
                })
            }
            TraceEvent::ActionEnded {
                pid,
                op,
                target,
                outcome,
                left,
                confidentiality,
            } => {
                let Place { line, item } = *self.processes.get(pid)?;
                Some(JobEvent::ActionEnded {
                    job: self.job,
                    pid: *pid,
                    line,
                    op: op.clone(),
                    target: target.clone(),
                    outcome: *outcome,
                    left: *left,
                    confidentiality: *confidentiality,
                    item,
                })
            }
            TraceEvent::OperatorTold {
                job,
                line,
                pid,
                text,
                confidential,
            } if *job == self.job => Some(JobEvent::Told {
                job: *job,
                line: *line,
                pid: *pid,
                item: pid.and_then(|pid| self.processes.get(&pid)?.item),
                text: text.clone(),
                confidential: *confidential,
            }),
            TraceEvent::Migrated { pid, from, to } => {
                let Place { line, item } = *self.processes.get(pid)?;
                Some(JobEvent::Migrated {
                    job: self.job,
                    pid: *pid,
                    line,
                    from: from.clone(),
                    to: to.clone(),
                    item,
                })
            }
            TraceEvent::ServerStartedAgain { job, node } if *job == self.job => {
                Some(JobEvent::ServerStartedAgain {
                    job: *job,
                    node: node.clone(),
                })
            }
            _ => None,
        }
    }
}

pub fn job_events(lines: &[LogLine], job: JobId) -> Vec<JobEvent> {
    let mut tracker = InstructionTracker::new(job);
    lines
        .iter()
        .filter_map(|line| match line {
            LogLine::Trace { event, .. } => tracker.event(event),
            _ => None,
        })
        .collect()
}
