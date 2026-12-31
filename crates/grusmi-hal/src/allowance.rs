use grusmi_abi::{LARGEST_CONTEXT, LARGEST_IMAGE};
use serde_json::Value;

use crate::driver::{CoreEvent, DriverError};

pub const TEXT_LIMIT: usize = 16 * 1024 * 1024;
pub const ARGUMENTS_LIMIT: usize = 4 * 1024 * 1024;
pub const CALLS_LIMIT: usize = 256;
pub const NESTING_LIMIT: usize = 64;
pub const ECHO_LIMIT: usize = 1024 * 1024;
pub const EVENTS_LIMIT: usize = 1_000_000;
pub const TEXT_PIECE: usize = 256 * 1024;

const WIDEST_TOKEN: usize = 16;
const MESSAGE_MARGIN: usize = 1024 * 1024;
pub const ARGUMENTS_MESSAGE: usize = ARGUMENTS_LIMIT + MESSAGE_MARGIN;
pub const IMAGE_MESSAGE: usize = LARGEST_IMAGE + MESSAGE_MARGIN;
pub const REQUEST_MESSAGE: usize = LARGEST_CONTEXT as usize * WIDEST_TOKEN + MESSAGE_MARGIN;

const OBJECT_COST: usize = 640;
const ITEM_COST: usize = 64;

pub fn too_large(what: &str) -> DriverError {
    DriverError::Permanent {
        reason: format!("EMSGSIZE: the answer of the driver has {what}"),
    }
}

pub fn within_message(what: &str, size: usize, limit: usize) -> Result<(), DriverError> {
    if size > limit {
        return Err(DriverError::Permanent {
            reason: format!(
                "EMSGSIZE: {what} has {size} bytes, and a message carries {limit} at most"
            ),
        });
    }
    Ok(())
}

pub fn json_cost(text: &str) -> usize {
    let mut cost = text.len();
    let mut quoted = false;
    let mut escaped = false;
    for byte in text.bytes() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'{' if !quoted => cost += OBJECT_COST,
            b'[' | b',' if !quoted => cost += ITEM_COST,
            _ => {}
        }
    }
    cost
}

pub fn within_arguments(cost: usize) -> Result<(), DriverError> {
    if cost > ARGUMENTS_LIMIT {
        return Err(too_large(&format!(
            "more than {ARGUMENTS_LIMIT} bytes of arguments"
        )));
    }
    Ok(())
}

fn nests_within(value: &Value, levels: usize) -> bool {
    let Some(left) = levels.checked_sub(1) else {
        return !value.is_array() && !value.is_object();
    };
    match value {
        Value::Array(items) => items.iter().all(|item| nests_within(item, left)),
        Value::Object(fields) => fields.values().all(|field| nests_within(field, left)),
        _ => true,
    }
}

#[derive(Debug, Default)]
pub struct Allowance {
    events: usize,
    text: usize,
    calls: usize,
    arguments: usize,
}

impl Allowance {
    pub fn admit(&mut self, event: &CoreEvent) -> Result<(), DriverError> {
        self.events += 1;
        if self.events > EVENTS_LIMIT {
            return Err(too_large(&format!("more than {EVENTS_LIMIT} pieces")));
        }
        match event {
            CoreEvent::Text(text) => {
                self.text += text.len();
                if self.text > TEXT_LIMIT {
                    return Err(too_large(&format!("more than {TEXT_LIMIT} bytes of text")));
                }
            }
            CoreEvent::ToolCall(call) => {
                self.calls += 1;
                if self.calls > CALLS_LIMIT {
                    return Err(too_large(&format!("more than {CALLS_LIMIT} tool calls")));
                }
                if !nests_within(&call.arguments, NESTING_LIMIT) {
                    return Err(too_large(&format!(
                        "arguments nested more than {NESTING_LIMIT} levels"
                    )));
                }
                self.arguments +=
                    call.id.len() + call.name.len() + json_cost(&call.arguments.to_string());
                within_arguments(self.arguments)?;
            }
            CoreEvent::Echo(echo) => {
                if echo.len() > ECHO_LIMIT {
                    return Err(too_large(&format!("more than {ECHO_LIMIT} bytes of echo")));
                }
            }
            CoreEvent::Usage(_) | CoreEvent::Quota(_) | CoreEvent::Finish(_) => {}
        }
        Ok(())
    }
}
