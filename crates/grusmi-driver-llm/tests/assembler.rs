use grusmi_abi::{Finish, Message, ToolCall, Usage};
use grusmi_driver_llm::Answer;
use grusmi_driver_llm::assembler;
use grusmi_driver_llm::completions::Dialect;
use grusmi_driver_llm::echo::Origin;
use grusmi_hal::{CoreEvent, DriverError};
use serde_json::{Value, json};

struct Keeper;

impl Dialect for Keeper {
    const NAME: &'static str = "keeper";

    fn kept_from(call: &Value) -> Option<Value> {
        call.get("seal").cloned()
    }
}

fn origin(model: &str) -> Origin {
    Origin {
        driver: Keeper::NAME,
        model: model.to_owned(),
    }
}

fn fresh() -> assembler::Assembler<Keeper> {
    assembler::Assembler::new(origin("m"), Default::default())
}

const TRANSIENT: DriverError = DriverError::Transient { retry_after: None };

fn delta(delta: Value) -> Value {
    json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": null }], "usage": null })
}

fn ended(reason: &str) -> Value {
    json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": reason }] })
}

fn piece(index: u64, id: Option<&str>, name: Option<&str>, arguments: &str) -> Value {
    json!({ "index": index, "id": id, "function": { "name": name, "arguments": arguments } })
}

fn calls(pieces: &[Value]) -> Value {
    delta(json!({ "tool_calls": pieces }))
}

fn assemble(chunks: &[Value]) -> Result<Vec<CoreEvent>, DriverError> {
    let mut assembler = fresh();
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(assembler.apply(chunk)?);
    }
    events.extend(assembler.finish()?);
    Ok(events)
}

fn text(text: &str) -> CoreEvent {
    CoreEvent::Text(text.to_owned())
}

fn call(id: &str, name: &str, arguments: Value) -> CoreEvent {
    CoreEvent::ToolCall(ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments,
    })
}

fn end(finish: Finish) -> [CoreEvent; 2] {
    [
        CoreEvent::Usage(Usage::default()),
        CoreEvent::Finish(finish),
    ]
}

#[test]
fn text_arrives_as_it_is_produced() {
    let mut assembler = fresh();
    assert_eq!(
        assembler.apply(&delta(json!({ "role": "assistant", "content": "" }))),
        Ok(Vec::new())
    );
    for word in ["one ", "two"] {
        let events = assembler.apply(&delta(json!({ "content": word })));
        assert_eq!(events, Ok(vec![text(word)]));
    }
    assert_eq!(assembler.apply(&ended("stop")), Ok(Vec::new()));
    assert_eq!(assembler.finish(), Ok(end(Finish::Stop).to_vec()));
}

#[test]
fn tool_arguments_are_joined_by_index() {
    let events = assemble(&[
        calls(&[piece(0, Some("call_a"), Some("fs_read"), "")]),
        calls(&[piece(0, None, None, "{\"path\":")]),
        calls(&[piece(0, None, None, "\"calc.py\"}")]),
        ended("tool_calls"),
    ]);
    let expected = call("call_a", "fs_read", json!({ "path": "calc.py" }));
    assert_eq!(
        events.unwrap(),
        [vec![expected], end(Finish::ToolCalls).to_vec()].concat()
    );
}

#[test]
fn two_tools_can_interleave() {
    let events = assemble(&[
        calls(&[
            piece(1, Some("b"), Some("second"), "{\"n\""),
            piece(0, Some("a"), Some("first"), "{\"n\""),
        ]),
        calls(&[piece(0, Some("a"), Some("first"), ":1}")]),
        calls(&[piece(1, Some(""), Some(""), ":2}")]),
        ended("tool_calls"),
    ]);
    assert_eq!(
        events.unwrap()[..2],
        [
            call("a", "first", json!({ "n": 1 })),
            call("b", "second", json!({ "n": 2 }))
        ]
    );
}

