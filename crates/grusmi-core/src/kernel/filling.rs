use grusmi_abi::device::PROGRAM_NAME;
use grusmi_abi::{Pid, ToolCall};
use serde_json::{Map, Value};

use super::Kernel;
use super::addresses::well_formed;

fn wants_the_program(parameter: &Value) -> bool {
    parameter.get("default").and_then(Value::as_str) == Some(PROGRAM_NAME)
}

impl Kernel {
    pub(super) fn filled(&self, pid: Pid, call: &ToolCall) -> Value {
        let mut arguments = call.arguments.clone();
        if well_formed(&call.arguments).is_none() {
            return arguments;
        }
        if let Some(given) = arguments.as_object_mut() {
            self.write_the_address(pid, &call.name, given);
            self.name_the_program(pid, &call.name, given);
        }
        arguments
    }

    fn name_the_program(&self, pid: Pid, op: &str, given: &mut Map<String, Value>) {
        let parameters = self
            .tools
            .get(op)
            .and_then(|info| info.parameters.get("properties")?.as_object());
        for (name, parameter) in parameters.into_iter().flatten() {
            if !wants_the_program(parameter) || given.contains_key(name) {
                continue;
            }
            if let Some(program) = self.process_program(pid) {
                given.insert(name.clone(), Value::from(program));
            }
        }
    }
}
