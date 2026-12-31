use std::collections::BTreeMap;

use grusmi_abi::{CpuError, Finish, ToolCall, Usage};
use grusmi_driver::redact::Redactor;
use grusmi_driver_llm::echo::Origin;
use grusmi_driver_llm::names::Names;
use grusmi_driver_llm::wire::{classify_status, parse_arguments};
use grusmi_driver_llm::{Answer, permanent_driver};
use grusmi_hal::{ARGUMENTS_LIMIT, CALLS_LIMIT, CoreEvent, DriverError, ECHO_LIMIT, too_large};
use serde_json::{Value, json};

enum Block {
    Text(usize),
    Call {
        id: String,
        name: String,
        input: Value,
        typed: String,
    },
    Kept(Value),
}

impl Block {
    fn held(&self) -> usize {
        match self {
            Block::Text(_) => 0,
            Block::Call {
                id,
                name,
                input,
                typed,
            } => id.len() + name.len() + input.to_string().len() + typed.len(),
            Block::Kept(kept) => kept.to_string().len(),
        }
    }
}

pub struct Reply {
    origin: Origin,
    names: Names,
    redactor: Redactor,
    blocks: BTreeMap<u64, Block>,
    held: usize,
    usage: Usage,
    reason: Option<String>,
    declined: Option<String>,
    done: bool,
}

fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn status_of(kind: &str) -> u16 {
    match kind {
        "invalid_request_error" => 400,
        "authentication_error" => 401,
        "billing_error" => 402,
        "permission_error" => 403,
        "not_found_error" => 404,
        "request_too_large" => 413,
        "rate_limit_error" => 429,
        "timeout_error" => 504,
        "overloaded_error" => 529,
        _ => 500,
    }
}

fn finish_of(reason: Option<&str>) -> Finish {
    match reason {
        Some("end_turn" | "stop_sequence") => Finish::Stop,
        Some("tool_use") => Finish::ToolCalls,
        Some("max_tokens") => Finish::Length,
        _ => Finish::Other,
    }
}

fn block_of(start: &Value) -> Block {
    match text_of(&start["type"]) {
        "text" => Block::Text(0),
        "tool_use" => Block::Call {
            id: text_of(&start["id"]).to_owned(),
            name: text_of(&start["name"]).to_owned(),
            input: start["input"].clone(),
            typed: String::new(),
        },
        _ => Block::Kept(start.clone()),
    }
}

fn append(kept: &mut Value, field: &str, more: &str) {
    let joined = format!("{}{more}", text_of(&kept[field]));
    kept[field] = json!(joined);
}

fn told(text: &str) -> Option<CoreEvent> {
    (!text.is_empty()).then(|| CoreEvent::Text(text.to_owned()))
}

impl Reply {
    pub fn new(origin: Origin, names: Names, redactor: Redactor) -> Reply {
        Reply {
            origin,
            names,
            redactor,
            blocks: BTreeMap::new(),
            held: 0,
            usage: Usage::default(),
            reason: None,
            declined: None,
            done: false,
        }
    }

    fn reported(&self, body: &Value) -> Option<DriverError> {
        let error = body.get("error").filter(|error| !error.is_null())?;
        let status = status_of(text_of(&error["type"]));
        let failure: CpuError =
            classify_status(status, None, text_of(&error["message"]), &self.redactor);
        Some(failure.into())
    }

    fn count(&mut self, usage: &Value) {
        let count = |field: &str| usage[field].as_u64();
        if let Some(fresh) = count("input_tokens") {
            let read = count("cache_read_input_tokens");
            let written = count("cache_creation_input_tokens");
            self.usage.input = fresh
                .saturating_add(written.unwrap_or(0))
                .saturating_add(read.unwrap_or(0));
            self.usage.cached_input = read;
            self.usage.cache_written = written;
        }
        if let Some(output) = count("output_tokens") {
            self.usage.output = output;
        }
    }

    fn ending(&mut self, delta: &Value) {
        if let Some(reason) = delta["stop_reason"].as_str() {
            self.reason = Some(reason.to_owned());
            if reason == "refusal" {
                let category = delta["stop_details"]["category"].as_str();
                self.declined = Some(category.unwrap_or("no category given").to_owned());
            }
        }
    }

    fn start(&mut self, index: u64, start: &Value) -> Result<Option<CoreEvent>, DriverError> {
        let mut block = block_of(start);
        let mut event = None;
        if let Block::Text(length) = &mut block {
            let text = text_of(&start["text"]);
            *length = text.len();
            event = told(text);
        }
        self.held += block.held();
        self.blocks.insert(index, block);
        self.within_limits()?;
        Ok(event)
    }

