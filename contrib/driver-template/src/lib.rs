#![deny(clippy::print_stdout)]

use grusmi_abi::Confidentiality;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Value, json};

const NAME: &str = "your-name/words";
const VERSION: u32 = 1;
const COUNT: &str = "words.count";

pub fn manifest() -> Manifest {
    Manifest {
        driver: NAME.to_owned(),
        version: VERSION,
        class: DriverClass::Device,
        abi: vec![1],
        flags: Vec::new(),
        ops: vec![OpSpec {
            name: COUNT.to_owned(),
            description: "Count the words of a text".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "The text to count" }
                },
                "required": ["text"]
            }),
            confidentiality: Confidentiality::Public,
            exports: false,
            effects: false,
            class: OpClass::Observe,
            mode: None,
            destinations: Vec::new(),
            phrases: vec!["Count the words of {text}".to_owned()],
            returns: None,
        }],
    }
}

pub fn count(arguments: &Value) -> Result<String, String> {
    arguments
        .get("text")
        .and_then(Value::as_str)
        .map(|text| text.split_whitespace().count().to_string())
        .ok_or_else(|| "write the text in `text`".to_owned())
}

#[derive(Debug, Default)]
pub struct Words;

impl Driver for Words {
    fn describe(&self) -> Manifest {
        manifest()
    }
}

impl DeviceDriver for Words {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            match call.op.as_str() {
                COUNT => {
                    count(&call.arguments).map_err(|reason| DriverError::Permanent { reason })
                }
                _ => Err(DriverError::UnknownOperation {
                    op: call.op.clone(),
                }),
            }
        })
    }
}
