use grusmi_abi::{CpuRequest, Message, ToolCall};
use grusmi_driver_gemini::{GeminiDialect, Provider as Gemini};
use grusmi_driver_llm::completions::Dialect;
use grusmi_driver_llm::{Answer, Provider, Settings};
use grusmi_hal::CoreEvent;
use serde_json::{Value, json};

const MODEL: &str = "gemini-3.1-flash-lite";

fn gemini(model: &str) -> Gemini {
    Gemini::configure("https://example.com/openai", model, &Settings::new()).unwrap()
}

fn request(messages: Vec<Message>) -> CpuRequest {
    CpuRequest {
        messages,
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    }
}

fn signature(value: &str) -> Value {
    json!({ "google": { "thought_signature": value } })
}

fn answered() -> Message {
    let chunk = json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [
        { "id": "a", "type": "function", "extra_content": signature("sealed"), "function": { "name": "fs.read", "arguments": "{\"path\":\"x\"}" } },
        { "id": "b", "type": "function", "function": { "name": "fs.read", "arguments": "{\"path\":\"y\"}" } }
    ] }, "finish_reason": "stop" }] });
    let mut answer = gemini(MODEL).answer(&request(Vec::new()), &Default::default());
    let mut events = answer.apply(&chunk).unwrap();
    events.extend(answer.finish().unwrap());
    let mut calls: Vec<ToolCall> = Vec::new();
    let mut echo = None;
    for event in events {
        match event {
            CoreEvent::ToolCall(call) => calls.push(call),
            CoreEvent::Echo(sealed) => echo = Some(sealed),
            _ => {}
        }
    }
    assert_eq!(calls.len(), 2);
    Message::assistant(None, calls).echoing(echo)
}

fn calls_sent(model: &str, message: Message) -> Value {
    let body = gemini(model).request(&request(vec![message])).unwrap().body;
    body["messages"][0]["tool_calls"].clone()
}

#[test]
fn a_signature_returns_on_the_call_that_brought_it() {
    let calls = calls_sent(MODEL, answered());
    assert_eq!(calls[0]["extra_content"], signature("sealed"));
    assert_eq!(calls[1].get("extra_content"), None);
}

#[test]
fn calls_of_another_model_carry_the_documented_placeholder() {
    let expected = signature("skip_thought_signature_validator");
    for (model, message) in [
        ("gemini-4-neon", answered()),
        (MODEL, answered().echoing(None)),
    ] {
        let calls = calls_sent(model, message);
        assert_eq!(calls[0]["extra_content"], expected, "{model}");
        assert_eq!(calls[1].get("extra_content"), None);
    }
}

#[test]
fn the_package_is_named_after_the_provider() {
    assert_eq!(GeminiDialect::NAME, "gemini");
    assert_eq!(Gemini::manifest().driver, "gemini");
}

#[test]
fn gemini_reads_the_names_of_the_tools_as_they_are() {
    let calls = calls_sent(MODEL, answered());
    assert_eq!(calls[0]["function"]["name"], "fs.read");
}
