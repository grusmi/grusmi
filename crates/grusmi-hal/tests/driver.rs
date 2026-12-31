use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use grusmi_abi::device::{DriverClass, Manifest};
use grusmi_abi::{CpuError, CpuResponse, Dur, Finish, ToolCall, Usage};
use grusmi_hal::{
    ARGUMENTS_LIMIT, CoreEvent, CoreStream, Driver, DriverError, NESTING_LIMIT, core_manifest,
    fold, json_cost, stream_from, stream_of,
};
use serde_json::{Value, json};
use tokio_stream::StreamExt;

fn stream(events: Vec<Result<CoreEvent, DriverError>>) -> CoreStream {
    Box::pin(tokio_stream::iter(events))
}

fn call(id: &str) -> ToolCall {
    ToolCall {
        id: id.to_owned(),
        name: "fs.read".to_owned(),
        arguments: json!({ "path": id }),
    }
}

#[tokio::test]
async fn fold_concatenates_text_in_order() {
    let response = fold(stream(vec![
        Ok(CoreEvent::Text("Hel".to_owned())),
        Ok(CoreEvent::Text("lo, ".to_owned())),
        Ok(CoreEvent::Text("wörld".to_owned())),
        Ok(CoreEvent::Finish(Finish::Stop)),
    ]))
    .await
    .unwrap();
    assert_eq!(response.text.as_deref(), Some("Hello, wörld"));
    assert_eq!(response.finish, Finish::Stop);
    assert!(response.tool_calls.is_empty());
    assert_eq!(response.usage, Usage::default());
}

#[tokio::test]
async fn repeated_identifiers_of_calls_become_distinct() {
    let ids = ["a", "a", "a_2", "", "a", ""];
    let events = ids.iter().map(|id| Ok(CoreEvent::ToolCall(call(id))));
    let end = [Ok(CoreEvent::Finish(Finish::ToolCalls))];
    let response = fold(stream(events.chain(end).collect())).await.unwrap();
    let (named, paths): (Vec<&str>, Vec<&str>) = response
        .tool_calls
        .iter()
        .map(|call| (call.id.as_str(), call.arguments["path"].as_str().unwrap()))
        .unzip();
    assert_eq!(named, ["a", "a_3", "a_2", "", "a_4", "_2"]);
    assert_eq!(paths, ids);
}

#[tokio::test]
async fn fold_without_text_has_none() {
    let response = fold(stream(vec![Ok(CoreEvent::Finish(Finish::Stop))]))
        .await
        .unwrap();
    assert_eq!(response.text, None);
}

#[tokio::test]
async fn fold_collects_tool_calls() {
    let response = fold(stream(vec![
        Ok(CoreEvent::ToolCall(call("a"))),
        Ok(CoreEvent::Text("thinking".to_owned())),
        Ok(CoreEvent::ToolCall(call("b"))),
        Ok(CoreEvent::Finish(Finish::ToolCalls)),
    ]))
    .await
    .unwrap();
    assert_eq!(response.tool_calls, vec![call("a"), call("b")]);
    assert_eq!(response.finish, Finish::ToolCalls);
}

#[tokio::test]
async fn fold_takes_the_last_usage_and_ignores_quota() {
    let first = Usage {
        input: 1,
        output: 1,
        cached_input: None,
        cache_written: None,
    };
    let last = Usage {
        input: 10,
        output: 5,
        cached_input: Some(2),
        cache_written: None,
    };
    let response = fold(stream(vec![
        Ok(CoreEvent::Usage(first)),
        Ok(CoreEvent::Quota(900)),
        Ok(CoreEvent::Usage(last)),
        Ok(CoreEvent::Finish(Finish::Length)),
    ]))
    .await
    .unwrap();
    assert_eq!(response.usage, last);
    assert_eq!(response.finish, Finish::Length);
}

