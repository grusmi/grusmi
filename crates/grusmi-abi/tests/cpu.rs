use grusmi_abi::{
    CacheHint, CacheKind, CoreId, CoreSize, CoreSpec, Cost, CpuRequest, CpuResponse, Dur, Feature,
    Finish, Message, PROGRAM_SYSCALLS, Prefer, SYS_ACQUIRE, SYS_CLONE, SYS_CLOSE, SYS_EXIT,
    SYS_MEM_READ, SYS_MEM_WRITE, SYS_PIPE, SYS_RECV, SYS_RELEASE, SYS_REQUEST_HUMAN, SYS_SEND,
    SYS_WAIT, ToolCall, Usage, has_syscall_prefix, is_syscall, syscall_specs,
};
use serde_json::json;

fn spec() -> CoreSpec {
    CoreSpec {
        id: CoreId::new("c1"),
        family: "fake".to_owned(),
        features: vec![Feature::new("tools"), Feature::new("vision")],
        context_window: 128_000,
        max_output_tokens: None,
        cost: Cost {
            input: 3.0,
            output: 15.0,
            cached_input: 0.3,
            cache_write: None,
        },
        concurrency: 2,
        tokens_per_minute: None,
        speed_tps: 80.0,
        cache: CacheKind::Explicit {
            ttl: Dur::from_mins(5),
        },
        size: CoreSize::Small,
        max_confidentiality: grusmi_abi::Confidentiality::Confidential,
    }
}

#[test]
fn prices_uncached_cached_and_output_tokens() {
    let usage = Usage {
        input: 1_000_000,
        output: 100_000,
        cached_input: Some(400_000),
        cache_written: None,
    };
    let price = spec().cost.price(&usage);
    assert!((price - 3.42).abs() < 1e-9, "{price}");
}

#[test]
fn cached_tokens_never_exceed_input() {
    let usage = Usage {
        input: 10,
        output: 0,
        cached_input: Some(50),
        cache_written: None,
    };
    assert_eq!(usage.cached(), 10);
    assert_eq!(usage.uncached_input(), 0);
    assert_eq!(usage.total(), 10);
}

#[test]
fn a_total_of_tokens_stops_at_the_largest_count() {
    let usage = Usage {
        input: u64::MAX,
        output: 2,
        cached_input: None,
        cache_written: None,
    };
    assert_eq!(usage.total(), u64::MAX);
}

#[test]
fn cores_support_only_declared_features() {
    let core = spec();
    assert!(core.supports(&[]));
    assert!(core.supports(&[Feature::new("vision")]));
    assert!(!core.supports(&[Feature::new("audio")]));
}

#[test]
fn syscalls_are_exposed_as_reserved_tools() {
    let names: Vec<String> = syscall_specs().into_iter().map(|tool| tool.name).collect();
    assert_eq!(
        names,
        [
            SYS_EXIT,
            SYS_REQUEST_HUMAN,
            SYS_ACQUIRE,
            SYS_RELEASE,
            SYS_CLONE,
            SYS_WAIT,
            SYS_PIPE,
            SYS_CLOSE,
            SYS_SEND,
            SYS_RECV,
            SYS_MEM_READ,
            SYS_MEM_WRITE
        ]
    );
    assert!(names.iter().all(|name| is_syscall(name)));
    for name in ["sys_anything", "sys_admin.notify", "fs.read"] {
        assert!(!is_syscall(name), "{name}");
    }
}

#[test]
fn the_list_of_calls_is_the_one_the_kernel_offers() {
    let mut offered: Vec<String> = syscall_specs().into_iter().map(|tool| tool.name).collect();
    let mut listed: Vec<&str> = PROGRAM_SYSCALLS.to_vec();
    listed.push(SYS_EXIT);
    listed.sort_unstable();
    offered.sort_unstable();
    assert_eq!(listed, offered);
    assert!(has_syscall_prefix("sys_anything"));
    assert!(!has_syscall_prefix("sys.read"));
}

#[test]
fn cache_kinds_expose_their_ttl() {
    assert_eq!(CacheKind::None.ttl(), None);
    assert_eq!(spec().cache.ttl(), Some(Dur::from_mins(5)));
}

#[test]
fn core_specs_read_textual_ttls() {
    let json = json!({
        "id": "c1", "family": "fake", "features": ["tools", "vision"],
        "context_window": 128000,
        "cost": { "input": 3.0, "output": 15.0, "cached_input": 0.3 },
        "concurrency": 2, "tokens_per_minute": null, "speed_tps": 80.0,
        "cache": { "kind": "explicit", "ttl": "5m" },
        "max_confidentiality": "confidential"
    });
    let parsed: CoreSpec = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, spec());
}

