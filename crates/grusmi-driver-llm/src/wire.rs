use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use grusmi_abi::{
    CpuError, CpuRequest, Dur, Finish, Message, MessageImage, MessagePart, Role, ToolCall, Usage,
};
use grusmi_driver::redact::Redactor;
use serde_json::{Map, Value, json};

use crate::completions::Dialect;
use crate::echo::Origin;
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

pub fn classify_status(
    status: u16,
    retry_after: Option<&str>,
    body: &str,
    redactor: &Redactor,
) -> CpuError {
    match status {
        408 | 429 | 500..=599 => CpuError::Transient {
            retry_after: retry_after
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(|seconds| Dur::from_secs(seconds).min(LONGEST_WAIT)),
        },
        _ => {
            let snippet = redactor.snippet(body, BODY_SNIPPET);
            let reason = format!("http {status}: {snippet}");
            if status == 413 || (status == 400 && blames_the_size(body)) {
                CpuError::PromptTooLong { reason }
            } else {
                CpuError::Permanent { reason }
            }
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

fn call_json(call: &ToolCall) -> Map<String, Value> {
    Map::from_iter([
        ("id".to_owned(), json!(call.id)),
        ("type".to_owned(), json!("function")),
        (
            "function".to_owned(),
            json!({ "name": call.name, "arguments": call.arguments.to_string() }),
        ),
    ])
}

fn calls_json<D: Dialect>(origin: &Origin, message: &Message) -> Value {
    let data = origin.open(message).unwrap_or_default();
    let kept: Vec<Option<Value>> = message
        .tool_calls
        .iter()
        .map(|call| data.get(&call.id).cloned())
        .collect();
    let mut calls: Vec<_> = message.tool_calls.iter().map(call_json).collect();
    D::give_back(&mut calls, &kept);
    calls.into_iter().map(Value::Object).collect()
}

fn message_json<D: Dialect>(origin: &Origin, message: &Message) -> Result<Value, CpuError> {
    let mut object = Map::new();
    object.insert("role".to_owned(), json!(role_name(message.role)));
    object.insert("content".to_owned(), content_json(message)?);
    if !message.tool_calls.is_empty() {
        object.insert("tool_calls".to_owned(), calls_json::<D>(origin, message));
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
    let mut body = Map::new();
    body.insert("model".to_owned(), json!(origin.model));
    body.insert(
        "messages".to_owned(),
        request
            .messages
            .iter()
            .map(|message| message_json::<D>(origin, message))
            .collect::<Result<_, _>>()?,
    );
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": { "name": tool.name, "description": tool.description, "parameters": tool.parameters }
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
    let cached = usage
        .and_then(|usage| usage.get("prompt_tokens_details"))
        .and_then(|details| details.get("cached_tokens"))
        .and_then(Value::as_u64);
    Usage {
        input: count("prompt_tokens"),
        output: count("completion_tokens"),
        cached_input: cached,
        cache_written: None,
    }
}
