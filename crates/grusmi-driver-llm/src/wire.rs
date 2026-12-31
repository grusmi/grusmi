use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use grusmi_abi::{
    CpuError, CpuRequest, Dur, Finish, Message, MessageImage, MessagePart, Role, ToolCall, Usage,
};
use grusmi_driver::redact::Redactor;
use serde_json::{Map, Value, json};

use crate::completions::Dialect;
use crate::echo::Origin;
use crate::names::Names;
use crate::permanent;

const BODY_SNIPPET: usize = 200;
const LONGEST_WAIT: Dur = Dur::from_hours(1);
const SIZE_WORDS: [&str; 6] = [
    "context size",
    "context length",
    "context_length",
    "context window",
    "prompt is too long",
    "maximum number of tokens allowed",
];

fn blames_the_size(body: &str) -> bool {
    let body = body.to_lowercase();
    SIZE_WORDS.iter().any(|words| body.contains(words))
}

const BILLING_CODES: [&str; 6] = [
    "insufficient_quota",
    "credit_balance_exhausted",
    "organization_spend_limit_exceeded",
    "project_spend_limit_exceeded",
    "api_key_spend_limit_exceeded",
    "organization_usage_limit_exceeded",
];
const BILLING_ADVICE: &str = "check the billing and the limits of the account of the key";
const KEY_REFUSED: &str = "the server refused the API key; check the secret that the node names";
const MODEL_ADVICE: &str =
    "check the `model` setting of the node and that the key can use that model";
const REASONING_ADVICE: &str = "this model cannot call tools through Chat Completions; \
                                choose another `model` for the node";
const FIELD_ADVICE: &str = "set the setting `max_tokens_field` of the node to the other field";
const WAIT_WORDS: &str = "try again in ";

struct Said {
    code: String,
    kind: String,
    param: String,
    message: String,
}

fn said(body: &str) -> Said {
    let body: Value = serde_json::from_str(body).unwrap_or_default();
    let error = &body["error"];
    let text = |name: &str| error[name].as_str().unwrap_or_default().to_owned();
    Said {
        code: text("code"),
        kind: text("type"),
        param: text("param"),
        message: text("message"),
    }
}

impl Said {
    fn is_about_billing(&self) -> bool {
        BILLING_CODES
            .iter()
            .any(|code| self.code == *code || self.kind == *code)
    }

    fn advice(&self, status: u16) -> Option<&'static str> {
        match (status, self.param.as_str()) {
            (404, _) if self.code == "model_not_found" => Some(MODEL_ADVICE),
            (400, "reasoning_effort") => Some(REASONING_ADVICE),
            (400, "max_tokens" | "max_completion_tokens")
                if self.code == "unsupported_parameter" =>
            {
                Some(FIELD_ADVICE)
            }
            (429, _) if self.is_about_billing() => Some(BILLING_ADVICE),
            _ => None,
        }
    }

    fn wait(&self) -> Option<Dur> {
        let (_, after) = self.message.split_once(WAIT_WORDS)?;
        let mut rest = after
            .split(char::is_whitespace)
            .next()?
            .trim_end_matches('.');
        let mut millis = 0.0;
        while !rest.is_empty() {
            let digits = rest.find(|letter: char| !letter.is_ascii_digit() && letter != '.')?;
            let (number, tail) = rest.split_at(digits);
            let unit_end = tail
                .find(|letter: char| letter.is_ascii_digit())
                .unwrap_or(tail.len());
            let (unit, tail) = tail.split_at(unit_end);
            let scale = match unit {
                "ms" => 1.0,
                "s" => 1_000.0,
                "m" => 60_000.0,
                "h" => 3_600_000.0,
                _ => return None,
            };
            millis += number.parse::<f64>().ok()? * scale;
            rest = tail;
        }
        let waited = Duration::try_from_secs_f64(millis.round() / 1_000.0).ok()?;
        u64::try_from(waited.as_millis()).ok().map(Dur::from_millis)
    }
}

