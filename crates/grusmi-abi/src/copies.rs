use serde_json::Value;

use crate::Schema;
use crate::command::command_of;
use crate::device::OpSpec;
use crate::exe::{Capability, Scope};
use crate::flows::node_of;

pub const COPY_NODE: &str = "copy";
pub const COPY_NAME: &str = "into";

const CHANGE_A_COPY: &str = "copy.write";

pub fn copy_scope(name: &str) -> Scope {
    Scope::Path(format!("{name}/"))
}

pub fn used_copies(can: &[Capability]) -> impl Iterator<Item = &str> {
    can.iter().filter_map(Capability::copy)
}

pub fn changed_copies(can: &[Capability]) -> impl Iterator<Item = &str> {
    can.iter()
        .filter(|capability| capability.op == CHANGE_A_COPY)
        .filter_map(Capability::copy)
}

pub fn shown_to_a_model(parameters: &Value) -> Value {
    let mut shown = parameters.clone();
    let Some(name) = parameter_of_a_copy(parameters) else {
        return shown;
    };
    if let Some(properties) = shown.get_mut("properties").and_then(Value::as_object_mut) {
        properties.remove(name);
    }
    if let Some(required) = shown.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|known| known != name);
    }
    shown
}

fn parameter_of_a_copy(parameters: &Value) -> Option<&str> {
    let kind = Value::from(Schema::Resource);
    let properties = parameters.get("properties")?.as_object()?;
    properties
        .iter()
        .find(|(_, parameter)| **parameter == kind)
        .map(|(name, _)| name.as_str())
}

impl Capability {
    pub fn copy(&self) -> Option<&str> {
        let reaches_copies = node_of(&self.op) == COPY_NODE || command_of(&self.op).is_some();
        match &self.scope {
            Some(Scope::Path(place)) if reaches_copies => place.strip_suffix('/'),
            _ => None,
        }
    }
}

impl OpSpec {
    pub fn gives_a_copy(&self) -> bool {
        self.returns == Some(Schema::Resource)
    }

    pub fn copy_parameter(&self) -> Option<&str> {
        parameter_of_a_copy(&self.parameters)
    }
}
