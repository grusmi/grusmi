use std::collections::BTreeMap;

use grusmi_abi::bridge::{Hint, Survey, SurveyedTool, is_a_tool_name};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::schema::{parameters, problem_of};

pub(crate) const MOST_TOOLS: usize = 1_000;
const LONGEST_DESCRIPTION: usize = 300;
const LONGEST_NAME: usize = 200;

#[derive(Clone, Debug)]
pub(crate) struct Tool {
    pub(crate) name: String,
    pub(crate) input: Value,
    pub(crate) fingerprint: String,
    pub(crate) problem: Option<String>,
    description: String,
    hints: Vec<Hint>,
    text_fingerprint: String,
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let ordered: BTreeMap<&String, Value> = map
                .iter()
                .map(|(key, inner)| (key, sorted(inner)))
                .collect();
            json!(ordered)
        }
        Value::Array(items) => items.iter().map(sorted).collect(),
        other => other.clone(),
    }
}

fn fingerprint(value: &Value) -> String {
    let bytes = serde_json::to_vec(&sorted(value)).expect("a JSON value always serializes");
    let digits: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{digits}")
}

fn cut(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    format!("{}…", &text[..text.floor_char_boundary(limit)])
}

fn hints(annotations: Option<&Value>) -> Vec<Hint> {
    let says = |name: &str, value: bool| {
        annotations
            .and_then(|annotations| annotations.get(name))
            .and_then(Value::as_bool)
            == Some(value)
    };
    let reads = says("readOnlyHint", true);
    let table = [
        (Hint::ReadOnly, reads),
        (Hint::Additive, !reads && says("destructiveHint", false)),
        (Hint::Destructive, says("destructiveHint", true)),
        (Hint::Idempotent, !reads && says("idempotentHint", true)),
    ];
    let said = table.into_iter().filter(|(_, said)| *said);
    said.map(|(hint, _)| hint).collect()
}

impl Tool {
    fn read(listed: &Value) -> Option<Tool> {
        let name = listed.get("name").and_then(Value::as_str)?;
        let part = |key: &str| listed.get(key).cloned().unwrap_or(Value::Null);
        let (input, output) = (part("inputSchema"), listed.get("outputSchema"));
        let annotations = listed.get("annotations");
        let problem = if is_a_tool_name(name) {
            problem_of(&input, output)
        } else {
            Some("its name cannot be written in a node".to_owned())
        };
        Some(Tool {
            name: name.to_owned(),
            fingerprint: fingerprint(&json!({
                "name": name,
                "inputSchema": input,
                "outputSchema": output,
                "annotations": annotations,
            })),
            text_fingerprint: fingerprint(&json!({
                "title": listed.get("title"),
                "description": listed.get("description"),
            })),
            description: listed
                .get("description")
                .and_then(Value::as_str)
                .map(|text| cut(text, LONGEST_DESCRIPTION))
                .unwrap_or_default(),
            hints: hints(annotations),
            problem,
            input,
        })
    }

    fn surveyed(&self) -> SurveyedTool {
        SurveyedTool {
            name: cut(&self.name, LONGEST_NAME),
            description: self.description.clone(),
            parameters: parameters(&self.input),
            hints: self.hints.clone(),
            fingerprint: self.fingerprint.clone(),
            text_fingerprint: self.text_fingerprint.clone(),
            problem: self.problem.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Listing {
    tools: BTreeMap<String, Tool>,
}

impl Listing {
    pub(crate) fn add(&mut self, page: &Value) -> Result<(), String> {
        let tools = page
            .get("tools")
            .and_then(Value::as_array)
            .ok_or("the server gave no list of tools")?;
        for listed in tools {
            let tool = Tool::read(listed).ok_or("the server listed a tool without a name")?;
            if self.tools.len() >= MOST_TOOLS {
                return Err(format!("the server lists more than {MOST_TOOLS} tools"));
            }
            let name = tool.name.clone();
            let is_repeated = self.tools.insert(name.clone(), tool).is_some();
            if let Some(tool) = self.tools.get_mut(&name).filter(|_| is_repeated) {
                tool.problem = Some("the server lists it twice".to_owned());
            }
        }
        Ok(())
    }

    pub(crate) fn tool(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name)
    }

    pub(crate) fn survey(&self, revision: &str) -> Survey {
        Survey {
            revision: revision.to_owned(),
            tools: self.tools.values().map(Tool::surveyed).collect(),
        }
    }
}
