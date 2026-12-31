use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use grusmi_abi::{CpuError, CpuRequest, Message, MessagePart, Role, ToolCall};
use grusmi_driver_llm::echo::Origin;
use grusmi_driver_llm::names::Names;
use grusmi_driver_llm::permanent;
use serde_json::{Map, Value, json};

use crate::LONGEST_NAME;

const LONGEST_ANSWER: u32 = 32_000;
const MOST_MARKS: usize = 4;

fn part_block(part: MessagePart<'_>) -> Value {
    match part {
        MessagePart::Text(text) => json!({ "type": "text", "text": text }),
        MessagePart::Image(shown) => json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": shown.image.format.media_type(),
                "data": STANDARD.encode(&shown.content)
            }
        }),
    }
}

fn is_blank(block: &Value) -> bool {
    block["type"] == "text"
        && block["text"]
            .as_str()
            .is_none_or(|text| text.trim().is_empty())
}

fn blocks_of(message: &Message) -> Result<Vec<Value>, CpuError> {
    let mut blocks: Vec<Value> = message
        .parts()
        .map_err(permanent)?
        .into_iter()
        .map(part_block)
        .collect();
    blocks.retain(|block| !is_blank(block));
    Ok(blocks)
}

fn call_block(names: &Names, call: &ToolCall) -> Value {
    let input = if call.arguments.is_object() {
        call.arguments.clone()
    } else {
        json!({ "value": call.arguments })
    };
    json!({ "type": "tool_use", "id": call.id, "name": names.theirs(&call.name), "input": input })
}

fn replayed(names: &Names, message: &Message, layout: &Value) -> Option<Vec<Value>> {
    let mut text = message.text.as_deref().unwrap_or_default();
    let mut calls = message.tool_calls.iter();
    let mut blocks = Vec::new();
    for block in layout.as_array()? {
        blocks.push(match block["type"].as_str()? {
            "text" => {
                let length = usize::try_from(block["bytes"].as_u64()?).ok()?;
                let (piece, rest) = text.split_at_checked(length)?;
                text = rest;
                json!({ "type": "text", "text": piece })
            }
            "tool_use" => call_block(names, calls.next()?),
            _ => block.clone(),
        });
    }
    (text.is_empty() && calls.next().is_none()).then_some(blocks)
}

fn assistant_blocks(
    origin: &Origin,
    names: &Names,
    message: &Message,
) -> Result<Vec<Value>, CpuError> {
    let thought = origin
        .open(message)
        .and_then(|layout| replayed(names, message, &layout));
    if let Some(blocks) = thought {
        return Ok(blocks);
    }
    let mut blocks = blocks_of(message)?;
    blocks.extend(
        message
            .tool_calls
            .iter()
            .map(|call| call_block(names, call)),
    );
    Ok(blocks)
}

fn result_block(message: &Message) -> Result<Value, CpuError> {
    let id = message
        .tool_call_id
        .as_deref()
        .ok_or_else(|| permanent("a tool answer names no call"))?;
    Ok(json!({ "type": "tool_result", "tool_use_id": id, "content": blocks_of(message)? }))
}

fn mark(blocks: &mut [Value]) {
    if let Some(last) = blocks.last_mut().filter(|block| !is_thinking(block)) {
        last["cache_control"] = json!({ "type": "ephemeral" });
    }
}

#[derive(Default)]
struct Conversation {
    system: Vec<Value>,
    turns: Vec<(&'static str, Vec<Value>)>,
}

impl Conversation {
    fn add(&mut self, role: &'static str, blocks: Vec<Value>) {
        if blocks.is_empty() {
            return;
        }
        match self.turns.last_mut().filter(|(last, _)| *last == role) {
            Some((_, said)) => said.extend(blocks),
            None => self.turns.push((role, blocks)),
        }
    }

    fn messages(self) -> Vec<Value> {
        self.turns
            .into_iter()
            .map(|(role, mut blocks)| {
                blocks.sort_by_key(|block| role == "user" && block["type"] != "tool_result");
                json!({ "role": role, "content": blocks })
            })
            .collect()
    }
}

fn is_thinking(block: &Value) -> bool {
    matches!(
        block["type"].as_str(),
        Some("thinking" | "redacted_thinking")
    )
}

fn is_thought(message: &Value) -> bool {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .any(is_thinking)
}

pub fn request_body(origin: &Origin, request: &CpuRequest) -> Result<Value, CpuError> {
    let names = Names::of(&request.tools, LONGEST_NAME);
    let mut conversation = Conversation::default();
    let spare = request.cache_hints.len().saturating_sub(MOST_MARKS);
    let hints = &request.cache_hints[spare..];
    for (index, message) in request.messages.iter().enumerate() {
        let mut blocks = match message.role {
            Role::System | Role::User => blocks_of(message)?,
            Role::Assistant => assistant_blocks(origin, &names, message)?,
            Role::Tool => vec![result_block(message)?],
        };
        if hints.iter().any(|hint| hint.message_index == index) {
            mark(&mut blocks);
        }
        match message.role {
            Role::System if conversation.turns.is_empty() => conversation.system.extend(blocks),
            Role::Assistant => conversation.add("assistant", blocks),
            Role::System | Role::User | Role::Tool => conversation.add("user", blocks),
        }
    }
    let mut body = Map::new();
    body.insert("model".to_owned(), json!(origin.model));
    body.insert(
        "max_tokens".to_owned(),
        json!(request.max_tokens.unwrap_or(LONGEST_ANSWER)),
    );
    body.insert("stream".to_owned(), json!(true));
    if !conversation.system.is_empty() {
        let system = std::mem::take(&mut conversation.system);
        body.insert("system".to_owned(), Value::Array(system));
    }
    let messages = conversation.messages();
    if messages.iter().any(is_thought) {
        body.insert(
            "thinking".to_owned(),
            json!({
                "type": "adaptive",
                "block_binding": { "prefix_mismatch_behavior": "drop_block" }
            }),
        );
    }
    body.insert("messages".to_owned(), Value::Array(messages));
    if !request.tools.is_empty() {
        let tools = request.tools.iter().map(|tool| {
            json!({
                "name": names.theirs(&tool.name),
                "description": tool.description,
                "input_schema": tool.parameters
            })
        });
        body.insert("tools".to_owned(), tools.collect());
    }
    if let Some(temperature) = request.temperature {
        body.insert("temperature".to_owned(), json!(temperature));
    }
    if let Some(output) = &request.output {
        body.insert(
            "output_config".to_owned(),
            json!({ "format": { "type": "json_schema", "schema": output.schema } }),
        );
    }
    Ok(Value::Object(body))
}