    fn extend(&mut self, index: u64, delta: &Value) -> Result<Option<CoreEvent>, DriverError> {
        let block = self
            .blocks
            .get_mut(&index)
            .ok_or_else(|| permanent_driver("the answer continues a block it never started"))?;
        let mut event = None;
        let more = match (block, text_of(&delta["type"])) {
            (Block::Text(length), "text_delta") => {
                let text = text_of(&delta["text"]);
                *length += text.len();
                event = told(text);
                0
            }
            (Block::Call { typed, .. }, "input_json_delta") => {
                let piece = text_of(&delta["partial_json"]);
                typed.push_str(piece);
                piece.len()
            }
            (Block::Kept(kept), "thinking_delta") => {
                let piece = text_of(&delta["thinking"]);
                append(kept, "thinking", piece);
                piece.len()
            }
            (Block::Kept(kept), "signature_delta") => {
                let piece = text_of(&delta["signature"]);
                append(kept, "signature", piece);
                piece.len()
            }
            _ => 0,
        };
        self.held += more;
        self.within_limits()?;
        Ok(event)
    }

    fn within_limits(&self) -> Result<(), DriverError> {
        if self.blocks.len() > CALLS_LIMIT {
            return Err(too_large(&format!("more than {CALLS_LIMIT} blocks")));
        }
        if self.held > ARGUMENTS_LIMIT {
            return Err(too_large(&format!(
                "more than {ARGUMENTS_LIMIT} bytes outside its text"
            )));
        }
        Ok(())
    }

    fn call(&self, id: &str, name: &str, input: &Value, typed: &str) -> ToolCall {
        let arguments = if typed.is_empty() {
            input.clone()
        } else {
            parse_arguments(typed)
        };
        ToolCall {
            id: id.to_owned(),
            name: self.names.ours(name),
            arguments,
        }
    }
}

impl Answer for Reply {
    fn apply(&mut self, chunk: &Value) -> Result<Vec<CoreEvent>, DriverError> {
        let index = chunk["index"].as_u64().unwrap_or(0);
        let event = match text_of(&chunk["type"]) {
            "error" => {
                let unknown = || DriverError::Transient { retry_after: None };
                return Err(self.reported(chunk).unwrap_or_else(unknown));
            }
            "message_start" => {
                self.count(&chunk["message"]["usage"]);
                None
            }
            "content_block_start" => self.start(index, &chunk["content_block"])?,
            "content_block_delta" => self.extend(index, &chunk["delta"])?,
            "message_delta" => {
                self.count(&chunk["usage"]);
                self.ending(&chunk["delta"]);
                None
            }
            "message_stop" => {
                self.done = true;
                None
            }
            _ => None,
        };
        Ok(event.into_iter().collect())
    }

    fn apply_whole(&mut self, body: &Value) -> Result<Vec<CoreEvent>, DriverError> {
        if let Some(error) = self.reported(body) {
            return Err(error);
        }
        let blocks = body["content"]
            .as_array()
            .ok_or_else(|| permanent_driver("the response has no content"))?;
        let mut events = Vec::new();
        for (index, block) in (0u64..).zip(blocks) {
            events.extend(self.start(index, block)?);
        }
        self.count(&body["usage"]);
        self.ending(body);
        self.done = true;
        Ok(events)
    }

    fn shows_progress(chunk: &Value) -> bool {
        chunk["type"].is_string()
    }

    fn done(&mut self) {
        self.done = true;
    }

    fn is_done(&self) -> bool {
        self.done
    }

    fn is_finished(&self) -> bool {
        self.done || self.reason.is_some()
    }

    fn finish(self) -> Result<Vec<CoreEvent>, DriverError> {
        if !self.is_finished() {
            return Err(DriverError::Transient { retry_after: None });
        }
        if let Some(category) = &self.declined {
            return Err(permanent_driver(format!(
                "the model declined to answer ({category})"
            )));
        }
        let mut events = Vec::new();
        let mut layout = Vec::new();
        let mut has_thought = false;
        for block in self.blocks.values() {
            match block {
                Block::Text(length) if *length > 0 => {
                    layout.push(json!({ "type": "text", "bytes": length }));
                }
                Block::Text(_) => {}
                Block::Call {
                    id,
                    name,
                    input,
                    typed,
                } => {
                    layout.push(json!({ "type": "tool_use" }));
                    events.push(CoreEvent::ToolCall(self.call(id, name, input, typed)));
                }
                Block::Kept(kept) => {
                    has_thought = true;
                    layout.push(kept.clone());
                }
            }
        }
        if has_thought {
            let echo = self.origin.seal(&Value::Array(layout));
            if echo.len() <= ECHO_LIMIT {
                events.push(CoreEvent::Echo(echo));
            }
        }
        events.push(CoreEvent::Usage(self.usage));
        events.push(CoreEvent::Finish(finish_of(self.reason.as_deref())));
        Ok(events)
    }
}
