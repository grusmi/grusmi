use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU64;
use std::sync::{Mutex, PoisonError};

use grusmi_abi::command::{Command, CommandResult};
use grusmi_devices::Runner;
use grusmi_hal::BoxFuture;
use grusmi_sandbox::{BoxError, BoxOutcome, BoxSpec, Ending, Held, Kept};

use crate::casefile::{CommandAnswer, CommandSection};

impl CommandSection {
    fn resolve(&self, name: &str, serial: usize) -> Result<Command, String> {
        let command = Command {
            image: format!("sha256:{serial:064x}"),
            run: if self.free {
                Vec::new()
            } else {
                vec![name.to_owned()]
            },
            phrase: self
                .phrase
                .clone()
                .unwrap_or_else(|| self.on.phrase(name, self.free)),
            result: self.result.unwrap_or(CommandResult::by_default(self.free)),
            confidential: self.confidential,
            memory_mb: NonZeroU64::MIN,
            seconds: NonZeroU64::MIN,
            on: self.on,
            protected: self.protected.clone(),
            free: self.free,
        };
        command.check(name)?;
        Ok(command)
    }
}

pub(crate) fn resolved(
    sections: &BTreeMap<String, CommandSection>,
) -> Result<BTreeMap<String, Command>, String> {
    sections
        .iter()
        .enumerate()
        .map(|(serial, (name, section))| Ok((name.clone(), section.resolve(name, serial)?)))
        .collect()
}

#[derive(Default)]
pub(crate) struct Answers {
    names: BTreeMap<String, String>,
    left: Mutex<BTreeMap<String, VecDeque<CommandAnswer>>>,
}

fn kept(text: String) -> Kept {
    Kept {
        bytes: text.into_bytes(),
        cut: false,
    }
}

impl Answers {
    pub(crate) fn new(commands: &BTreeMap<String, Command>, written: &[CommandAnswer]) -> Answers {
        let mut left: BTreeMap<String, VecDeque<CommandAnswer>> = BTreeMap::new();
        for answer in written {
            left.entry(answer.name.clone())
                .or_default()
                .push_back(answer.clone());
        }
        Answers {
            names: commands
                .iter()
                .map(|(name, command)| (command.image.clone(), name.clone()))
                .collect(),
            left: Mutex::new(left),
        }
    }

    fn next(&self, name: &str) -> Result<BoxOutcome, BoxError> {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = left
            .get_mut(name)
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| BoxError(format!("the case has no answer left for `{name}`")))?;
        Ok(BoxOutcome {
            ending: Ending::Exited(answer.code),
            stdout: kept(answer.output),
            stderr: kept(answer.errors),
        })
    }

    pub(crate) fn unused(&self) -> Vec<String> {
        let left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        left.iter()
            .filter(|(_, answers)| !answers.is_empty())
            .map(|(name, answers)| match answers.len() {
                1 => format!("1 answer of the command `{name}` was never used"),
                count => format!("{count} answers of the command `{name}` were never used"),
            })
            .collect()
    }
}

impl Runner for Answers {
    fn run<'a>(
        &'a self,
        spec: &'a BoxSpec,
        _: &'a [u8],
        _: Held,
    ) -> BoxFuture<'a, Result<BoxOutcome, BoxError>> {
        let name = self.names.get(&spec.image).map(String::as_str);
        let outcome = self.next(name.unwrap_or_default());
        Box::pin(async move { outcome })
    }

    fn has_image<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async { Ok(true) })
    }
}