fn repeated(event: CoreEvent, times: usize) -> (CoreStream, Arc<AtomicUsize>) {
    let given = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&given);
    let events = std::iter::repeat_with(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(event.clone())
    });
    (Box::pin(tokio_stream::iter(events.take(times))), given)
}

#[tokio::test]
async fn an_answer_without_end_is_refused_before_it_fills_the_memory() {
    let mebibyte = 1024 * 1024;
    let heavy = |size: usize| ToolCall {
        arguments: json!({ "content": "x".repeat(size) }),
        ..call("a")
    };
    let table = [
        (CoreEvent::Text("x".repeat(mebibyte)), 17),
        (CoreEvent::ToolCall(heavy(mebibyte)), 4),
        (CoreEvent::ToolCall(call("a")), 257),
        (CoreEvent::Text(String::new()), 1_000_001),
        (CoreEvent::Quota(1), 1_000_001),
    ];
    for (event, most) in table {
        let (events, given) = repeated(event, most + 8);
        let refused = fold(events).await;
        let Err(CpuError::Permanent { reason }) = refused else {
            panic!("{most}: accepted");
        };
        assert!(reason.starts_with("EMSGSIZE: "), "{reason}");
        assert!(given.load(Ordering::SeqCst) <= most, "{most}: {reason}");
    }
}

fn nested(levels: usize) -> Value {
    (0..levels).fold(json!("x"), |inside, level| {
        if level % 2 == 0 {
            json!([inside])
        } else {
            json!({ "inside": inside })
        }
    })
}

#[tokio::test]
async fn arguments_nested_beyond_what_the_log_reads_back_are_refused() {
    let nesting = |levels: usize| {
        let deep = ToolCall {
            arguments: nested(levels),
            ..call("a")
        };
        fold(stream(vec![
            Ok(CoreEvent::ToolCall(deep)),
            Ok(CoreEvent::Finish(Finish::ToolCalls)),
        ]))
    };
    assert!(nesting(NESTING_LIMIT).await.is_ok());
    let refused = nesting(NESTING_LIMIT + 1).await;
    let Err(CpuError::Permanent { reason }) = refused else {
        panic!("accepted");
    };
    assert!(reason.starts_with("EMSGSIZE: "), "{reason}");
}

