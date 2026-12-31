mod support;

use std::sync::Arc;

use grusmi_abi::{
    CpuRequest, Dur, Finish, Message, OutputSchema, Schema, ToolCall, ToolSpec, Usage,
};
use grusmi_driver_openai::OpenAi;
use grusmi_egress::ProxyHandle;
use grusmi_hal::{CoreDriver, CoreEvent, Driver, DriverError};
use serde_json::{Value, json};
use support::egress::{FakeNetwork, PUBLIC};
use support::strict::Strict;
use support::{PATIENCE, request, secret, settings, unconfigured};
use tokio::time::timeout;
use tokio_stream::StreamExt;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn openai(model: &str, respond: impl wiremock::Respond + 'static) -> Fixture {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(respond)
        .mount(&server)
        .await;
    let network = FakeNetwork::to(*server.address()).answering(&[PUBLIC]);
    let (driver, proxy) = unconfigured(network, &["api.openai.com:80"]);
    let mut settings = settings("http://api.openai.com/v1");
    settings.insert("model".to_owned(), model.to_owned());
    driver
        .configure(&settings, &secret("hunter2"))
        .await
        .unwrap();
    Fixture {
        driver,
        server,
        _proxy: proxy,
    }
}

struct Fixture {
    driver: Arc<OpenAi>,
    server: MockServer,
    _proxy: ProxyHandle,
}

impl Fixture {
    async fn invoke(&self, request: CpuRequest) -> Result<Vec<CoreEvent>, DriverError> {
        let mut stream = self.driver.generate(request);
        let mut events = Vec::new();
        while let Some(event) = timeout(PATIENCE, stream.next()).await.unwrap() {
            events.push(event?);
        }
        Ok(events)
    }

    async fn sent(&self) -> Vec<Value> {
        let received = self.server.received_requests().await.unwrap();
        received
            .iter()
            .map(|request| request.body_json().unwrap())
            .collect()
    }

    async fn refusal(&self, request: CpuRequest) -> String {
        match self.invoke(request).await {
            Err(DriverError::Permanent { reason }) => reason,
            other => panic!("{other:?}"),
        }
    }
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: "a tool".to_owned(),
        parameters: json!({ "type": "object", "properties": {} }),
    }
}

fn agent() -> CpuRequest {
    let asked = Message::assistant(
        None,
        vec![ToolCall {
            id: "call_old".to_owned(),
            name: "mail.send".to_owned(),
            arguments: json!({}),
        }],
    );
    CpuRequest {
        messages: vec![
            Message::user("fix it"),
            asked,
            Message::tool("call_old", "sent"),
        ],
        tools: vec![tool("fs.read")],
        max_tokens: Some(64),
        ..request()
    }
}

fn called(events: &[CoreEvent]) -> &str {
    events
        .iter()
        .find_map(|event| match event {
            CoreEvent::ToolCall(call) => Some(call.name.as_str()),
            _ => None,
        })
        .expect("a tool call")
}

#[tokio::test]
async fn an_agent_calls_a_tool_whose_name_has_a_dot() {
    let fixture = openai("gpt-6-luna", Strict).await;
    let events = fixture.invoke(agent()).await.unwrap();
    assert_eq!(called(&events), "fs.read");
    let sent = fixture.sent().await;
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].get("reasoning_effort"), None);
    assert_eq!(sent[1]["reasoning_effort"], "none");
    assert_eq!(sent[1]["tools"][0]["function"]["name"], "fs_read");
    assert_eq!(
        sent[1]["messages"][1]["tool_calls"][0]["function"]["name"],
        "mail_send"
    );
}

#[tokio::test]
async fn what_the_server_asked_once_is_remembered_only_for_tools() {
    let fixture = openai("gpt-6-luna", Strict).await;
    fixture.invoke(agent()).await.unwrap();
    fixture.invoke(agent()).await.unwrap();
    fixture.invoke(request()).await.unwrap();
    let sent = fixture.sent().await;
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[2]["reasoning_effort"], "none");
    assert_eq!(sent[3].get("reasoning_effort"), None);
}

#[tokio::test]
async fn a_model_that_cannot_call_tools_here_says_what_to_do() {
    let fixture = openai("gpt-6-astra", Strict).await;
    let reason = fixture.refusal(agent()).await;
    assert!(reason.contains("choose another `model`"), "{reason}");
    assert_eq!(fixture.sent().await.len(), 2);
}

#[tokio::test]
async fn a_typed_step_is_accepted_in_strict_mode() {
    let fixture = openai("gpt-6-luna", Strict).await;
    let request = CpuRequest {
        output: Some(OutputSchema::ending(&Schema::OneOf(vec!["yes".to_owned()]))),
        max_tokens: Some(64),
        ..request()
    };
    let events = fixture.invoke(request).await.unwrap();
    assert!(events.contains(&CoreEvent::Text("done".to_owned())));
    let usage = Usage {
        input: 20,
        output: 9,
        cached_input: Some(4),
        cache_written: Some(6),
    };
    assert!(events.contains(&CoreEvent::Usage(usage)), "{events:?}");
}

