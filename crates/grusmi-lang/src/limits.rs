use std::num::NonZeroU32;

use grusmi_abi::device::OpClass;
use grusmi_abi::exe::{Capability, Limits};

use crate::phrases::Phrases;

const AND: &str = " and ";
const COMMA: &str = ", ";
const MINUTES_IN_AN_HOUR: u32 = 60;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Actions,
    Minutes,
    Messages,
}

fn kind_of(unit: &str) -> Option<(Kind, u32)> {
    match unit {
        "action" | "actions" => Some((Kind::Actions, 1)),
        "minute" | "minutes" => Some((Kind::Minutes, 1)),
        "hour" | "hours" => Some((Kind::Minutes, MINUTES_IN_AN_HOUR)),
        "message" | "messages" => Some((Kind::Messages, 1)),
        _ => None,
    }
}

fn parts(text: &str) -> Vec<&str> {
    match text.split_once(AND) {
        Some((first, last)) => first.split(COMMA).chain([last]).collect(),
        None => vec![text],
    }
}

pub(crate) fn read_limits(text: &str) -> Result<Limits, String> {
    let not_a_limit = || {
        format!(
            "`{text}` is not a limit: write <n> actions, <n> minutes, <n> hours, or <n> actions and one of the others; an agent that sends ends with <n> messages"
        )
    };
    let mut limits = Limits::default();
    let mut last = None;
    for part in parts(text) {
        let (count, unit) = part.split_once(' ').ok_or_else(not_a_limit)?;
        let is_a_count = !count.is_empty() && count.chars().all(|c| c.is_ascii_digit());
        let (kind, each) = kind_of(unit)
            .filter(|_| is_a_count)
            .ok_or_else(not_a_limit)?;
        if last.is_some_and(|last| last >= kind) {
            return Err(not_a_limit());
        }
        last = Some(kind);
        let total = count
            .parse::<u32>()
            .ok()
            .and_then(|count| count.checked_mul(each))
            .ok_or_else(|| format!("`{text}` is too much for a limit"))?;
        let total = NonZeroU32::new(total).ok_or("a limit must be at least 1")?;
        let limit = match kind {
            Kind::Actions => &mut limits.actions,
            Kind::Minutes => &mut limits.minutes,
            Kind::Messages => &mut limits.messages,
        };
        *limit = Some(total);
    }
    if !limits.stops() {
        return Err(
            "a limit of messages does not stop an agent: write also a limit of actions or time"
                .to_owned(),
        );
    }
    Ok(limits)
}

pub(crate) fn check_messages(
    can: &[Capability],
    limits: &Limits,
    phrases: &Phrases,
) -> Result<(), String> {
    let sends = can.iter().any(|capability| {
        phrases
            .facts(&capability.op)
            .is_some_and(|facts| facts.class == OpClass::Emit)
    });
    match (sends, limits.messages) {
        (true, None) => Err(
            "an agent that sends needs a limit of messages, as in up to 20 actions and 2 messages"
                .to_owned(),
        ),
        (false, Some(_)) => {
            Err("this agent sends nothing: remove the limit of messages".to_owned())
        }
        _ => Ok(()),
    }
}