#[test]
fn a_provider_without_indexes_still_separates_its_calls() {
    let bare = |id: Option<&str>, name: Option<&str>, arguments: &str| {
        let mut piece = piece(0, id, name, arguments);
        piece.as_object_mut().unwrap().remove("index");
        piece
    };
    let events = assemble(&[
        calls(&[bare(Some("a"), Some("first"), "{\"n\"")]),
        calls(&[bare(None, None, ":1}")]),
        calls(&[bare(Some("b"), Some("second"), "{\"n\":2}")]),
        ended("tool_calls"),
    ]);
    assert_eq!(
        events.unwrap()[..2],
        [
            call("a", "first", json!({ "n": 1 })),
            call("b", "second", json!({ "n": 2 }))
        ]
    );
}

#[test]
fn a_call_keeps_the_rules_of_a_whole_answer() {
    let events = assemble(&[
        calls(&[
            piece(0, None, Some("git_diff"), ""),
            piece(3, None, Some("fs_read"), "{path"),
        ]),
        ended("tool_calls"),
    ]);
    assert_eq!(
        events.unwrap()[..2],
        [
            call("call_0", "git_diff", json!({})),
            call("call_1", "fs_read", json!({ "_raw": "{path" }))
        ]
    );
    let nameless = assemble(&[
        calls(&[piece(0, Some("a"), None, "{}")]),
        ended("tool_calls"),
    ]);
    assert!(matches!(nameless, Err(DriverError::Permanent { .. })));
}

#[test]
fn the_usage_can_come_after_the_reason() {
    let usage = json!({ "prompt_tokens": 12, "completion_tokens": 3 });
    let events = assemble(&[ended("stop"), json!({ "choices": [], "usage": usage })]);
    let usage = Usage {
        input: 12,
        output: 3,
        cached_input: None,
        cache_written: None,
    };
    assert_eq!(events.unwrap()[0], CoreEvent::Usage(usage));
}

#[test]
fn missing_usage_is_zero() {
    assert_eq!(
        assemble(&[ended("length")]),
        Ok(end(Finish::Length).to_vec())
    );
}

#[test]
fn a_cut_before_the_reason_is_transient() {
    assert_eq!(
        assemble(&[delta(json!({ "content": "half" }))]),
        Err(TRANSIENT)
    );
    assert_eq!(assemble(&[]), Err(TRANSIENT));
}

#[test]
fn a_close_after_the_reason_is_complete() {
    let events = assemble(&[delta(json!({ "content": "all" })), ended("stop")]);
    assert_eq!(events.unwrap()[0], text("all"));
}

#[test]
fn a_last_event_without_a_reason_is_complete() {
    let mut assembler = fresh();
    assembler
        .apply(&delta(json!({ "content": "all" })))
        .unwrap();
    assembler.done();
    assert_eq!(assembler.finish(), Ok(end(Finish::Other).to_vec()));
}

#[test]
fn an_error_in_the_middle_keeps_its_class() {
    let error = |code: Value| json!({ "error": { "message": "too long", "code": code } });
    let cases = [
        (error(json!(429)), TRANSIENT),
        (error(json!("503")), TRANSIENT),
        (error(json!(null)), TRANSIENT),
        (error(json!("overloaded")), TRANSIENT),
        (json!({ "error": "boom" }), TRANSIENT),
        (
            error(json!(400)),
            DriverError::Permanent {
                reason: "http 400: too long".to_owned(),
            },
        ),
    ];
    for (chunk, expected) in cases {
        let mut assembler = fresh();
        assembler
            .apply(&delta(json!({ "content": "half" })))
            .unwrap();
        assert_eq!(assembler.apply(&chunk), Err(expected), "{chunk}");
    }
}

