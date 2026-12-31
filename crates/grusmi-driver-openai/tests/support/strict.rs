use std::collections::BTreeSet;

use serde_json::{Value, json};
use wiremock::{Request, Respond, ResponseTemplate};

const KNOWN: [&str; 13] = [
    "model",
    "messages",
    "tools",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "seed",
    "top_p",
    "stop",
    "response_format",
    "stream",
    "stream_options",
    "reasoning_effort",
];

pub struct Strict;

#[derive(Debug)]
struct Refused {
    param: String,
    code: Option<&'static str>,
    message: String,
}

fn refused(param: &str, code: Option<&'static str>, message: impl Into<String>) -> Refused {
    Refused {
        param: param.to_owned(),
        code,
        message: message.into(),
    }
}

fn check_name(param: &str, name: &Value) -> Result<(), Refused> {
    let name = name.as_str().unwrap_or_default();
    let allowed = |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '_' | '-');
    if name.is_empty() || !name.chars().all(allowed) {
        let message = format!(
            "Invalid '{param}': string does not match pattern. Expected a string that matches \
             the pattern '^[a-zA-Z0-9_-]+$'."
        );
        return Err(refused(param, Some("invalid_value"), message));
    }
    Ok(())
}

fn text_only(content: &Value) -> bool {
    content
        .as_array()
        .is_none_or(|parts| parts.iter().all(|part| part["type"] == "text"))
}

fn check_history(messages: &[Value]) -> Result<(), Refused> {
    let unordered = |reason: &str| refused("messages", None, reason);
    let mut waiting = BTreeSet::new();
    for (index, message) in messages.iter().enumerate() {
        if message["role"] == "tool" {
            if !text_only(&message["content"]) {
                return Err(unordered("a tool message only takes text"));
            }
            let id = message["tool_call_id"].as_str().unwrap_or_default();
            if !waiting.remove(id) {
                return Err(unordered("a tool message does not answer a tool call"));
            }
            continue;
        }
        if !waiting.is_empty() {
            return Err(unordered("tool calls were left without an answer"));
        }
        let calls = message["tool_calls"].as_array().into_iter().flatten();
        for (position, call) in calls.enumerate() {
            let param = format!("messages[{index}].tool_calls[{position}].function.name");
            check_name(&param, &call["function"]["name"])?;
            waiting.insert(call["id"].as_str().unwrap_or_default().to_owned());
        }
    }
    if waiting.is_empty() {
        Ok(())
    } else {
        Err(unordered("tool calls were left without an answer"))
    }
}

fn check_schema(name: &str, context: &str, schema: &Value) -> Result<(), Refused> {
    let invalid = |reason: &str| {
        let message = format!(
            "Invalid schema for response_format '{name}': In context=({context}), {reason}"
        );
        refused("response_format", None, message)
    };
    for word in ["allOf", "not", "oneOf", "if", "dependentRequired"] {
        if schema.get(word).is_some() {
            return Err(invalid(&format!("'{word}' is not permitted.")));
        }
    }
    let mut inner: Vec<&Value> = Vec::new();
    if schema["type"] == "object" || schema.get("properties").is_some() {
        if schema["additionalProperties"] != false {
            return Err(invalid(
                "'additionalProperties' is required to be supplied and to be false.",
            ));
        }
        let required = schema["required"].as_array();
        let properties = schema["properties"].as_object().into_iter().flatten();
        for (key, property) in properties {
            if !required.is_some_and(|required| required.contains(&json!(key))) {
                return Err(invalid(&format!("'required' is missing '{key}'.")));
            }
            inner.push(property);
        }
    }
    inner.extend(schema.get("items"));
    inner.extend(schema["anyOf"].as_array().into_iter().flatten());
    inner
        .into_iter()
        .try_for_each(|schema| check_schema(name, context, schema))
}