pub fn classify_status(
    status: u16,
    retry_after: Option<&str>,
    body: &str,
    redactor: &Redactor,
) -> CpuError {
    let said = said(body);
    let is_billing = status == 429 && said.is_about_billing();
    match status {
        408 | 429 | 500..=599 if !is_billing => CpuError::Transient {
            retry_after: retry_after
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(Dur::from_secs)
                .or_else(|| said.wait())
                .map(|wait| wait.min(LONGEST_WAIT)),
        },
        401 if said.code == "invalid_api_key" => CpuError::Permanent {
            reason: format!("http {status}: {KEY_REFUSED}"),
        },
        _ => {
            let snippet = redactor.snippet(body, BODY_SNIPPET);
            let mut reason = format!("http {status}: {snippet}");
            if status == 413 || (status == 400 && blames_the_size(body)) {
                return CpuError::PromptTooLong { reason };
            }
            if let Some(advice) = said.advice(status) {
                reason = format!("http {status}: {advice}: {snippet}");
            }
            CpuError::Permanent { reason }
        }
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

pub fn data_url(shown: &MessageImage) -> String {
    format!(
        "data:{};base64,{}",
        shown.image.format.media_type(),
        STANDARD.encode(&shown.content)
    )
}

fn part_json(part: MessagePart<'_>) -> Value {
    match part {
        MessagePart::Text(text) => json!({ "type": "text", "text": text }),
        MessagePart::Image(shown) => {
            json!({ "type": "image_url", "image_url": { "url": data_url(shown) } })
        }
    }
}

fn content_json(message: &Message) -> Result<Value, CpuError> {
    if !message.images.is_empty() {
        let parts = message.parts().map_err(permanent)?;
        return Ok(parts.into_iter().map(part_json).collect());
    }
    Ok(match &message.text {
        Some(text) => json!(text),
        None if message.tool_calls.is_empty() => json!(""),
        None => Value::Null,
    })
}

fn call_json(names: &Names, call: &ToolCall) -> Map<String, Value> {
    Map::from_iter([
        ("id".to_owned(), json!(call.id)),
        ("type".to_owned(), json!("function")),
        (
            "function".to_owned(),
            json!({ "name": names.theirs(&call.name), "arguments": call.arguments.to_string() }),
        ),
    ])
}

fn calls_json<D: Dialect>(origin: &Origin, names: &Names, message: &Message) -> Value {
    let data = origin.open(message).unwrap_or_default();
    let kept: Vec<Option<Value>> = message
        .tool_calls
        .iter()
        .map(|call| data.get(&call.id).cloned())
        .collect();
    let mut calls: Vec<_> = message
        .tool_calls
        .iter()
        .map(|call| call_json(names, call))
        .collect();
    D::give_back(&mut calls, &kept);
    calls.into_iter().map(Value::Object).collect()
}

fn message_json<D: Dialect>(
    origin: &Origin,
    names: &Names,
    message: &Message,
) -> Result<Value, CpuError> {
    let mut object = Map::new();
    object.insert("role".to_owned(), json!(role_name(message.role)));
    object.insert("content".to_owned(), content_json(message)?);
    if !message.tool_calls.is_empty() {
        object.insert(
            "tool_calls".to_owned(),
            calls_json::<D>(origin, names, message),
        );
    }
    if let Some(id) = &message.tool_call_id {
        object.insert("tool_call_id".to_owned(), json!(id));
    }
    Ok(Value::Object(object))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitField {
    MaxTokens,
    MaxCompletionTokens,
}

impl LimitField {
    pub const SETTING: &str = "max_tokens_field";

    pub fn named(chosen: &str) -> Result<LimitField, String> {
        let fields = [LimitField::MaxTokens, LimitField::MaxCompletionTokens];
        fields
            .into_iter()
            .find(|field| field.name() == chosen)
            .ok_or_else(|| {
                let [first, second] = fields.map(LimitField::name);
                format!(
                    "the setting `{}` must be {first} or {second}",
                    LimitField::SETTING
                )
            })
    }

    fn name(self) -> &'static str {
        match self {
            LimitField::MaxTokens => "max_tokens",
            LimitField::MaxCompletionTokens => "max_completion_tokens",
        }
    }
}

pub fn request_body<D: Dialect>(
    origin: &Origin,
    limit: LimitField,
    request: &CpuRequest,
) -> Result<Value, CpuError> {
    let names = D::names(&request.tools);
    let mut body = Map::new();
    body.insert("model".to_owned(), json!(origin.model));
    body.insert(
        "messages".to_owned(),
        request
            .messages
            .iter()
            .map(|message| message_json::<D>(origin, &names, message))
            .collect::<Result<_, _>>()?,
    );
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": { "name": names.theirs(&tool.name), "description": tool.description, "parameters": tool.parameters }
                })
            })
            .collect();
        body.insert("tools".to_owned(), Value::Array(tools));
    }
    if let Some(max_tokens) = request.max_tokens {
        body.insert(limit.name().to_owned(), json!(max_tokens));
    }
    if let Some(temperature) = request.temperature {
        body.insert("temperature".to_owned(), json!(temperature));
    }
    if let Some(seed) = request.seed {
        body.insert("seed".to_owned(), json!(seed));
    }
    if let Some(output) = &request.output {
        body.insert(
            "response_format".to_owned(),
            json!({
                "type": "json_schema",
                "json_schema": { "name": output.name, "schema": output.schema, "strict": true }
            }),
        );
    }
    body.insert("stream".to_owned(), json!(true));
    body.insert(
        "stream_options".to_owned(),
        json!({ "include_usage": true }),
    );
    Ok(Value::Object(body))
}

pub fn parse_arguments(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(raw).unwrap_or_else(|_| json!({ "_raw": raw }))
}

pub(crate) fn parse_tool_call(index: usize, call: &Value) -> Result<ToolCall, CpuError> {
    let function = call
        .get("function")
        .ok_or_else(|| permanent("tool call without a function"))?;
    let name = function
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| permanent("tool call without a name"))?;
    let arguments = match function.get("arguments") {
        Some(Value::String(raw)) => parse_arguments(raw),
        Some(Value::Null) | None => json!({}),
        Some(other) => other.clone(),
    };
    let id = call
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map_or_else(|| format!("call_{index}"), str::to_owned);
    Ok(ToolCall {
        id,
        name: name.to_owned(),
        arguments,
    })
}

pub(crate) fn finish_of(reason: Option<&str>) -> Finish {
    match reason {
        Some("stop") => Finish::Stop,
        Some("tool_calls") => Finish::ToolCalls,
        Some("length") => Finish::Length,
        _ => Finish::Other,
    }
}

pub(crate) fn usage_of(body: &Value) -> Usage {
    let usage = body.get("usage");
    let count = |field: &str| {
        usage
            .and_then(|usage| usage.get(field))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let detail = |field: &str| {
        usage
            .and_then(|usage| usage.get("prompt_tokens_details"))
            .and_then(|details| details.get(field))
            .and_then(Value::as_u64)
    };
    Usage {
        input: count("prompt_tokens"),
        output: count("completion_tokens"),
        cached_input: detail("cached_tokens"),
        cache_written: detail("cache_write_tokens"),
    }
}
