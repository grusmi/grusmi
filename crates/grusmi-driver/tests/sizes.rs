mod support;

use std::sync::Arc;

use grusmi_abi::device::Manifest;
use grusmi_abi::{Confidentiality, CpuRequest, CpuResponse, Finish, Message, ToolCall, Usage};
use grusmi_driver::{RemoteCore, connect, serve_core};
use grusmi_hal::{
    ARGUMENTS_LIMIT, BoxFuture, CoreDriver, CoreEvent, CoreStream, DeviceCall, DeviceDriver,
    Driver, DriverError, TEXT_LIMIT, TEXT_PIECE, core_manifest, fold, stream_of,
};
use serde_json::{Value, json};
use support::{Transport, socketpair};
use tokio_stream::StreamExt;

const MIB: usize = 1024 * 1024;
const ENVELOPE: usize = 8 * 1024;

struct Speaker {
    text: String,
    calls: Vec<ToolCall>,
}

impl Driver for Speaker {
    fn describe(&self) -> Manifest {
        core_manifest("speaker")
    }
}

impl CoreDriver for Speaker {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        let heard = request.messages.iter().filter_map(|message| {
            let text = message.text.as_ref()?;
            u64::try_from(text.len()).ok()
        });
        stream_of(Ok(CpuResponse {
            text: Some(self.text.clone()).filter(|text| !text.is_empty()),
            tool_calls: self.calls.clone(),
            finish: Finish::Stop,
            usage: Usage {
                input: heard.sum(),
                output: 0,
                cached_input: None,
                cache_written: None,
            },
            echo: None,
        }))
    }
}

struct Echo;

impl Driver for Echo {
    fn describe(&self) -> Manifest {
        Manifest {
            class: grusmi_abi::device::DriverClass::Device,
            ..core_manifest("echo")
        }
    }
}

impl DeviceDriver for Echo {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        let wanted = call.arguments.get("answer").and_then(Value::as_u64);
        let size = wanted.map_or(call.arguments.to_string().len(), |size| size as usize);
        Box::pin(async move { Ok("e".repeat(size)) })
    }
}

fn asking(text: String) -> CpuRequest {
    CpuRequest {
        messages: vec![Message::user(text)],
        tools: Vec::new(),
        output: None,
        ..support::request()
    }
}

fn calling(arguments: Value) -> DeviceCall {
    DeviceCall {
        op: "echo.say".to_owned(),
        arguments,
        idempotency_key: Some("k".repeat(100)),
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    }
}

fn is_too_large(answer: &Result<String, DriverError>) -> bool {
    matches!(answer, Err(DriverError::Permanent { reason }) if reason.starts_with("EMSGSIZE: "))
}

#[tokio::test]
async fn the_longest_text_travels_in_bounded_pieces() {
    let text = format!("a{}", "ñ".repeat((TEXT_LIMIT - 1) / 2));
    let speaker = Speaker {
        text: text.clone(),
        calls: Vec::new(),
    };
    let (server, client) = socketpair();
    tokio::spawn(serve_core(Arc::new(speaker), server));
    let remote = RemoteCore::open(connect(client).await.unwrap())
        .await
        .unwrap();
    let mut events = remote.generate(asking("hi".to_owned()));
    let mut heard = String::new();
    while let Some(event) = events.next().await {
        if let CoreEvent::Text(piece) = event.unwrap() {
            assert!(piece.len() <= TEXT_PIECE, "{}", piece.len());
            heard.push_str(&piece);
        }
    }
    assert!(heard == text, "{} of {} bytes", heard.len(), text.len());
}

#[tokio::test]
async fn a_large_context_reaches_the_driver() {
    let speaker = Speaker {
        text: "ok".to_owned(),
        calls: Vec::new(),
    };
    let core = support::core(Transport::Grpc, Arc::new(speaker)).await;
    let answer = fold(core.generate(asking("x".repeat(20 * MIB)))).await;
    assert_eq!(answer.unwrap().usage.input, 20 * MIB as u64);
}

#[tokio::test]
async fn the_largest_arguments_travel_both_ways() {
    let arguments = json!({ "content": "x".repeat(ARGUMENTS_LIMIT - ENVELOPE) });
    let call = ToolCall {
        id: "c1".to_owned(),
        name: "fs.write".to_owned(),
        arguments: arguments.clone(),
    };
    let speaker = Speaker {
        text: String::new(),
        calls: vec![call.clone()],
    };
    let core = support::core(Transport::Grpc, Arc::new(speaker)).await;
    let answer = fold(core.generate(asking("hi".to_owned()))).await.unwrap();
    assert!(answer.tool_calls == [call]);

    let device = support::device(Transport::Grpc, Arc::new(Echo)).await;
    let echoed = device.call(&calling(arguments.clone())).await.unwrap();
    assert_eq!(echoed.len(), arguments.to_string().len());
}

#[tokio::test]
async fn a_message_over_its_limit_says_so_and_the_driver_goes_on() {
    let device = support::device(Transport::Grpc, Arc::new(Echo)).await;
    let large = json!({ "content": "x".repeat(6 * MIB) });
    let answer = device.call(&calling(large)).await;
    assert!(is_too_large(&answer), "{:?}", answer.err());
    let answer = device.call(&calling(json!({ "answer": 6 * MIB }))).await;
    assert!(is_too_large(&answer), "{:?}", answer.err());
    let answer = device.call(&calling(json!({ "answer": 2 }))).await;
    assert_eq!(answer, Ok("ee".to_owned()));
}