#[tokio::test]
async fn a_refusal_of_the_model_reaches_the_program_as_text() {
    let body = json!({ "choices": [{
        "finish_reason": "stop",
        "message": { "content": null, "refusal": "I will not" }
    }] });
    let answer = ResponseTemplate::new(200).set_body_json(body);
    let fixture = openai("gpt-6-luna", answer).await;
    let events = fixture.invoke(request()).await.unwrap();
    assert_eq!(events[0], CoreEvent::Text("I will not".to_owned()));
}

fn error(status: u16, kind: &str, code: Option<&str>, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": { "message": message, "type": kind, "param": null, "code": code }
    }))
}

#[tokio::test]
async fn an_exhausted_quota_is_not_tried_again() {
    for (kind, code) in [
        ("insufficient_quota", "insufficient_quota"),
        ("insufficient_quota", "credit_balance_exhausted"),
        ("requests", "project_spend_limit_exceeded"),
    ] {
        let message = "You have no credits remaining. Add credits to continue using the API at \
                       https://platform.openai.com/settings/organization/billing/.";
        let answer = error(429, kind, Some(code), message);
        let fixture = openai("gpt-6-luna", answer).await;
        let reason = fixture.refusal(request()).await;
        assert!(reason.contains("billing"), "{reason}");
    }
}

#[tokio::test]
async fn a_rate_limit_is_tried_again() {
    let message = "Rate limit reached for gpt-6-luna in organization org-EXAMPLE on requests per min \
                   (RPM): Limit 10, Used 10, Requested 1. Please try again in 2.148s.";
    let answer = error(429, "requests", Some("rate_limit_exceeded"), message)
        .insert_header("retry-after", "2");
    let fixture = openai("gpt-6-luna", answer).await;
    let ended = fixture.invoke(request()).await;
    assert!(
        matches!(
            ended,
            Err(DriverError::Transient {
                retry_after: Some(_)
            })
        ),
        "{ended:?}"
    );
}

#[tokio::test]
async fn a_refused_key_is_never_repeated() {
    let answer = error(
        401,
        "invalid_request_error",
        Some("invalid_api_key"),
        "Incorrect API key provided: sk-proj-abc***wxyz.",
    );
    let fixture = openai("gpt-6-luna", answer).await;
    let reason = fixture.refusal(request()).await;
    assert!(reason.contains("secret"), "{reason}");
    assert!(!reason.contains("wxyz"), "{reason}");
}

#[tokio::test]
async fn an_unknown_model_says_which_setting_to_check() {
    let answer = error(
        404,
        "invalid_request_error",
        Some("model_not_found"),
        "The model `no-such-model` does not exist or you do not have access to it.",
    );
    let fixture = openai("no-such-model", answer).await;
    let reason = fixture.refusal(request()).await;
    assert!(reason.contains("the `model` setting"), "{reason}");
}

#[tokio::test]
async fn a_full_context_asks_for_a_smaller_prompt() {
    let answer = error(
        400,
        "invalid_request_error",
        Some("context_length_exceeded"),
        "This model's maximum context length is 8 tokens.",
    );
    let fixture = openai("gpt-6-luna", answer).await;
    let ended = fixture.invoke(request()).await;
    assert!(
        matches!(ended, Err(DriverError::PromptTooLong { .. })),
        "{ended:?}"
    );
}

#[tokio::test]
async fn a_rate_limit_without_a_header_waits_what_the_message_says() {
    for (wait, expected) in [("2.148s", 2148), ("665ms", 665), ("1m30s", 90_000)] {
        let message = format!("Rate limit reached. Please try again in {wait}. Visit the page.");
        let answer = error(429, "requests", Some("rate_limit_exceeded"), &message);
        let fixture = openai("gpt-6-luna", answer).await;
        let retry_after = Some(Dur::from_millis(expected));
        assert_eq!(
            fixture.invoke(request()).await,
            Err(DriverError::Transient { retry_after }),
            "{wait}"
        );
    }
}

#[tokio::test]
async fn an_answer_cut_by_its_limit_says_so() {
    let body = json!({ "choices": [{ "finish_reason": "length", "message": { "content": "" } }] });
    let answer = ResponseTemplate::new(200).set_body_json(body);
    let fixture = openai("gpt-6-luna", answer).await;
    let events = fixture.invoke(request()).await.unwrap();
    assert_eq!(events.last(), Some(&CoreEvent::Finish(Finish::Length)));
}
