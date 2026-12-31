use grusmi_abi::{
    CacheKind, CoreId, CoreSpec, Cost, CpuError, CpuRequest, Dur, Feature, Finish, Message,
    SYS_EXIT, SYS_REQUEST_HUMAN, ToolCall, Ts,
};
use grusmi_hal::{
    CoreDriver, FakeCpu, FakeProfile, Instr, Outage, decode_behavior, encode_behavior,
};
use serde_json::json;

fn spec(cache: CacheKind) -> CoreSpec {
    CoreSpec {
        id: CoreId::new("fake-1"),
        family: "fake".to_owned(),
        features: vec![Feature::new("tools")],
        context_window: 128_000,
        max_output_tokens: None,
        cost: Cost {
            input: 1.0,
            output: 2.0,
            cached_input: 0.1,
            cache_write: None,
        },
        concurrency: 2,
        tokens_per_minute: None,
        speed_tps: 50.0,
        cache,
        size: grusmi_abi::CoreSize::Small,
        max_confidentiality: grusmi_abi::Confidentiality::Confidential,
    }
}

fn quiet() -> FakeProfile {
    FakeProfile {
        jitter: 0.0,
        ..FakeProfile::default()
    }
}

fn behavior() -> Vec<Instr> {
    vec![
        Instr::Tool {
            name: "fs.read".to_owned(),
            count: 2,
            out: 300,
        },
        Instr::AskHuman { out: 50 },
        Instr::Exit {
            out: 80,
            implicit: false,
        },
    ]
}