#[test]
fn what_is_held_until_the_end_is_bounded() {
    let refused = |outcome: Result<Vec<CoreEvent>, DriverError>| {
        let Err(DriverError::Permanent { reason }) = outcome else {
            panic!("accepted");
        };
        assert!(reason.starts_with("EMSGSIZE: "), "{reason}");
    };
    let mebibyte = "x".repeat(1024 * 1024);
    let mut assembler = fresh();
    for index in 0..4 {
        let held = assembler.apply(&calls(&[piece(index % 2, None, None, &mebibyte)]));
        assert_eq!(held, Ok(Vec::new()));
    }
    refused(assembler.apply(&calls(&[piece(0, None, None, "x")])));

    let mut assembler = fresh();
    let many: Vec<Value> = (0..256)
        .map(|index| piece(index, None, None, "{}"))
        .collect();
    assert_eq!(assembler.apply(&calls(&many)), Ok(Vec::new()));
    refused(assembler.apply(&calls(&[piece(999, None, None, "{}")])));

    let mut assembler = fresh();
    let whole = json!({ "function": { "arguments": { "content": "x".repeat(3 * 1024 * 1024) } } });
    for _ in 0..3 {
        assert_eq!(
            assembler.apply(&calls(std::slice::from_ref(&whole))),
            Ok(Vec::new())
        );
    }
}

#[test]
fn an_empty_reason_is_not_a_reason() {
    assert_eq!(
        assemble(&[
            delta(json!({ "content": "half" })),
            json!({ "choices": [{ "delta": { "content": " a" }, "finish_reason": "" }] }),
        ]),
        Err(TRANSIENT)
    );
    let late = json!({
        "choices": [{ "delta": {}, "finish_reason": "" }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 2 }
    });
    let events = assemble(&[ended("stop"), late]).unwrap();
    assert_eq!(events.last(), Some(&CoreEvent::Finish(Finish::Stop)));
}

fn loose(id: Option<&str>, name: Option<&str>, arguments: Value) -> Value {
    json!({ "id": id, "function": { "name": name, "arguments": arguments } })
}

fn at(index: u64, mut piece: Value) -> Value {
    piece["index"] = json!(index);
    piece
}

#[test]
fn two_tools_are_never_mixed() {
    let one = json!({ "path": "a.txt" });
    let two = json!({ "path": "b.txt", "content": "x" });
    let text = |value: &Value| json!(value.to_string());
    let tables = [
        vec![
            at(0, loose(Some("a"), Some("fs.read"), text(&one))),
            at(0, loose(Some("b"), Some("fs.write"), text(&two))),
        ],
        vec![
            at(0, loose(Some("a"), Some("fs.read"), json!("{\"path\":"))),
            at(0, loose(Some("b"), Some("fs.write"), json!(""))),
            at(0, loose(Some("a"), None, json!("\"a.txt\"}"))),
            at(0, loose(Some("b"), None, text(&two))),
        ],
        vec![
            loose(None, Some("fs.read"), one.clone()),
            loose(None, Some("fs.write"), two.clone()),
        ],
        vec![
            loose(None, Some("fs.read"), text(&one)),
            loose(None, Some("fs.write"), text(&two)),
        ],
        vec![
            at(0, loose(None, Some("fs.read"), one.clone())),
            at(0, loose(None, Some("fs.write"), two.clone())),
        ],
    ];
    for pieces in tables {
        let chunks: Vec<Value> = pieces
            .iter()
            .map(|piece| calls(std::slice::from_ref(piece)))
            .chain([ended("tool_calls")])
            .collect();
        let events = assemble(&chunks).unwrap();
        let made: Vec<(&str, &Value)> = events
            .iter()
            .filter_map(|event| match event {
                CoreEvent::ToolCall(call) => Some((call.name.as_str(), &call.arguments)),
                _ => None,
            })
            .collect();
        assert_eq!(made, [("fs.read", &one), ("fs.write", &two)], "{pieces:?}");
    }
}

#[test]
fn the_same_tool_twice_without_an_id_is_two_calls() {
    let asked = [json!({ "path": "a" }), json!({ "path": "b" })];
    for written in [false, true] {
        let pieces = asked.clone().map(|arguments| {
            let text = json!(arguments.to_string());
            loose(
                None,
                Some("fs.read"),
                if written { text } else { arguments },
            )
        });
        let events = assemble(&[calls(&pieces), ended("tool_calls")]).unwrap();
        assert_eq!(
            events[..2],
            [
                call("call_0", "fs.read", json!({ "path": "a" })),
                call("call_1", "fs.read", json!({ "path": "b" })),
            ]
        );
    }
}

