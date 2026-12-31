use grusmi_abi::{CacheHint, CpuRequest, Finish, Message, OutputSchema, ToolCall, ToolSpec, Usage};
use grusmi_driver_anthropic::{Names, Provider as Anthropic, Reply};
use grusmi_driver_llm::{Answer, Outgoing, Provider, Settings};
use grusmi_hal::{ARGUMENTS_LIMIT, CoreEvent, DriverError};
use serde_json::{Value, json};

const MODEL: &str = "claude-haiku-5-5";

fn anthropic(model: &str) -> Anthropic {
    Anthropic::configure("https://example.com/v1", model, &Settings::new()).unwrap()
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: "A tool".to_owned(),
        parameters: json!({ "type": "object" }),
    }
}

fn request(messages: Vec<Message>) -> CpuRequest {
    CpuRequest {
        messages,
        tools: vec![tool("fs.read"), tool("fs_read"), tool("sys_exit")],
        max_tokens: Some(900),
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    }
}

fn reply() -> Reply {
    anthropic(MODEL).answer(&request(Vec::new()), &Default::default())
}

fn events_of(chunks: &[Value]) -> Result<Vec<CoreEvent>, DriverError> {
    let mut reply = reply();
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(reply.apply(chunk)?);
    }
    events.extend(reply.finish()?);
    Ok(events)
}

fn started(index: u64, block: Value) -> Value {
    json!({ "type": "content_block_start", "index": index, "content_block": block })
}

fn delta(index: u64, delta: Value) -> Value {
    json!({ "type": "content_block_delta", "index": index, "delta": delta })
}

fn ended(reason: &str) -> Value {
    json!({ "type": "message_delta", "delta": { "stop_reason": reason }, "usage": { "output_tokens": 40 } })
}

fn thoughtful() -> Vec<Value> {
    vec![
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 10, "cache_read_input_tokens": 5, "cache_creation_input_tokens": 2, "output_tokens": 1 } } }),
        started(
            0,
            json!({ "type": "thinking", "thinking": "", "signature": "" }),
        ),
        delta(0, json!({ "type": "thinking_delta", "thinking": "hm" })),
        delta(
            0,
            json!({ "type": "signature_delta", "signature": "sealed" }),
        ),
        json!({ "type": "content_block_stop", "index": 0 }),
        started(1, json!({ "type": "text", "text": "" })),
        delta(1, json!({ "type": "text_delta", "text": "Leo " })),
        delta(1, json!({ "type": "text_delta", "text": "así" })),
        started(
            2,
            json!({ "type": "tool_use", "id": "t1", "name": "fs_read", "input": {} }),
        ),
        delta(
            2,
            json!({ "type": "input_json_delta", "partial_json": "{\"path\":" }),
        ),
        delta(
            2,
            json!({ "type": "input_json_delta", "partial_json": "\"x\"}" }),
        ),
        ended("tool_use"),
        json!({ "type": "message_stop" }),
    ]
}

fn message_of(events: Vec<CoreEvent>) -> Message {
    let (mut text, mut calls, mut echo) = (String::new(), Vec::new(), None);
    for event in events {
        match event {
            CoreEvent::Text(more) => text.push_str(&more),
            CoreEvent::ToolCall(call) => calls.push(call),
            CoreEvent::Echo(sealed) => echo = Some(sealed),
            _ => {}
        }
    }
    Message::assistant(Some(text).filter(|text| !text.is_empty()), calls).echoing(echo)
}

fn sent(model: &str, messages: Vec<Message>) -> Outgoing {
    anthropic(model).request(&request(messages)).unwrap()
}

#[test]
fn a_streamed_answer_becomes_kernel_events() {
    let events = events_of(&thoughtful()).unwrap();
    assert_eq!(events[0], CoreEvent::Text("Leo ".to_owned()));
    assert_eq!(events[1], CoreEvent::Text("así".to_owned()));
    let call = ToolCall {
        id: "t1".to_owned(),
        name: "fs.read".to_owned(),
        arguments: json!({ "path": "x" }),
    };
    assert_eq!(events[2], CoreEvent::ToolCall(call));
    assert!(matches!(events[3], CoreEvent::Echo(_)));
    let usage = Usage {
        input: 17,
        output: 40,
        cached_input: Some(5),
        cache_written: Some(2),
    };
    assert_eq!(events[4], CoreEvent::Usage(usage));
    assert_eq!(events[5], CoreEvent::Finish(Finish::ToolCalls));
}

