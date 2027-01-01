use std::borrow::Cow;

use grusmi_abi::destinations::{addressee, canonical, is_address};
use grusmi_abi::device::OpClass;
use grusmi_abi::exe::Scope;
use grusmi_abi::{Pid, ToolCall, ToolSpec, excerpt};
use serde_json::{Map, Value, json};

use super::Kernel;
use crate::config::ToolInfo;

const MALFORMED: &str = "_raw";

pub(super) const NO_MESSAGES_LEFT: &str = "error: EDQUOT: no messages left";

pub(super) fn well_formed(arguments: &Value) -> Option<&Map<String, Value>> {
    arguments
        .as_object()
        .filter(|given| !given.contains_key(MALFORMED))
}

fn addresses(scopes: &[Scope]) -> Option<Vec<&str>> {
    let named: Option<Vec<&str>> = scopes
        .iter()
        .map(|scope| match scope {
            Scope::Address(address) => Some(address.as_str()),
            _ => None,
        })
        .collect();
    named.filter(|named| !named.is_empty())
}

pub(super) fn address_reaches(info: &ToolInfo, call: &ToolCall, scopes: &[Scope]) -> Option<bool> {
    let addresses = addresses(scopes)?;
    let given = well_formed(&call.arguments).zip(addressee(&info.destinations));
    Some(
        given.is_some_and(|(given, parameter)| match given.get(parameter) {
            None => addresses.len() == 1,
            Some(Value::String(address)) => addresses.contains(&canonical(address).as_str()),
            Some(_) => false,
        }),
    )
}

pub(super) fn for_the_driver(mut scopes: Vec<Scope>) -> Vec<Scope> {
    scopes.retain(|scope| !matches!(scope, Scope::Address(_)));
    scopes
}

fn without(parameters: &mut Value, parameter: &str) {
    if let Some(properties) = parameters
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        properties.remove(parameter);
    }
    if let Some(required) = parameters.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|name| name != parameter);
    }
}

fn choosing(parameters: &mut Value, parameter: &str, addresses: &[&str]) {
    if let Some(known) = parameters
        .get_mut("properties")
        .and_then(|properties| properties.get_mut(parameter)?.as_object_mut())
    {
        known.insert("enum".to_owned(), json!(addresses));
    }
    if let Some(known) = parameters.as_object_mut() {
        let required = known.entry("required").or_insert_with(|| json!([]));
        if let Some(required) = required
            .as_array_mut()
            .filter(|required| !required.iter().any(|name| name == parameter))
        {
            required.push(Value::from(parameter));
        }
    }
}

fn addressed(tool: &ToolSpec, parameter: &str, addresses: &[&str]) -> ToolSpec {
    let mut tool = tool.clone();
    if let [only] = addresses {
        without(&mut tool.parameters, parameter);
        let hole = format!("{{{parameter}}}");
        tool.description = if tool.description.contains(&hole) {
            tool.description.replace(&hole, only)
        } else {
            format!(
                "{}. It always goes to {only}.",
                tool.description.trim_end_matches('.')
            )
        };
    } else {
        choosing(&mut tool.parameters, parameter, addresses);
    }
    tool
}

fn told_argument(info: &ToolInfo, name: &str, value: &Value) -> Option<String> {
    let declared = info.parameters.get("properties")?.get(name)?;
    let is_bounded = declared.get("maxLength").is_some();
    Some(match value {
        Value::String(text) if is_bounded => format!("{name} {}", excerpt(text)),
        Value::String(text) => format!("{name} of {} bytes", text.len()),
        Value::Array(_) | Value::Object(_) => {
            format!("{name} of {} bytes", value.to_string().len())
        }
        other => format!("{name} {other}"),
    })
}

impl Kernel {
    pub(super) fn emits(&self, op: &str) -> bool {
        self.tools
            .get(op)
            .is_some_and(|info| info.class == OpClass::Emit)
    }

    pub(super) fn write_the_address(&self, pid: Pid, op: &str, given: &mut Map<String, Value>) {
        let scopes = self.scopes(pid, op).unwrap_or_default();
        let parameter = self
            .tools
            .get(op)
            .and_then(|info| addressee(&info.destinations));
        let (Some(parameter), Some(addresses)) = (parameter, addresses(&scopes)) else {
            return;
        };
        if let Some(Value::String(address)) = given.get_mut(parameter) {
            *address = canonical(address);
        }
        if let [only] = addresses.as_slice() {
            given.entry(parameter).or_insert_with(|| Value::from(*only));
        }
    }

    pub(super) fn addressed_to(&self, pid: Pid, call: &ToolCall) -> Option<String> {
        addresses(&self.scopes(pid, &call.name)?)?;
        let parameter = addressee(&self.tools.get(&call.name)?.destinations)?;
        self.filled(pid, call)
            .get(parameter)?
            .as_str()
            .map(str::to_owned)
    }

    pub(super) fn as_offered<'t>(&self, pid: Pid, tool: &'t ToolSpec) -> Cow<'t, ToolSpec> {
        let scopes = self.scopes(pid, &tool.name).unwrap_or_default();
        let parameter = self
            .tools
            .get(&tool.name)
            .and_then(|info| addressee(&info.destinations));
        match (parameter, addresses(&scopes)) {
            (Some(parameter), Some(addresses)) => {
                Cow::Owned(addressed(tool, parameter, &addresses))
            }
            _ => Cow::Borrowed(tool),
        }
    }

    pub(super) fn told_message(&self, pid: Pid, call: &ToolCall, target: String) -> String {
        let Some(info) = self.tools.get(&call.name) else {
            return target;
        };
        let filled = self.filled(pid, call);
        let contents = filled
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| !info.destinations.contains(name))
            .filter_map(|(name, value)| told_argument(info, name, value));
        let told: Vec<String> = Some(target)
            .filter(|target| !target.is_empty())
            .into_iter()
            .chain(contents)
            .collect();
        told.join(", ")
    }

    pub(super) fn told_sending(&self, pid: Pid, call: &ToolCall) -> Option<String> {
        let info = self.tools.get(&call.name)?;
        let named = info.destinations.iter().filter(|name| is_address(name));
        if !self.emits(&call.name) && named.clone().next().is_none() {
            return None;
        }
        if self.exceeds(pid, &call.name) {
            return Some(String::new());
        }
        let filled = self.filled(pid, call);
        let addresses: Vec<String> = named
            .filter_map(|name| filled.get(name)?.as_str())
            .map(|address| self.shown_target(pid, &call.name, &excerpt(address)))
            .filter(|address| !address.is_empty())
            .collect();
        Some(self.told_message(pid, call, addresses.join(", ")))
    }

    pub(super) fn has_sent_its_messages(&self, pid: Pid, op: &str) -> bool {
        self.emits(op)
            && self
                .quota(pid)
                .is_some_and(|quota| quota.sent >= quota.messages)
    }

    pub(super) fn spend_message(&mut self, pid: Pid, op: &str) {
        if self.emits(op)
            && let Some(quota) = self.quota_mut(pid)
        {
            quota.sent += 1;
        }
    }
}
