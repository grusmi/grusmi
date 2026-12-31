use std::collections::BTreeSet;

use grusmi_abi::{
    CpuError, CpuRequest, CpuResponse, Finish, ImageRef, Message, MessageImage, OutputSchema,
    Schema, ToolCall, ToolSpec, Usage,
};
use grusmi_driver::redact::Redactor;
use grusmi_driver_llm::Answer;
use grusmi_driver_llm::assembler::Assembler;
use grusmi_driver_llm::completions::Dialect;
use grusmi_driver_llm::echo::Origin;
use grusmi_driver_llm::wire::{self, LimitField, classify_status};
use grusmi_hal::fold;
use grusmi_testkit::images::{jpeg, png};
use serde_json::{Value, json};

fn request_body(model: &str, request: &CpuRequest) -> Result<Value, CpuError> {
    limited_body(model, LimitField::MaxTokens, request)
}

struct Plain;

impl Dialect for Plain {
    const NAME: &'static str = "plain";
}

fn origin(model: &str) -> Origin {
    Origin {
        driver: Plain::NAME,
        model: model.to_owned(),
    }
}

fn limited_body(model: &str, limit: LimitField, request: &CpuRequest) -> Result<Value, CpuError> {
    wire::request_body::<Plain>(&origin(model), limit, request)
}

fn parse_response(body: &Value) -> Result<CpuResponse, CpuError> {
    let mut assembler = Assembler::<Plain>::new(origin("m"), Redactor::default());
    let mut events = assembler.apply_whole(body)?;
    events.extend(assembler.finish()?);
    let events = events.into_iter().map(Ok);
    pollster::block_on(fold(Box::pin(tokio_stream::iter(events))))
}

fn conversation() -> CpuRequest {
    let call = ToolCall {
        id: "call_1".to_owned(),
        name: "fs_read".to_owned(),
        arguments: json!({ "path": "calc.py" }),
    };
    CpuRequest {
        messages: vec![
            Message::system("You are an agent."),
            Message::user("Fix the calculator"),
            Message::assistant(None, vec![call]),
            Message::tool("call_1", "def add(a, b):\n    return a - b\n"),
        ],
        tools: vec![ToolSpec {
            name: "fs_read".to_owned(),
            description: "Read a file".to_owned(),
            parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }),
        }],
        max_tokens: Some(512),
        temperature: None,
        seed: Some(7),
        cache_hints: Vec::new(),
        output: None,
    }
}

#[test]
fn requests_follow_the_chat_completions_shape() {
    let body = request_body("qwen3:4b-instruct", &conversation()).unwrap();
    insta::assert_snapshot!(serde_json::to_string_pretty(&body).unwrap());
}

#[test]
fn empty_tool_lists_and_unset_options_are_omitted() {
    let mut request = conversation();
    request.tools.clear();
    request.max_tokens = None;
    request.seed = None;
    let body = request_body("m", &request).unwrap();
    assert!(body.get("tools").is_none());
    assert!(body.get("max_tokens").is_none());
    assert!(body.get("seed").is_none());
    assert!(body.get("temperature").is_none());
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["stream_options"], json!({ "include_usage": true }));
}

#[test]
fn the_limit_travels_in_the_field_that_the_provider_takes() {
    for (field, sent, other) in [
        (LimitField::MaxTokens, "max_tokens", "max_completion_tokens"),
        (
            LimitField::MaxCompletionTokens,
            "max_completion_tokens",
            "max_tokens",
        ),
    ] {
        let body = limited_body("m", field, &conversation()).unwrap();
        assert_eq!(body[sent], json!(512));
        assert!(body.get(other).is_none(), "{body}");
    }
}

#[test]
fn the_field_of_the_limit_can_be_chosen_by_name() {
    assert_eq!(LimitField::named("max_tokens"), Ok(LimitField::MaxTokens));
    assert_eq!(
        LimitField::named("max_completion_tokens"),
        Ok(LimitField::MaxCompletionTokens)
    );
    assert_eq!(
        LimitField::named("num_predict"),
        Err(
            "the setting `max_tokens_field` must be max_tokens or max_completion_tokens".to_owned()
        )
    );
}