#[test]
fn a_thought_returns_untouched_and_in_its_place() {
    let message = message_of(events_of(&thoughtful()).unwrap());
    let sent = sent(
        MODEL,
        vec![Message::user("go"), message, Message::tool("t1", "hello")],
    );
    assert_eq!(
        sent.body["messages"][1]["content"],
        json!([
            { "type": "thinking", "thinking": "hm", "signature": "sealed" },
            { "type": "text", "text": "Leo así" },
            { "type": "tool_use", "id": "t1", "name": "fs_read", "input": { "path": "x" } }
        ])
    );
    assert_eq!(
        sent.body["thinking"]["block_binding"]["prefix_mismatch_behavior"],
        "drop_block"
    );
    let names: Vec<&str> = sent.headers.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["anthropic-beta"]);
}

#[test]
fn a_thought_of_another_model_or_of_a_changed_message_stays_out() {
    let thought = message_of(events_of(&thoughtful()).unwrap());
    let mut changed = thought.clone();
    changed.text = Some("[evicted]".to_owned());
    for (model, message) in [("claude-opus-5-5", thought), (MODEL, changed)] {
        let sent = sent(model, vec![Message::user("go"), message]);
        let content = sent.body["messages"][1]["content"].as_array().unwrap();
        assert!(content.iter().all(|block| block["type"] != "thinking"));
        assert_eq!(content.last().unwrap()["type"], "tool_use");
        assert_eq!(sent.body.get("thinking"), None);
        assert!(sent.headers.is_empty());
    }
}

#[test]
fn a_request_follows_the_messages_shape() {
    let calls = ["a", "b"].map(|id| ToolCall {
        id: id.to_owned(),
        name: "fs.read".to_owned(),
        arguments: json!({ "path": id }),
    });
    let mut wanted = request(vec![
        Message::system("rules"),
        Message::user("go"),
        Message::assistant(None, calls.into()),
        Message::tool("a", "one"),
        Message::user("hurry"),
        Message::tool("b", ""),
    ]);
    wanted.output = Some(OutputSchema {
        name: "sys_exit".to_owned(),
        schema: json!({ "type": "object" }),
    });
    let body = anthropic(MODEL).request(&wanted).unwrap().body;
    assert_eq!(body["system"], json!([{ "type": "text", "text": "rules" }]));
    assert_eq!(body["max_tokens"], 900);
    let turns = body["messages"].as_array().unwrap();
    let roles: Vec<&Value> = turns.iter().map(|turn| &turn["role"]).collect();
    assert_eq!(roles, ["user", "assistant", "user"]);
    assert_eq!(
        turns[2]["content"],
        json!([
            { "type": "tool_result", "tool_use_id": "a", "content": [{ "type": "text", "text": "one" }] },
            { "type": "tool_result", "tool_use_id": "b", "content": [] },
            { "type": "text", "text": "hurry" }
        ])
    );
    assert_eq!(
        body["output_config"]["format"],
        json!({ "type": "json_schema", "schema": { "type": "object" } })
    );
}

#[test]
fn tool_names_are_translated_without_mixing_two_of_them() {
    let names = Names::of(&[tool("fs.read"), tool("fs_read"), tool("sys_exit")], 128);
    let theirs = ["fs.read", "fs_read", "sys_exit"].map(|name| names.theirs(name));
    assert_eq!(theirs, ["fs_read", "fs_read_2", "sys_exit"]);
    for name in ["fs.read", "fs_read", "sys_exit"] {
        assert_eq!(names.ours(&names.theirs(name)), name);
    }
}

#[test]
fn errors_and_refusals_say_what_happened() {
    let error = |kind: &str| json!({ "type": "error", "error": { "type": kind, "message": "no" } });
    let permanent = |reason: &str| DriverError::Permanent {
        reason: reason.to_owned(),
    };
    let transient = DriverError::Transient { retry_after: None };
    assert_eq!(
        events_of(&[error("overloaded_error")]),
        Err(transient.clone())
    );
    assert_eq!(
        events_of(&[error("authentication_error")]),
        Err(permanent("http 401: no"))
    );
    let refusal = json!({ "type": "message_delta", "delta": { "stop_reason": "refusal", "stop_details": { "category": "bio" } } });
    assert_eq!(
        events_of(&[refusal]),
        Err(permanent("the model declined to answer (bio)"))
    );
    assert_eq!(events_of(&thoughtful()[..9]), Err(transient));
}

