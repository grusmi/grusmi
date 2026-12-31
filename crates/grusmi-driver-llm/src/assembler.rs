use std::collections::BTreeMap;
use std::marker::PhantomData;

use grusmi_abi::{CpuError, Finish, ToolCall, Usage};
use grusmi_driver::redact::Redactor;
use grusmi_hal::{CALLS_LIMIT, CoreEvent, DriverError, too_large, within_arguments};
use serde_json::{Map, Value, json};

use crate::completions::Dialect;
use crate::echo::Origin;
use crate::names::Names;
use crate::wire::{classify_status, finish_of, parse_tool_call, usage_of};
use crate::{Answer, permanent_driver};

#[derive(Debug, Default)]
struct PartialCall {
    id: String,
    name: Option<String>,
    arguments: String,
    whole: bool,
    kept: Option<Value>,
}

fn text_of(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

fn field<'p>(piece: &'p Value, name: &str) -> Option<&'p Value> {
    piece
        .get("function")
        .and_then(|function| function.get(name))
}

impl PartialCall {
    fn held(&self) -> usize {
        self.id.len()
            + self.name.as_ref().map_or(0, String::len)
            + self.arguments.len()
            + self.kept.as_ref().map_or(0, |kept| kept.to_string().len())
    }

    fn is_complete(&self) -> bool {
        self.whole || serde_json::from_str::<Map<String, Value>>(&self.arguments).is_ok()
    }

    fn admits(&self, piece: &Value) -> bool {
        let (id, name) = (text_of(piece.get("id")), text_of(field(piece, "name")));
        if !id.is_empty() && !self.id.is_empty() {
            return id == self.id;
        }
        let renamed = |known: &String| known != name || self.is_complete();
        if !name.is_empty() && self.name.as_ref().is_some_and(renamed) {
            return false;
        }
        match field(piece, "arguments") {
            Some(Value::String(more)) => !self.whole || more.is_empty(),
            Some(whole @ Value::Object(_)) => {
                let text = whole.to_string();
                self.arguments.is_empty() || self.arguments == text
            }
            _ => true,
        }
    }

    fn join<D: Dialect>(&mut self, piece: &Value) {
        if let Some(kept) = D::kept_from(piece) {
            self.kept = Some(kept);
        }
        if self.id.is_empty() {
            text_of(piece.get("id")).clone_into(&mut self.id);
        }
        let name = text_of(field(piece, "name"));
        if self.name.is_none() && !name.is_empty() {
            self.name = Some(name.to_owned());
        }
        match field(piece, "arguments") {
            Some(Value::String(more)) => self.arguments.push_str(more),
            Some(whole @ Value::Object(_)) => {
                self.arguments = whole.to_string();
                self.whole = true;
            }
            _ => {}
        }
    }
}

type Slot = (u64, usize);

pub struct Assembler<D> {
    origin: Origin,
    names: Names,
    dialect: PhantomData<D>,
    redactor: Redactor,
    calls: BTreeMap<Slot, PartialCall>,
    usage: Usage,
    reason: Option<String>,
    done: bool,
}

fn status_named(name: &str) -> Option<u16> {
    Some(match name {
        "invalid_request_error" => 400,
        "authentication_error" | "invalid_api_key" => 401,
        "billing_error"
        | "insufficient_quota"
        | "credit_balance_exhausted"
        | "organization_spend_limit_exceeded"
        | "project_spend_limit_exceeded"
        | "api_key_spend_limit_exceeded"
        | "organization_usage_limit_exceeded" => 402,
        "permission_error" => 403,
        "not_found_error" | "model_not_found" => 404,
        "context_length_exceeded" => 413,
        _ => return None,
    })
}

pub(crate) fn reported_error(body: &Value, redactor: &Redactor) -> Option<DriverError> {
    let error = body.get("error").filter(|error| !error.is_null())?;
    let numbered = error.get("code").and_then(|code| match code {
        Value::String(text) => text.parse().ok(),
        code => code.as_u64().and_then(|code| u16::try_from(code).ok()),
    });
    let named = || {
        ["code", "type"]
            .iter()
            .filter_map(|field| error.get(field)?.as_str())
            .find_map(status_named)
    };
    let status = numbered.or_else(named);
    let text = error
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| error.to_string(), str::to_owned);
    let error = status.map_or(CpuError::Transient { retry_after: None }, |status| {
        classify_status(status, None, &text, redactor)
    });
    Some(error.into())
}