#[test]
fn tool_call_responses_become_kernel_types() {
    let body = json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    { "id": "call_a", "type": "function", "function": { "name": "fs_read", "arguments": "{\"path\":\"calc.py\"}" } },
                    { "type": "function", "function": { "name": "git_diff", "arguments": "" } }
                ]
            }
        }],
        "usage": { "prompt_tokens": 120, "completion_tokens": 30, "prompt_tokens_details": { "cached_tokens": 100 } }
    });
    let response = parse_response(&body).unwrap();
    assert_eq!(response.text, None);
    assert_eq!(response.finish, Finish::ToolCalls);
    assert_eq!(
        response.tool_calls,
        vec![
            ToolCall {
                id: "call_a".to_owned(),
                name: "fs_read".to_owned(),
                arguments: json!({ "path": "calc.py" })
            },
            ToolCall {
                id: "call_1".to_owned(),
                name: "git_diff".to_owned(),
                arguments: json!({})
            },
        ]
    );
    assert_eq!(
        response.usage,
        Usage {
            input: 120,
            output: 30,
            cached_input: Some(100),
            cache_written: None
        }
    );
}

#[test]
fn invalid_arguments_are_kept_raw_for_the_tool_to_reject() {
    let body = json!({
        "choices": [{ "finish_reason": "tool_calls", "message": {
            "tool_calls": [{ "id": "x", "function": { "name": "fs_read", "arguments": "{path: calc.py" } }]
        } }]
    });
    let response = parse_response(&body).unwrap();
    assert_eq!(
        response.tool_calls[0].arguments,
        json!({ "_raw": "{path: calc.py" })
    );
    assert_eq!(
        response.usage,
        Usage {
            input: 0,
            output: 0,
            cached_input: None,
            cache_written: None
        }
    );
}

#[test]
fn text_replies_and_finish_reasons_are_mapped() {
    let reply = |reason: &str| json!({ "choices": [{ "finish_reason": reason, "message": { "content": "done" } }] });
    let stop = parse_response(&reply("stop")).unwrap();
    assert_eq!(
        (stop.text.as_deref(), stop.finish),
        (Some("done"), Finish::Stop)
    );
    assert_eq!(
        parse_response(&reply("length")).unwrap().finish,
        Finish::Length
    );
    assert_eq!(
        parse_response(&reply("content_filter")).unwrap().finish,
        Finish::Other
    );
}

#[test]
fn malformed_bodies_are_permanent_errors() {
    for body in [
        json!({}),
        json!({ "choices": [] }),
        json!({ "choices": [{ "finish_reason": "stop" }] }),
    ] {
        assert!(
            matches!(parse_response(&body), Err(CpuError::Permanent { .. })),
            "{body}"
        );
    }
}

#[test]
fn a_request_without_a_schema_has_no_response_format() {
    let body = request_body("m", &conversation()).unwrap();
    assert!(body.get("response_format").is_none());
}

#[test]
fn the_response_format_still_travels() {
    let schema = json!({
        "type": "object",
        "title": "diagnosis",
        "properties": { "cause": { "type": "string" } },
        "required": ["cause"],
        "additionalProperties": false
    });
    let mut request = conversation();
    request.output = Some(OutputSchema {
        name: "diagnosis".to_owned(),
        schema: schema.clone(),
    });
    let body = request_body("m", &request).unwrap();
    assert_eq!(
        body["response_format"],
        json!({
            "type": "json_schema",
            "json_schema": { "name": "diagnosis", "schema": schema, "strict": true }
        })
    );
    assert!(body.get("tools").is_some());
}

