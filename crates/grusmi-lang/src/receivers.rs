use grusmi_abi::destinations::{addressee, canonical};
use grusmi_abi::device::OpClass;
use grusmi_abi::exe::{Capability, Scope as Reach};

use crate::phrases::Operation;

const AND: &str = " and ";

pub(crate) fn read_receivers(place: &str, text: &str) -> Result<Vec<String>, String> {
    if text.contains(['{', '}']) {
        return Err(format!(
            "write the whole destination `{text}`: a variable cannot choose who receives this"
        ));
    }
    let mut receivers: Vec<String> = Vec::new();
    for receiver in text.split(AND).map(str::trim) {
        if Reach::address(receiver).is_err() {
            return Err(format!(
                "`{receiver}` is not a destination: write it as one word, with `and` between several"
            ));
        }
        let receiver = canonical(receiver);
        if receivers.contains(&receiver) {
            return Err(format!("the destination {receiver} of {place} is repeated"));
        }
        receivers.push(receiver);
    }
    Ok(receivers)
}

fn chosen_by_the_agent<'o>(op: &Operation<'o>, written: Option<&str>) -> Option<&'o str> {
    if op.facts.class == OpClass::Observe && !op.facts.exports {
        return None;
    }
    op.facts
        .destinations
        .iter()
        .map(String::as_str)
        .find(|name| Some(*name) != written)
}

pub(crate) struct Place<'p> {
    pub(crate) name: &'p str,
    pub(crate) scope: Option<Reach>,
    pub(crate) written: Option<&'static str>,
}

pub(crate) fn capabilities(
    place: &Place<'_>,
    chosen: &[&Operation<'_>],
    receivers: &[String],
) -> Result<Vec<Capability>, String> {
    let mut can = Vec::new();
    let mut are_used = receivers.is_empty();
    for op in chosen {
        let capability = |scope: Option<Reach>| Capability {
            op: op.name.to_owned(),
            scope,
        };
        let Some(free) = chosen_by_the_agent(op, place.written) else {
            can.push(capability(place.scope.clone()));
            continue;
        };
        let mode = op.mode.filter(|_| {
            op.facts.class != OpClass::Commit && addressee(&op.facts.destinations) == Some(free)
        });
        let Some(mode) = mode else {
            return Err(format!(
                "an agent cannot use {}: it would choose the <{free}>, which only a line of the program can write",
                op.name
            ));
        };
        if receivers.is_empty() {
            return Err(format!(
                "an agent cannot choose the <{free}> of {}: write it in this line, as in {} to {mode} to <{free}>",
                op.name, place.name
            ));
        }
        are_used = true;
        can.extend(
            receivers
                .iter()
                .map(|receiver| capability(Some(Reach::Address(receiver.clone())))),
        );
    }
    if !are_used {
        return Err(format!(
            "what the agent does with {} takes no destination: remove to {}",
            place.name,
            receivers.join(AND)
        ));
    }
    Ok(can)
}