#[test]
fn a_count_of_tokens_stops_at_the_largest_number() {
    let mut reply = reply();
    let body = json!({
        "content": [{ "type": "text", "text": "hi" }],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": u64::MAX,
            "cache_read_input_tokens": 5,
            "cache_creation_input_tokens": u64::MAX,
            "output_tokens": 1
        }
    });
    let mut events = reply.apply_whole(&body).unwrap();
    events.extend(reply.finish().unwrap());
    let counted = events.iter().find_map(|event| match event {
        CoreEvent::Usage(usage) => Some(usage.input),
        _ => None,
    });
    assert_eq!(counted, Some(u64::MAX));
}

#[test]
fn an_answer_that_is_not_streamed_reads_the_same() {
    let mut reply = reply();
    let body = json!({
        "content": [
            { "type": "text", "text": "hi" },
            { "type": "tool_use", "id": "t", "name": "sys_exit", "input": { "outcome": "done" } }
        ],
        "stop_reason": "tool_use",
        "usage": { "input_tokens": 3, "output_tokens": 4 }
    });
    let mut events = reply.apply_whole(&body).unwrap();
    events.extend(reply.finish().unwrap());
    let message = message_of(events);
    assert_eq!(message.text.as_deref(), Some("hi"));
    assert_eq!(message.tool_calls[0].name, "sys_exit");
    assert_eq!(
        message.tool_calls[0].arguments,
        json!({ "outcome": "done" })
    );
    assert_eq!(message.echo, None);
}

#[test]
fn the_key_travels_in_its_own_header() {
    let (name, value) = Anthropic::credential(b"k").unwrap();
    assert_eq!((name.as_str(), value.as_bytes()), ("x-api-key", &b"k"[..]));
    let version = &anthropic(MODEL).headers()[0];
    assert_eq!(version.0.as_str(), "anthropic-version");
}

#[test]
fn a_block_of_an_unknown_kind_counts_whole() {
    let mut reply = reply();
    let unknown = json!({ "type": "novelty", "payload": "x".repeat(ARGUMENTS_LIMIT / 2) });
    reply.apply(&started(0, unknown.clone())).unwrap();
    let Err(DriverError::Permanent { reason }) = reply.apply(&started(1, unknown)) else {
        panic!("accepted");
    };
    assert!(reason.contains("bytes outside its text"), "{reason}");
}

fn marked(body: &Value) -> Vec<String> {
    let turns = body["messages"].as_array().unwrap();
    turns
        .iter()
        .flat_map(|turn| turn["content"].as_array().unwrap())
        .filter(|block| block["cache_control"] == json!({ "type": "ephemeral" }))
        .map(|block| block["type"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_hint_marks_the_end_of_its_message_and_nothing_else() {
    let call = ToolCall {
        id: "a".to_owned(),
        name: "fs.read".to_owned(),
        arguments: json!({}),
    };
    let mut wanted = request(vec![
        Message::system("rules"),
        Message::user("go"),
        Message::assistant(None, vec![call]),
        Message::tool("a", "one"),
    ]);
    let body = |wanted: &CpuRequest| anthropic(MODEL).request(wanted).unwrap().body;
    assert!(!body(&wanted).to_string().contains("cache_control"));
    wanted.cache_hints = vec![CacheHint { message_index: 3 }];
    assert_eq!(marked(&body(&wanted)), ["tool_result"]);
    wanted.cache_hints = vec![CacheHint { message_index: 9 }];
    assert!(marked(&body(&wanted)).is_empty());
}

#[test]
fn no_more_marks_than_the_provider_accepts() {
    let mut wanted = request((0..6).map(|_| Message::user("go")).collect());
    wanted.cache_hints = (0..6)
        .map(|message_index| CacheHint { message_index })
        .collect();
    let body = anthropic(MODEL).request(&wanted).unwrap().body;
    assert_eq!(marked(&body).len(), 4);
    let last = body["messages"][0]["content"].as_array().unwrap().last();
    assert!(last.unwrap()["cache_control"].is_object());
}