#[test]
fn a_name_repeated_in_every_piece_is_one_call() {
    let events = assemble(&[
        calls(&[loose(None, Some("fs.read"), json!(""))]),
        calls(&[loose(None, Some("fs.read"), json!("{\"path\":"))]),
        calls(&[loose(None, Some("fs.read"), json!("\"a\"}"))]),
        ended("tool_calls"),
    ]);
    assert_eq!(
        events.unwrap()[0],
        call("call_0", "fs.read", json!({ "path": "a" }))
    );
}

#[test]
fn whole_arguments_of_nobody_are_an_error_and_not_a_change() {
    for more in [json!({ "path": "b" }), json!("{\"path\":\"b\"}")] {
        let events = assemble(&[
            calls(&[loose(None, Some("fs.read"), json!({ "path": "a" }))]),
            calls(&[loose(None, None, more)]),
            ended("tool_calls"),
        ]);
        assert!(
            matches!(events, Err(DriverError::Permanent { .. })),
            "{events:?}"
        );
    }
}

#[test]
fn an_empty_usage_does_not_erase_the_count() {
    let usage = |usage: Value| json!({ "choices": [], "usage": usage });
    let events = assemble(&[
        usage(json!({ "prompt_tokens": 12, "completion_tokens": 3 })),
        ended("stop"),
        usage(json!({})),
        usage(json!({ "prompt_tokens": null })),
    ]);
    let counted = Usage {
        input: 12,
        output: 3,
        cached_input: None,
        cache_written: None,
    };
    assert_eq!(events.unwrap()[0], CoreEvent::Usage(counted));
}

#[test]
fn a_call_cut_before_its_name_does_not_break_a_cut_answer() {
    let nameless = calls(&[piece(0, Some("a"), None, "")]);
    let answer = |reason: &str| assemble(&[nameless.clone(), ended(reason)]);
    assert_eq!(answer("length"), Ok(end(Finish::Length).to_vec()));
    assert!(answer("tool_calls").is_err());
}

#[test]
fn what_a_dialect_keeps_travels_as_an_echo_that_only_its_model_opens() {
    let mut signed = piece(0, Some("a"), Some("fs.read"), "{}");
    signed["seal"] = json!({ "by": "them" });
    let events = assemble(&[calls(&[signed]), ended("stop")]).unwrap();
    let echo = events.iter().find_map(|event| match event {
        CoreEvent::Echo(echo) => Some(echo.clone()),
        _ => None,
    });
    let message = Message::assistant(None, Vec::new()).echoing(echo);
    let kept = Some(json!({ "a": { "by": "them" } }));
    assert_eq!(origin("m").open(&message), kept);
    assert_eq!(origin("another").open(&message), None);
    let garbled = Message::assistant(None, Vec::new()).echoing(Some("not json".to_owned()));
    assert_eq!(origin("m").open(&garbled), None);
}

#[test]
fn an_answer_without_anything_to_keep_has_no_echo() {
    let call = piece(0, Some("a"), Some("fs.read"), "{}");
    let events = assemble(&[calls(&[call]), ended("stop")]).unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, CoreEvent::Echo(_)))
    );
}

#[test]
fn an_error_with_a_known_name_is_not_tried_again() {
    let named = |field: &str, name: &str| json!({ "error": { "message": "no", field: name } });
    let cases = [
        (named("code", "invalid_api_key"), "http 401: no"),
        (named("code", "insufficient_quota"), "http 402: no"),
        (named("code", "model_not_found"), "http 404: no"),
        (named("type", "invalid_request_error"), "http 400: no"),
    ];
    for (chunk, reason) in cases {
        let expected = DriverError::Permanent {
            reason: reason.to_owned(),
        };
        assert_eq!(fresh().apply(&chunk), Err(expected), "{chunk}");
    }
    let too_long = named("code", "context_length_exceeded");
    assert_eq!(
        fresh().apply(&too_long),
        Err(DriverError::PromptTooLong {
            reason: "http 413: no".to_owned()
        })
    );
    let limited = named("code", "rate_limit_exceeded");
    assert_eq!(fresh().apply(&limited), Err(TRANSIENT));
}