fn request(instrs: &[Instr], turns_done: usize) -> CpuRequest {
    let mut messages = vec![
        Message::system(encode_behavior(instrs)),
        Message::user("job 0"),
    ];
    for instruction in 0..turns_done {
        let call = ToolCall {
            id: format!("call-{instruction}-0"),
            name: "fs.read".to_owned(),
            arguments: json!({}),
        };
        messages.push(Message::assistant(None, vec![call]));
        messages.push(Message::tool(format!("call-{instruction}-0"), "result"));
    }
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

#[test]
fn behaviors_round_trip_through_the_system_prompt() {
    let encoded = format!(
        "You are a simulated agent.\n{}",
        encode_behavior(&behavior())
    );
    assert_eq!(decode_behavior(&encoded), Some(behavior()));
    assert_eq!(decode_behavior("no behavior here"), None);
}

#[test]
fn follows_the_behavior_instruction_by_instruction() {
    let cpu = FakeCpu::new(spec(CacheKind::None), quiet(), 1);
    let (first, _) = cpu.respond(Ts(0), &request(&behavior(), 0));
    let first = first.unwrap();
    let ids: Vec<&str> = first
        .tool_calls
        .iter()
        .map(|call| call.id.as_str())
        .collect();
    assert_eq!(ids, ["call-0-0", "call-0-1"]);
    assert_eq!(first.finish, Finish::ToolCalls);
    assert_eq!(first.usage.output, 300);
    let (second, _) = cpu.respond(Ts(0), &request(&behavior(), 1));
    assert_eq!(second.unwrap().tool_calls[0].name, SYS_REQUEST_HUMAN);
    let (third, _) = cpu.respond(Ts(0), &request(&behavior(), 2));
    assert_eq!(third.unwrap().tool_calls[0].name, SYS_EXIT);
    let (beyond, _) = cpu.respond(Ts(0), &request(&behavior(), 5));
    assert_eq!(beyond.unwrap().tool_calls[0].name, SYS_EXIT);
}

#[test]
fn implicit_exits_answer_with_text_only() {
    let cpu = FakeCpu::new(spec(CacheKind::None), quiet(), 1);
    let (response, _) = cpu.respond(
        Ts(0),
        &request(
            &[Instr::Exit {
                out: 10,
                implicit: true,
            }],
            0,
        ),
    );
    let response = response.unwrap();
    assert!(response.tool_calls.is_empty());
    assert_eq!(response.finish, Finish::Stop);
    assert_eq!(response.text.as_deref(), Some("done"));
}

#[test]
fn input_tokens_grow_with_the_history() {
    let cpu = FakeCpu::new(spec(CacheKind::None), quiet(), 1);
    let short = cpu
        .respond(Ts(0), &request(&behavior(), 0))
        .0
        .unwrap()
        .usage;
    let long = cpu
        .respond(Ts(0), &request(&behavior(), 2))
        .0
        .unwrap()
        .usage;
    assert!(long.input > short.input);
    assert_eq!(short.cached_input, None);
}

#[test]
fn repeated_prefixes_hit_the_cache_within_its_ttl() {
    let cpu = FakeCpu::new(
        spec(CacheKind::Explicit {
            ttl: Dur::from_mins(5),
        }),
        quiet(),
        1,
    );
    let req = request(&behavior(), 1);
    let cold = cpu.respond(Ts(0), &req).0.unwrap().usage;
    assert_eq!(cold.cached_input, Some(0));
    let warm = cpu.respond(Ts(1_000), &req).0.unwrap().usage;
    assert_eq!(warm.cached_input, Some(warm.input));
    let expired = cpu.respond(Ts(1_000 + 360_000), &req).0.unwrap().usage;
    assert_eq!(expired.cached_input, Some(0));
}

#[test]
fn latency_follows_speed_and_output() {
    let cpu = FakeCpu::new(spec(CacheKind::None), quiet(), 1);
    let (_, short) = cpu.respond(
        Ts(0),
        &request(
            &[Instr::Exit {
                out: 100,
                implicit: true,
            }],
            0,
        ),
    );
    let (_, long) = cpu.respond(
        Ts(0),
        &request(
            &[Instr::Exit {
                out: 200,
                implicit: true,
            }],
            0,
        ),
    );
    assert!(short >= Dur(2_300), "{short:?}");
    assert!(long > short);
}

#[test]
fn the_same_seed_gives_the_same_latencies() {
    let run = |seed| {
        let cpu = FakeCpu::new(spec(CacheKind::None), FakeProfile::default(), seed);
        (0..5)
            .map(|_| cpu.respond(Ts(0), &request(&behavior(), 0)).1)
            .collect::<Vec<Dur>>()
    };
    assert_eq!(run(9), run(9));
    assert_ne!(run(9), run(10));
}

#[test]
fn injected_failures_and_outages_surface_as_errors() {
    let failing = FakeCpu::new(
        spec(CacheKind::None),
        FakeProfile {
            failure_rate: 1.0,
            ..quiet()
        },
        1,
    );
    assert_eq!(
        failing.respond(Ts(0), &request(&behavior(), 0)).0,
        Err(CpuError::Transient { retry_after: None })
    );
    let outage = FakeProfile {
        outages: vec![Outage {
            start: Ts(100),
            end: Ts(200),
        }],
        ..quiet()
    };
    let cpu = FakeCpu::new(spec(CacheKind::None), outage, 1);
    assert_eq!(
        cpu.respond(Ts(150), &request(&behavior(), 0)).0,
        Err(CpuError::Unavailable)
    );
    assert!(cpu.respond(Ts(200), &request(&behavior(), 0)).0.is_ok());
}

#[test]
fn the_async_interface_answers_like_the_sync_one() {
    let cpu = FakeCpu::new(spec(CacheKind::None), quiet(), 1);
    let response =
        pollster::block_on(grusmi_hal::fold(cpu.generate(request(&behavior(), 0)))).unwrap();
    assert_eq!(response.tool_calls.len(), 2);
}

#[test]
fn draws_depend_on_the_job_not_on_the_call_order() {
    let first = request(
        &[Instr::Exit {
            out: 100,
            implicit: true,
        }],
        0,
    );
    let second = request(
        &[Instr::Exit {
            out: 200,
            implicit: true,
        }],
        0,
    );
    let forward = FakeCpu::new(spec(CacheKind::None), FakeProfile::default(), 3);
    let backward = FakeCpu::new(spec(CacheKind::None), FakeProfile::default(), 3);
    let a = forward.respond(Ts(0), &first).1;
    let b = forward.respond(Ts(0), &second).1;
    let b_first = backward.respond(Ts(0), &second).1;
    let a_second = backward.respond(Ts(0), &first).1;
    assert_eq!((a, b), (a_second, b_first));
}

#[test]
fn retries_of_the_same_turn_draw_again() {
    let flaky = FakeCpu::new(
        spec(CacheKind::None),
        FakeProfile {
            failure_rate: 0.5,
            ..quiet()
        },
        1,
    );
    let outcomes: Vec<bool> = (0..20)
        .map(|_| flaky.respond(Ts(0), &request(&behavior(), 0)).0.is_ok())
        .collect();
    assert!(
        outcomes.contains(&true) && outcomes.contains(&false),
        "{outcomes:?}"
    );
}

fn instruction_request(instrs: &[Instr], user: &str) -> CpuRequest {
    CpuRequest {
        messages: vec![
            Message::system(encode_behavior(instrs)),
            Message::user(user),
        ],
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    }
}

fn answer(contains: &str, result: &str) -> Instr {
    Instr::Answer {
        contains: contains.to_owned(),
        result: result.to_owned(),
        out: 5,
    }
}

#[test]
fn answer_matches_the_first_user_message() {
    let cpu = FakeCpu::new(spec(CacheKind::None), quiet(), 1);
    let instrs = [answer("Line 4.", "bug")];
    let response = cpu
        .respond(
            Ts(0),
            &instruction_request(&instrs, "Program p.\nLine 4.\nInstruction: x"),
        )
        .0
        .unwrap();
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].name, SYS_EXIT);
    assert_eq!(response.tool_calls[0].arguments, json!({ "result": "bug" }));
    assert_eq!(response.finish, Finish::ToolCalls);
    assert_eq!(response.usage.output, 5);
}

#[test]
fn the_first_matching_answer_wins() {
    let cpu = FakeCpu::new(spec(CacheKind::None), quiet(), 1);
    let instrs = [answer("Question:", "first"), answer("Question:", "second")];
    let response = cpu
        .respond(Ts(0), &instruction_request(&instrs, "Question: what"))
        .0
        .unwrap();
    assert_eq!(
        response.tool_calls[0].arguments,
        json!({ "result": "first" })
    );
}

#[test]
fn without_a_matching_answer_the_script_runs_as_before() {
    let cpu = FakeCpu::new(spec(CacheKind::None), quiet(), 1);
    let mut instrs = behavior();
    instrs.insert(0, answer("never present", "x"));
    let response = cpu.respond(Ts(0), &request(&instrs, 0)).0.unwrap();
    assert_eq!(response.tool_calls.len(), 2);
    assert_eq!(response.tool_calls[0].name, "fs.read");
}

#[test]
fn answers_survive_encode_and_decode() {
    let instrs = vec![answer("Line 4.", "bug"), Instr::AskHuman { out: 1 }];
    assert_eq!(decode_behavior(&encode_behavior(&instrs)), Some(instrs));
}