#[test]
fn responses_round_trip_through_json() {
    let response = CpuResponse {
        text: None,
        tool_calls: vec![ToolCall {
            id: "call-0".to_owned(),
            name: "fs.read".to_owned(),
            arguments: json!({}),
        }],
        finish: Finish::ToolCalls,
        usage: Usage {
            input: 120,
            output: 30,
            cached_input: None,
            cache_written: None,
        },
        echo: None,
    };
    let text = serde_json::to_string(&response).unwrap();
    assert_eq!(
        serde_json::from_str::<CpuResponse>(&text).unwrap(),
        response
    );
}

#[test]
fn cache_kinds_reject_unknown_fields_and_bad_ttls() {
    let parse = |value| serde_json::from_value::<CacheKind>(value);
    assert_eq!(parse(json!({ "kind": "none" })).unwrap(), CacheKind::None);
    assert!(parse(json!({ "kind": "none", "foo": 1 })).is_err());
    assert!(parse(json!({ "kind": "none", "ttl": "5m" })).is_err());
    assert!(parse(json!({ "kind": "explicit" })).is_err());
    assert_eq!(
        serde_json::to_value(CacheKind::Implicit {
            ttl: Dur::from_mins(1)
        })
        .unwrap(),
        json!({ "kind": "implicit", "ttl": 60_000 })
    );
}

#[test]
fn the_feature_vocabulary_accepts_known_and_extension_names() {
    let known: Vec<Feature> = [
        "completion",
        "tools",
        "vision",
        "thinking",
        "embedding",
        "long_context",
        "classify",
        "structured_output",
        "x-audio",
    ]
    .into_iter()
    .map(Feature::new)
    .collect();
    assert_eq!(Feature::check(&known), Ok(()));
    assert_eq!(Feature::check(&[]), Ok(()));
}

#[test]
fn an_unknown_feature_is_rejected_with_the_valid_list() {
    let error = Feature::check(&[Feature::new("tools"), Feature::new("visoin")]).unwrap_err();
    assert_eq!(
        error,
        "unknown feature `visoin`; use one of completion, tools, vision, thinking, embedding, long_context, classify, structured_output or a name starting with x-"
    );
    assert!(Feature::check(&[Feature::new("x-")]).is_err());
    assert!(Feature::check(&[Feature::new("Tools")]).is_err());
}

#[test]
fn cores_are_small_unless_declared_large() {
    let mut value = serde_json::to_value(spec()).unwrap();
    assert_eq!(value["size"], json!("small"));
    value.as_object_mut().unwrap().remove("size");
    let parsed: CoreSpec = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(parsed.size, CoreSize::Small);
    value["size"] = json!("large");
    let parsed: CoreSpec = serde_json::from_value(value).unwrap();
    assert_eq!(parsed.size, CoreSize::Large);
}

#[test]
fn preferences_name_a_size_or_none_for_cheap() {
    assert_eq!(Prefer::Large.size(), Some(CoreSize::Large));
    assert_eq!(Prefer::Small.size(), Some(CoreSize::Small));
    assert_eq!(Prefer::Cheap.size(), None);
    assert_eq!(serde_json::to_value(Prefer::Cheap).unwrap(), json!("cheap"));
    assert_eq!(
        serde_json::from_value::<Prefer>(json!("large")).unwrap(),
        Prefer::Large
    );
    assert!(serde_json::from_value::<Prefer>(json!("huge")).is_err());
}

#[test]
fn a_prompt_that_is_too_long_has_its_own_error() {
    let error = grusmi_abi::CpuError::PromptTooLong {
        reason: "http 400".to_owned(),
    };
    let value = serde_json::to_value(&error).unwrap();
    assert_eq!(
        value,
        serde_json::json!({ "kind": "prompt_too_long", "reason": "http 400" })
    );
    assert_eq!(
        serde_json::from_value::<grusmi_abi::CpuError>(value).unwrap(),
        error
    );
}

#[test]
fn writing_a_cache_has_its_own_price() {
    let usage = Usage {
        input: 1_000_000,
        output: 0,
        cached_input: Some(400_000),
        cache_written: Some(500_000),
    };
    let mut cost = spec().cost;
    assert!((cost.price(&usage) - 1.92).abs() < 1e-9);
    cost.cache_write = Some(3.75);
    assert!((cost.price(&usage) - 2.295).abs() < 1e-9);
    let impossible = Usage {
        cache_written: Some(5_000_000),
        ..usage
    };
    assert_eq!(impossible.cache_written(), 600_000);
}

#[test]
fn a_cache_hint_does_not_change_the_digest_of_a_request() {
    let plain = CpuRequest {
        messages: vec![Message::user("go")],
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    };
    let mut hinted = plain.clone();
    hinted.cache_hints = vec![CacheHint { message_index: 0 }];
    assert_eq!(hinted.digest(), plain.digest());
}
