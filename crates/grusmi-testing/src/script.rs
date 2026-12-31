use std::collections::{BTreeMap, VecDeque};

use crate::casefile::{Reply, Turn};
use crate::steps::{StepRef, find_step};

pub(crate) struct Script {
    replies: BTreeMap<u32, VecDeque<Turn>>,
}

impl Script {
    pub(crate) fn new(steps: &[StepRef], replies: &[Reply]) -> Result<Script, String> {
        let mut by_line: BTreeMap<u32, VecDeque<Turn>> = BTreeMap::new();
        for reply in replies {
            let step = find_step(steps, &reply.step)?;
            by_line
                .entry(step.line)
                .or_default()
                .push_back(reply.turn.clone());
        }
        Ok(Script { replies: by_line })
    }

    pub(crate) fn next(&mut self, line: u32) -> Option<Turn> {
        self.replies.get_mut(&line)?.pop_front()
    }

    pub(crate) fn unused(&self) -> impl Iterator<Item = (u32, usize)> {
        self.replies
            .iter()
            .map(|(line, replies)| (*line, replies.len()))
            .filter(|(_, left)| *left > 0)
    }
}