fn assert_strict(schema: &Value) {
    match schema {
        Value::Object(object) => {
            if object.get("type") == Some(&json!("object")) {
                let names: BTreeSet<&str> = object["properties"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect();
                let required: BTreeSet<&str> = object["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                assert_eq!(names, required, "{schema}");
                assert_eq!(object["additionalProperties"], json!(false), "{schema}");
            }
            object.values().for_each(assert_strict);
        }
        Value::Array(items) => items.iter().for_each(assert_strict),
        _ => {}
    }
}

#[test]
fn the_requested_schema_is_strict() {
    let record = json!({
        "type": "object",
        "title": "diagnosis",
        "properties": { "cause": { "type": "string" }, "files": { "type": "array", "items": { "type": "string" } } },
        "required": ["cause", "files"],
        "additionalProperties": false
    });
    for result in [record, json!({ "type": "boolean" })] {
        let mut request = conversation();
        let result: Schema = serde_json::from_value(result).unwrap();
        request.output = Some(OutputSchema::ending(&result));
        let body = request_body("m", &request).unwrap();
        let format = &body["response_format"]["json_schema"];
        assert_eq!(format["name"], "sys_exit");
        assert_eq!(format["strict"], true);
        assert_eq!(format["schema"]["type"], "object");
        assert_eq!(
            format["schema"]["required"],
            json!(["outcome", "result", "reason", "despite"])
        );
        assert_strict(&format["schema"]);
    }
}

#[test]
fn an_empty_answer_is_sent_back_as_empty_text() {
    let mut request = conversation();
    request.messages.push(Message::assistant(None, Vec::new()));
    let body = request_body("m", &request).unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.last().unwrap()["content"], json!(""));
    assert_eq!(messages[2]["content"], json!(null));
}

fn refused(status: u16, body: &str) -> CpuError {
    classify_status(status, None, body, &Redactor::default())
}

#[test]
fn a_refusal_by_the_size_of_the_prompt_has_its_own_class() {
    for body in [
        r#"{"error":{"message":"request (36010 tokens) exceeds the available context size (32768 tokens), try increasing it","type":"invalid_request_error","param":null,"code":null}}"#,
        r#"{"error":{"message":"This model's maximum context length is 8192 tokens.","code":"context_length_exceeded"}}"#,
        r#"{"error":{"message":"Your input exceeds the Context Window of this model."}}"#,
        r#"{"error":{"message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
        r#"{"error":{"message":"The input token count (1200000) exceeds the maximum number of tokens allowed (1048576)."}}"#,
    ] {
        let CpuError::PromptTooLong { reason } = refused(400, body) else {
            panic!("another class: {body}");
        };
        assert!(reason.starts_with("http 400: {"), "{reason}");
    }
}

#[test]
fn another_refusal_is_permanent() {
    for (status, body) in [
        (400, "model not found"),
        (400, "Invalid 'tools[0].function.name': string too long"),
        (400, "max_tokens is too large"),
        (401, "context length"),
        (404, "context length"),
    ] {
        assert!(
            matches!(refused(status, body), CpuError::Permanent { .. }),
            "{status} {body}"
        );
    }
    assert!(matches!(
        refused(429, "context length"),
        CpuError::Transient { .. }
    ));
}

#[test]
fn a_size_named_far_into_the_body_is_still_seen() {
    let body = format!("{} context_length_exceeded", "x".repeat(2_000));
    let CpuError::PromptTooLong { reason } = refused(400, &body) else {
        panic!("another class");
    };
    assert!(reason.len() < 300, "{}", reason.len());
}

fn shown(name: &str, at: usize, content: Vec<u8>) -> MessageImage {
    MessageImage {
        name: name.to_owned(),
        at,
        image: ImageRef::of(&content).unwrap(),
        content,
    }
}

fn looking(images: Vec<MessageImage>) -> CpuRequest {
    let mut request = conversation();
    request.messages = vec![
        Message::system("You look."),
        Message {
            images,
            ..Message::user("before after")
        },
    ];
    request
}

#[test]
fn an_image_travels_as_a_data_url_in_its_place() {
    let request = looking(vec![
        shown("one", 7, png(b"\xff\xfe\xfd")),
        shown("two", 12, jpeg(b"x")),
    ]);
    let body = request_body("m", &request).unwrap();
    assert_eq!(body["messages"][0]["content"], json!("You look."));
    let parts = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(parts[0], json!({ "type": "text", "text": "before " }));
    assert_eq!(parts[2], json!({ "type": "text", "text": "after" }));
    assert_eq!(parts.len(), 4);
    for (part, start) in [
        (&parts[1], "data:image/png;base64,iVBORw0KGgo"),
        (&parts[3], "data:image/jpeg;base64,/9j/"),
    ] {
        assert_eq!(part["type"], "image_url");
        let url = part["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with(start), "{url}");
        assert_eq!(part.as_object().unwrap().len(), 2);
    }
}

#[test]
fn an_image_out_of_place_is_not_sent() {
    let request = looking(vec![shown("one", 99, png(b"x"))]);
    assert_eq!(
        request_body("m", &request),
        Err(CpuError::Permanent {
            reason: "the image `one` is not inside the text of its message".to_owned()
        })
    );
}

#[test]
fn a_request_that_is_too_large_is_a_matter_of_size() {
    assert!(matches!(
        refused(413, "Request exceeds the maximum size"),
        CpuError::PromptTooLong { .. }
    ));
}