fn counts_tokens(chunk: &Value) -> bool {
    ["prompt_tokens", "completion_tokens"]
        .iter()
        .any(|count| chunk["usage"][count].is_u64())
}

fn shows_progress(chunk: &Value) -> bool {
    chunk
        .pointer("/choices/0/delta")
        .and_then(Value::as_object)
        .is_some_and(|delta| !delta.is_empty())
}

impl<D: Dialect> Assembler<D> {
    pub fn new(origin: Origin, redactor: Redactor) -> Assembler<D> {
        Assembler {
            origin,
            names: Names::verbatim(),
            dialect: PhantomData,
            redactor,
            calls: BTreeMap::new(),
            usage: Usage::default(),
            reason: None,
            done: false,
        }
    }

    pub fn naming(mut self, names: Names) -> Assembler<D> {
        self.names = names;
        self
    }

    fn within_limits(&self) -> Result<(), DriverError> {
        if self.calls.len() > CALLS_LIMIT {
            return Err(too_large(&format!("more than {CALLS_LIMIT} tool calls")));
        }
        within_arguments(self.calls.values().map(PartialCall::held).sum())
    }

    fn slot_of(&self, piece: &Value) -> Slot {
        let index = piece.get("index").and_then(Value::as_u64);
        let id = text_of(piece.get("id"));
        let near = |slot: &Slot| index.is_none_or(|index| slot.0 == index);
        let mut known = self.calls.iter().filter(|(slot, _)| near(slot));
        let named = known.clone().find(|(_, call)| call.id == id);
        if let Some((slot, _)) = named.filter(|_| !id.is_empty()) {
            return *slot;
        }
        match known.next_back() {
            None => (index.unwrap_or(0), 0),
            Some((slot, call)) if call.admits(piece) => *slot,
            Some((slot, _)) => (slot.0, slot.1 + 1),
        }
    }
}

impl<D: Dialect> Answer for Assembler<D> {
    fn apply(&mut self, chunk: &Value) -> Result<Vec<CoreEvent>, DriverError> {
        if let Some(error) = reported_error(chunk, &self.redactor) {
            return Err(error);
        }
        if counts_tokens(chunk) {
            self.usage = usage_of(chunk);
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return Ok(Vec::new());
        };
        let reason = text_of(choice.get("finish_reason"));
        if !reason.is_empty() {
            self.reason = Some(reason.to_owned());
        }
        let delta = choice.get("delta").or_else(|| choice.get("message"));
        let pieces = delta.and_then(|delta| delta.get("tool_calls"));
        for piece in pieces.and_then(Value::as_array).into_iter().flatten() {
            let slot = self.slot_of(piece);
            self.calls.entry(slot).or_default().join::<D>(piece);
            self.within_limits()?;
        }
        let text = ["content", "refusal"]
            .iter()
            .filter_map(|field| delta?.get(field)?.as_str())
            .find(|text| !text.is_empty());
        Ok(text
            .map(|text| CoreEvent::Text(text.to_owned()))
            .into_iter()
            .collect())
    }

    fn apply_whole(&mut self, body: &Value) -> Result<Vec<CoreEvent>, DriverError> {
        if let Some(error) = reported_error(body, &self.redactor) {
            return Err(error);
        }
        if body.pointer("/choices/0/message").is_none() {
            return Err(permanent_driver("the response has no message"));
        }
        self.done = true;
        self.apply(body)
    }

    fn shows_progress(chunk: &Value) -> bool {
        shows_progress(chunk)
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
        let finish = finish_of(self.reason.as_deref());
        let is_whole = |call: &PartialCall| call.name.is_some() || finish != Finish::Length;
        let mut events = Vec::new();
        let mut kept = Map::new();
        for (index, call) in self.calls.into_values().filter(is_whole).enumerate() {
            let whole = json!({
                "id": call.id,
                "function": { "name": call.name, "arguments": call.arguments }
            });
            let parsed = parse_tool_call(index, &whole)?;
            if let Some(data) = call.kept {
                kept.insert(parsed.id.clone(), data);
            }
            events.push(CoreEvent::ToolCall(ToolCall {
                name: self.names.ours(&parsed.name),
                ..parsed
            }));
        }
        if !kept.is_empty() {
            events.push(CoreEvent::Echo(self.origin.seal(&Value::Object(kept))));
        }
        events.push(CoreEvent::Usage(self.usage));
        events.push(CoreEvent::Finish(finish));
        Ok(events)
    }
}