#[test]
fn small_containers_cost_what_they_take_once_parsed() {
    assert_eq!(json_cost(r#""{[,\"{[,""#), r#""{[,\"{[,""#.len());
    let objects = format!("[{}]", vec![r#"{"":0}"#; 7_000].join(","));
    assert!(json_cost(&objects) > ARGUMENTS_LIMIT, "{}", objects.len());
    let numbers = format!("[{}]", vec!["0"; 7_000].join(","));
    assert!(json_cost(&numbers) < ARGUMENTS_LIMIT);
}

#[tokio::test]
async fn an_answer_at_the_limit_is_accepted() {
    let events = (0..16).map(|_| Ok(CoreEvent::Text("x".repeat(1024 * 1024))));
    let calls = (0..256).map(|index| Ok(CoreEvent::ToolCall(call(&index.to_string()))));
    let end = [Ok(CoreEvent::Finish(Finish::Stop))];
    let response = fold(stream(events.chain(end.clone()).collect()))
        .await
        .unwrap();
    assert_eq!(response.text.unwrap().len(), 16 * 1024 * 1024);
    let response = fold(stream(calls.chain(end).collect())).await.unwrap();
    assert_eq!(response.tool_calls.len(), 256);
}

#[tokio::test]
async fn fold_requires_a_finish() {
    let error = fold(stream(vec![Ok(CoreEvent::Text("cut".to_owned()))]))
        .await
        .unwrap_err();
    assert_eq!(error, CpuError::Transient { retry_after: None });
    let empty = fold(stream(Vec::new())).await.unwrap_err();
    assert_eq!(empty, CpuError::Transient { retry_after: None });
}

#[tokio::test]
async fn fold_stops_at_the_first_error() {
    let error = fold(stream(vec![
        Ok(CoreEvent::Text("partial".to_owned())),
        Err(DriverError::Transient {
            retry_after: Some(Dur::from_secs(3)),
        }),
        Ok(CoreEvent::Finish(Finish::Stop)),
    ]))
    .await
    .unwrap_err();
    assert_eq!(
        error,
        CpuError::Transient {
            retry_after: Some(Dur::from_secs(3))
        }
    );
    let unavailable = fold(stream(vec![Err(DriverError::Unavailable)]))
        .await
        .unwrap_err();
    assert_eq!(unavailable, CpuError::Unavailable);
    let permanent = fold(stream(vec![Err(DriverError::Permanent {
        reason: "bad key".to_owned(),
    })]))
    .await
    .unwrap_err();
    assert_eq!(
        permanent,
        CpuError::Permanent {
            reason: "bad key".to_owned()
        }
    );
}

#[tokio::test]
async fn fold_stops_reading_at_the_finish() {
    let mut events: Vec<Result<CoreEvent, DriverError>> = vec![
        Ok(CoreEvent::Text("done".to_owned())),
        Ok(CoreEvent::Finish(Finish::Stop)),
    ];
    events.push(Ok(CoreEvent::Text("late".to_owned())));
    let response: CpuResponse = fold(stream(events)).await.unwrap();
    assert_eq!(response.text.as_deref(), Some("done"));
}

#[test]
fn abi_mismatch_becomes_a_permanent_cpu_error_with_both_lists() {
    let error = CpuError::from(DriverError::AbiMismatch {
        ours: vec![1],
        theirs: vec![2, 3],
    });
    let CpuError::Permanent { reason } = error else {
        panic!("expected a permanent error");
    };
    assert!(reason.contains("[1]"), "{reason}");
    assert!(reason.contains("[2, 3]"), "{reason}");
}

#[test]
fn the_other_driver_errors_become_readable_permanent_errors() {
    let interface = CpuError::from(DriverError::InterfaceMismatch {
        ours: "aaaa".to_owned(),
        theirs: "bbbb".to_owned(),
    });
    let CpuError::Permanent { reason } = interface else {
        panic!("expected a permanent error");
    };
    assert!(
        reason.contains("aaaa") && reason.contains("bbbb"),
        "{reason}"
    );
    let unknown = CpuError::from(DriverError::UnknownOperation {
        op: "fs.nope".to_owned(),
    });
    let CpuError::Permanent { reason } = unknown else {
        panic!("expected a permanent error");
    };
    assert!(reason.contains("fs.nope"), "{reason}");
}

#[test]
fn driver_errors_round_trip_through_json() {
    let errors = [
        DriverError::Transient { retry_after: None },
        DriverError::Transient {
            retry_after: Some(Dur::from_secs(2)),
        },
        DriverError::Permanent {
            reason: "no ñ".to_owned(),
        },
        DriverError::Unavailable,
        DriverError::AbiMismatch {
            ours: vec![1],
            theirs: vec![2],
        },
        DriverError::InterfaceMismatch {
            ours: "a".to_owned(),
            theirs: "b".to_owned(),
        },
        DriverError::UnknownOperation {
            op: "x.y".to_owned(),
        },
    ];
    for error in errors {
        let text = serde_json::to_string(&error).unwrap();
        assert_eq!(serde_json::from_str::<DriverError>(&text).unwrap(), error);
    }
}

struct Bare;

impl Driver for Bare {
    fn describe(&self) -> Manifest {
        Manifest {
            driver: "bare".to_owned(),
            version: 1,
            class: DriverClass::Device,
            abi: vec![1],
            flags: Vec::new(),
            ops: Vec::new(),
        }
    }
}

#[tokio::test]
async fn a_bare_driver_has_default_lifecycle_methods() {
    let driver = Bare;
    assert!(
        driver
            .configure(&BTreeMap::new(), &BTreeMap::new())
            .await
            .is_ok()
    );
    assert!(driver.probe().await);
    driver.shutdown().await;
}

#[tokio::test]
async fn a_core_stream_can_be_consumed_item_by_item() {
    let mut events = stream(vec![
        Ok(CoreEvent::Text("a".to_owned())),
        Ok(CoreEvent::Finish(Finish::Stop)),
    ]);
    assert!(matches!(events.next().await, Some(Ok(CoreEvent::Text(_)))));
    assert!(matches!(
        events.next().await,
        Some(Ok(CoreEvent::Finish(Finish::Stop)))
    ));
    assert!(events.next().await.is_none());
}

fn full_response() -> CpuResponse {
    CpuResponse {
        text: Some("answer ✓".to_owned()),
        tool_calls: vec![call("a"), call("b")],
        finish: Finish::ToolCalls,
        usage: Usage {
            input: 7,
            output: 3,
            cached_input: Some(1),
            cache_written: None,
        },
        echo: None,
    }
}

#[tokio::test]
async fn a_response_survives_stream_and_fold() {
    let response = full_response();
    assert_eq!(
        fold(stream_of(Ok(response.clone()))).await.unwrap(),
        response
    );
    let bare = CpuResponse {
        text: None,
        tool_calls: Vec::new(),
        finish: Finish::Stop,
        usage: Usage::default(),
        echo: None,
    };
    assert_eq!(fold(stream_of(Ok(bare.clone()))).await.unwrap(), bare);
    let empty = CpuResponse {
        text: Some(String::new()),
        ..bare
    };
    assert_eq!(fold(stream_of(Ok(empty.clone()))).await.unwrap(), empty);
}

#[tokio::test]
async fn a_response_stream_ends_with_the_finish() {
    let mut events = stream_of(Ok(full_response()));
    let mut last = None;
    while let Some(event) = events.next().await {
        last = Some(event.unwrap());
    }
    assert_eq!(last, Some(CoreEvent::Finish(Finish::ToolCalls)));
}

#[tokio::test]
async fn a_failed_result_is_a_single_error_event() {
    let mut events = stream_of(Err(CpuError::Unavailable));
    assert_eq!(events.next().await, Some(Err(DriverError::Unavailable)));
    assert!(events.next().await.is_none());
    assert_eq!(
        fold(stream_of(Err(CpuError::Permanent {
            reason: "x".to_owned()
        })))
        .await,
        Err(CpuError::Permanent {
            reason: "x".to_owned()
        })
    );
}

#[tokio::test]
async fn a_stream_from_a_future_waits_for_it() {
    let response = full_response();
    let expected = response.clone();
    let events = stream_from(async move {
        tokio::task::yield_now().await;
        Ok(response)
    });
    assert_eq!(fold(events).await.unwrap(), expected);
}

#[tokio::test]
async fn a_stream_from_a_pending_future_never_ends() {
    let mut events = stream_from(std::future::pending());
    let waited = tokio::time::timeout(std::time::Duration::from_millis(30), events.next()).await;
    assert!(waited.is_err());
}

#[test]
fn a_cpu_error_becomes_a_driver_error_and_back() {
    for error in [
        CpuError::Transient {
            retry_after: Some(Dur::from_secs(1)),
        },
        CpuError::Transient { retry_after: None },
        CpuError::Permanent {
            reason: "r".to_owned(),
        },
        CpuError::PromptTooLong {
            reason: "r".to_owned(),
        },
        CpuError::Unavailable,
    ] {
        assert_eq!(CpuError::from(DriverError::from(error.clone())), error);
    }
}

#[test]
fn a_core_manifest_declares_the_core_class_and_revision_one() {
    let manifest = core_manifest("openai");
    assert_eq!(manifest.driver, "openai");
    assert_eq!(manifest.class, DriverClass::Core);
    assert_eq!(manifest.abi, vec![1]);
    assert!(manifest.ops.is_empty());
}
