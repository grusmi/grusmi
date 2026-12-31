use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::exe::{Executable, Step, counted};
use crate::loops::loops;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub most: NonZeroU32,
    pub each: NonZeroU32,
}

impl Quota {
    pub fn check(self, items: u32) -> Result<(), String> {
        let messages = u64::from(items) * u64::from(self.each.get());
        if messages <= u64::from(self.most.get()) {
            return Ok(());
        }
        Err(format!(
            "this loop would send up to {messages} messages and its limit is {}: no item ran",
            self.most
        ))
    }
}

pub fn messages_of(body: &[Step], emits: &impl Fn(&str) -> bool) -> u64 {
    body.iter()
        .map(|step| match step {
            Step::Act { op, .. } => u64::from(emits(op)),
            Step::Agent { can, limits, .. } if can.iter().any(|held| emits(&held.op)) => {
                limits.messages.map_or(0, |limit| u64::from(limit.get()))
            }
            Step::If {
                then, otherwise, ..
            } => messages_of(then, emits).max(messages_of(otherwise, emits)),
            Step::Parallel { branches, .. } => messages_of(branches, emits),
            Step::Instruct { .. }
            | Step::Agent { .. }
            | Step::Decide { .. }
            | Step::ForEach(_)
            | Step::Return { .. } => 0,
        })
        .fold(0, u64::saturating_add)
}

pub fn check_quotas(executable: &Executable, emits: &impl Fn(&str) -> bool) -> Result<(), String> {
    for repeated in loops(&executable.body) {
        let messages = messages_of(&repeated.body, emits);
        let approved = repeated.messages.map_or(0, |quota| quota.each.get());
        if messages > u64::from(approved) {
            return Err(format!(
                "{}: this loop can send {messages} messages for each item and was approved for {approved}; reinstall the program",
                executable.label(repeated.line)
            ));
        }
    }
    Ok(())
}

pub(crate) fn at_most(most: impl Into<u64>) -> String {
    format!("at most {}", counted(most, "message"))
}