fn check_parameters(body: &serde_json::Map<String, Value>) -> Result<(), Refused> {
    if let Some(unknown) = body.keys().find(|key| !KNOWN.contains(&key.as_str())) {
        let message = format!("Unknown parameter: '{unknown}'.");
        return Err(refused(unknown, Some("unknown_parameter"), message));
    }
    if body.contains_key("max_tokens") {
        return Err(refused(
            "max_tokens",
            Some("unsupported_parameter"),
            "Unsupported parameter: 'max_tokens' is not supported with this model. Use \
             'max_completion_tokens' instead.",
        ));
    }
    let reasons = body
        .get("reasoning_effort")
        .is_none_or(|effort| effort != "none");
    let temperature = body.get("temperature").and_then(Value::as_f64);
    if let Some(temperature) = temperature.filter(|given| reasons && (given - 1.0).abs() > 0.0) {
        let message = format!(
            "Unsupported value: 'temperature' does not support {temperature} with this model. \
             Only the default (1) value is supported."
        );
        return Err(refused("temperature", Some("unsupported_value"), message));
    }
    if body.contains_key("stop") {
        return Err(refused(
            "stop",
            Some("unsupported_parameter"),
            "Unsupported parameter: 'stop' is not supported with this model.",
        ));
    }
    Ok(())
}

fn check_effort(body: &Value) -> Result<(), Refused> {
    let model = body["model"].as_str().unwrap_or_default();
    let effort = body["reasoning_effort"].as_str();
    if model == "gpt-6-astra" && effort == Some("none") {
        return Err(refused(
            "reasoning_effort",
            Some("unsupported_value"),
            "Unsupported value: 'reasoning_effort' does not support 'none' with this model.",
        ));
    }
    if body.get("tools").is_some() && effort != Some("none") {
        let origin = if effort.is_some() {
            "requested"
        } else {
            "default"
        };
        let message = format!(
            "On this model, function tools conflict with the {origin} 'reasoning_effort' in Chat \
             Completions. To disable reasoning in Chat, set 'reasoning_effort' to 'none'. For \
             reasoning across tool turns, check whether /v1/responses supports your model and \
             settings."
        );
        return Err(refused("reasoning_effort", None, message));
    }
    Ok(())
}

fn check(body: &Value) -> Result<(), Refused> {
    check_parameters(body.as_object().expect("a JSON object"))?;
    let tools = body["tools"].as_array().into_iter().flatten();
    for (position, tool) in tools.enumerate() {
        let param = format!("tools[{position}].function.name");
        check_name(&param, &tool["function"]["name"])?;
        if tool["function"]["parameters"]["type"] != "object" {
            return Err(refused("tools", None, "the parameters must be an object"));
        }
    }
    check_effort(body)?;
    check_history(body["messages"].as_array().map_or(&[], Vec::as_slice))?;
    if let Some(format) = body.get("response_format") {
        let name = &format["json_schema"]["name"];
        check_name("response_format.json_schema.name", name)?;
        let name = name.as_str().unwrap_or_default();
        check_schema(name, "", &format["json_schema"]["schema"])?;
    }
    Ok(())
}

fn answer(body: &Value) -> Value {
    let message = match body["tools"][0]["function"]["name"].as_str() {
        Some(name) => json!({ "tool_calls": [{
            "id": "call_new", "type": "function",
            "function": { "name": name, "arguments": "{}" }
        }] }),
        None => json!({ "content": "done" }),
    };
    json!({
        "choices": [{ "finish_reason": "stop", "message": message }],
        "usage": {
            "prompt_tokens": 20,
            "completion_tokens": 9,
            "prompt_tokens_details": { "cached_tokens": 4, "cache_write_tokens": 6 },
            "completion_tokens_details": { "reasoning_tokens": 5 }
        }
    })
}

impl Respond for Strict {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = request.body_json().expect("a JSON body");
        match check(&body) {
            Ok(()) => ResponseTemplate::new(200).set_body_json(answer(&body)),
            Err(refused) => ResponseTemplate::new(400).set_body_json(json!({
                "error": {
                    "message": refused.message,
                    "type": "invalid_request_error",
                    "param": refused.param,
                    "code": refused.code
                }
            })),
        }
    }
}
