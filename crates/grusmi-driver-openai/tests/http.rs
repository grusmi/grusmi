mod support;

use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::{Dur, Finish, Usage};
use grusmi_driver_openai::OpenAi;
use grusmi_egress::ProxyHandle;
use grusmi_hal::{CoreDriver, CoreEvent, Driver, DriverError};
use serde_json::json;
use support::egress::web::Authority;
use support::egress::{Capture, FakeNetwork, PUBLIC};
use support::{
    PATIENCE, Provider, configured, end_events, request, secret, settings, text_event, unconfigured,
};
use tokio::time::timeout;
use tokio_stream::StreamExt;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TRANSIENT: DriverError = DriverError::Transient { retry_after: None };

async fn invoke(driver: &OpenAi) -> Result<Vec<CoreEvent>, DriverError> {
    let mut stream = driver.generate(request());
    let mut events = Vec::new();
    while let Some(event) = timeout(PATIENCE, stream.next()).await.unwrap() {
        events.push(event?);
    }
    Ok(events)
}

fn text(text: &str) -> CoreEvent {
    CoreEvent::Text(text.to_owned())
}

fn permanent(reason: &str) -> DriverError {
    DriverError::Permanent {
        reason: reason.to_owned(),
    }
}

async fn answering(template: ResponseTemplate) -> (Arc<OpenAi>, ProxyHandle, MockServer) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer hunter2"))
        .and(header("content-type", "application/json"))
        .and(body_partial_json(
            json!({ "model": support::MODEL, "stream": true }),
        ))
        .respond_with(template)
        .mount(&server)
        .await;
    let (driver, proxy) = configured(*server.address()).await;
    (driver, proxy, server)
}

#[tokio::test]
async fn the_first_fragment_arrives_before_the_last_is_sent() {
    let provider = Provider::streaming().await;
    let (driver, _proxy) = configured(provider.address).await;
    let mut stream = driver.generate(request());
    for word in ["one ", "two ", "three"] {
        provider.say(&text_event(word));
        let event = timeout(PATIENCE, stream.next()).await.unwrap();
        assert_eq!(event, Some(Ok(text(word))));
    }
    provider.say(&end_events());
    let usage = Usage {
        input: 12,
        output: 3,
        cached_input: None,
        cache_written: None,
    };
    for expected in [CoreEvent::Usage(usage), CoreEvent::Finish(Finish::Stop)] {
        let event = timeout(PATIENCE, stream.next()).await.unwrap();
        assert_eq!(event, Some(Ok(expected)));
    }
    assert_eq!(timeout(PATIENCE, stream.next()).await.unwrap(), None);
    let heads = provider.heads.lock().unwrap();
    assert!(heads[0].starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
    assert!(
        heads[0].contains("\r\nhost: model.test\r\n"),
        "{}",
        heads[0]
    );
}

#[tokio::test]
async fn what_a_model_does_without_text_still_shows_it_is_working() {
    let provider = Provider::streaming().await;
    let (driver, _proxy) = configured(provider.address).await;
    let mut stream = driver.generate(request());
    for delta in [
        json!({ "reasoning_content": "hm" }),
        json!({ "tool_calls": [{ "index": 0, "function": { "name": "f", "arguments": "{" } }] }),
        json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "}" } }] }),
    ] {
        provider.say(&format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": delta }] })
        ));
        let event = timeout(PATIENCE, stream.next()).await.unwrap();
        assert_eq!(event, Some(Ok(text(""))));
    }
}

#[tokio::test]
async fn a_server_that_ignores_stream_still_answers() {
    let body = json!({
        "choices": [{ "finish_reason": "stop", "message": { "content": "done" } }],
        "usage": { "prompt_tokens": 12, "completion_tokens": 3 }
    });
    let (driver, _proxy, _server) = answering(ResponseTemplate::new(200).set_body_json(body)).await;
    let events = invoke(&driver).await.unwrap();
    assert_eq!(events[0], text("done"));
    assert_eq!(events.last(), Some(&CoreEvent::Finish(Finish::Stop)));
}

#[tokio::test]
async fn a_whole_answer_as_long_as_the_limit_of_text_arrives() {
    const HALF: usize = 8 * 1024 * 1024;
    let long = "\n".repeat(HALF) + &"x".repeat(HALF);
    let body = serde_json::json!({
        "choices": [{ "message": { "content": long }, "finish_reason": "stop" }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1 }
    });
    let answer = ResponseTemplate::new(200).set_body_json(&body);
    let (driver, _proxy, _server) = answering(answer).await;
    let events = invoke(&driver).await.unwrap();
    assert!(events.contains(&text(&long)), "{} events", events.len());
}

#[tokio::test]
async fn an_error_with_a_good_status_is_still_an_error() {
    let body = json!({ "error": { "message": "slow down", "code": 429 } });
    let (driver, _proxy, _server) = answering(ResponseTemplate::new(200).set_body_json(body)).await;
    assert_eq!(invoke(&driver).await, Err(TRANSIENT));
}

#[tokio::test]
async fn dropping_the_generation_closes_the_connection() {
    let provider = Provider::streaming().await;
    let (driver, _proxy) = configured(provider.address).await;
    let mut stream = driver.generate(request());
    provider.say(&text_event("half"));
    timeout(PATIENCE, stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!provider.was_closed());
    drop(stream);
    let closed = async {
        while !provider.was_closed() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(1), closed).await.unwrap();
}

#[tokio::test]
async fn a_connection_that_breaks_is_transient_until_the_reason_arrives() {
    let reason = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    for (last, expected) in [("", Some(TRANSIENT)), (reason, None)] {
        let provider = Provider::streaming().await;
        let (driver, _proxy) = configured(provider.address).await;
        provider.say(&format!("{}{last}", text_event("half")));
        provider.hang_up();
        assert_eq!(invoke(&driver).await.err(), expected);
    }
}

#[tokio::test]
async fn the_last_event_ends_an_answer_without_a_reason() {
    let provider = Provider::streaming().await;
    let (driver, _proxy) = configured(provider.address).await;
    provider.say(&format!(
        "{}data: [DONE]\n\n{}",
        text_event("all"),
        text_event(" and more")
    ));
    let events = invoke(&driver).await.unwrap();
    assert_eq!(events[0], text("all"));
    assert!(!events.contains(&text(" and more")));
    assert_eq!(events.last(), Some(&CoreEvent::Finish(Finish::Other)));
}

#[tokio::test]
async fn harmless_deviations_do_not_lose_an_answer() {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: Text/Event-Stream; charset=UTF-8\r\n";
    let last = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}";
    for ending in ["\n\n", "\n", ""] {
        let provider = Provider::start(head).await;
        let (driver, _proxy) = configured(provider.address).await;
        provider.say(&format!(
            "\u{feff}{}data:\n\ndata: \n\n{last}{ending}",
            text_event("all")
        ));
        provider.finish();
        let events = invoke(&driver).await.unwrap();
        assert_eq!(events[0], text("all"), "{ending:?}");
        assert_eq!(events.last(), Some(&CoreEvent::Finish(Finish::Stop)));
    }
}

#[tokio::test]
async fn half_an_event_at_the_end_is_not_an_answer() {
    let provider = Provider::streaming().await;
    let (driver, _proxy) = configured(provider.address).await;
    provider.say(&format!("{}data: {{\"choices\":[", text_event("half")));
    provider.finish();
    assert_eq!(invoke(&driver).await, Err(TRANSIENT));
}

#[tokio::test]
async fn a_proxy_that_goes_away_during_an_answer_is_unavailable() {
    let provider = Provider::streaming().await;
    let (driver, proxy) = configured(provider.address).await;
    provider.say(&text_event("half"));
    let mut stream = driver.generate(request());
    let first = timeout(PATIENCE, stream.next()).await.unwrap();
    assert_eq!(first, Some(Ok(text("half"))));
    drop(proxy);
    let ended = timeout(PATIENCE, stream.next()).await.unwrap();
    assert_eq!(ended, Some(Err(DriverError::Unavailable)));
}

#[tokio::test]
async fn an_event_that_is_not_json_is_permanent() {
    let provider = Provider::streaming().await;
    let (driver, _proxy) = configured(provider.address).await;
    provider.say("data: <html>\n\n");
    let error = invoke(&driver).await.unwrap_err();
    assert!(matches!(error, DriverError::Permanent { .. }), "{error:?}");
}

#[tokio::test]
async fn http_errors_map_to_driver_errors() {
    let cases = [
        (
            ResponseTemplate::new(429).insert_header("retry-after", "7"),
            DriverError::Transient {
                retry_after: Some(Dur::from_secs(7)),
            },
        ),
        (
            ResponseTemplate::new(429)
                .insert_header("retry-after", "Wed, 21 Oct 2026 07:28:00 GMT"),
            TRANSIENT,
        ),
        (
            ResponseTemplate::new(429).insert_header("retry-after", "18446744073709551615"),
            DriverError::Transient {
                retry_after: Some(Dur::from_hours(1)),
            },
        ),
        (ResponseTemplate::new(503), TRANSIENT),
        (ResponseTemplate::new(408), TRANSIENT),
        (
            ResponseTemplate::new(400).set_body_string("model not found"),
            permanent("http 400: model not found"),
        ),
        (
            ResponseTemplate::new(400).set_body_string("exceeds the available context size"),
            DriverError::PromptTooLong {
                reason: "http 400: exceeds the available context size".to_owned(),
            },
        ),
        (
            ResponseTemplate::new(302).insert_header("location", "http://b.test/"),
            permanent("http 302: "),
        ),
    ];
    for (template, expected) in cases {
        let (driver, _proxy, _server) = answering(template).await;
        assert_eq!(invoke(&driver).await, Err(expected));
    }
}

#[tokio::test]
async fn a_credential_in_the_body_of_an_error_is_hidden_before_the_cut() {
    for start in 180..206 {
        let text = format!("{}hunter2{}", "x".repeat(start), "y".repeat(300));
        let body = json!({ "error": { "message": text, "code": 401 } });
        for template in [
            ResponseTemplate::new(401).set_body_string(&text),
            ResponseTemplate::new(200).set_body_json(body),
        ] {
            let (driver, _proxy, _server) = answering(template).await;
            let Err(DriverError::Permanent { reason }) = invoke(&driver).await else {
                panic!("{start}: accepted");
            };
            assert!(reason.starts_with("http 401: xxx"), "{reason}");
            assert!(!reason[10..].contains('h'), "{reason}");
        }
    }
}

#[tokio::test]
async fn unreadable_bodies_are_permanent_errors() {
    let page = ResponseTemplate::new(200).set_body_string("<html>proxy</html>");
    let (driver, _proxy, _server) = answering(page).await;
    let error = invoke(&driver).await.unwrap_err();
    assert!(matches!(error, DriverError::Permanent { .. }), "{error:?}");
}

async fn towards(network: FakeNetwork, rules: &[&str], url: &str) -> (Arc<OpenAi>, ProxyHandle) {
    let (driver, proxy) = unconfigured(network, rules);
    driver
        .configure(&settings(url), &secret("hunter2"))
        .await
        .unwrap();
    (driver, proxy)
}

#[tokio::test]
async fn a_destination_out_of_the_list_is_permanent_and_one_out_of_reach_is_not() {
    let fake = || FakeNetwork::to("127.0.0.1:9".parse().unwrap());
    let url = "http://model.test/v1";
    let refused =
        |label: &str| permanent(&format!("the egress proxy refused the connection: {label}"));
    for (network, rules, expected) in [
        (
            fake().answering(&[PUBLIC]),
            "other.test:80",
            refused("not listed"),
        ),
        (
            fake().answering(&[PUBLIC]),
            "model.test:80",
            DriverError::Unavailable,
        ),
        (fake(), "model.test:80", DriverError::Unavailable),
    ] {
        let (driver, _proxy) = towards(network, &[rules], url).await;
        assert_eq!(invoke(&driver).await, Err(expected));
        assert!(!driver.probe().await);
    }
}

#[tokio::test]
async fn a_closed_proxy_is_unavailable() {
    let provider = Provider::streaming().await;
    let (driver, proxy) = configured(provider.address).await;
    drop(proxy);
    assert_eq!(invoke(&driver).await, Err(DriverError::Unavailable));
}

#[tokio::test]
async fn a_certificate_needs_its_authority() {
    let authority = Authority::new();
    let server = authority.serve().await;
    let network = || FakeNetwork::to(server).answering(&[PUBLIC]);
    let url = "https://secure.test/v1";
    let (driver, _proxy) = towards(network(), &["secure.test"], url).await;
    let DriverError::Permanent { reason } = invoke(&driver).await.unwrap_err() else {
        panic!("an unknown certificate can be tried again");
    };
    assert!(reason.contains("certificate"), "{reason}");
    assert!(!driver.probe().await);

    let (driver, _proxy) = unconfigured(network(), &["secure.test"]);
    let mut settings = settings(url);
    settings.insert("ca_file".to_owned(), authority.root().display().to_string());
    driver
        .configure(&settings, &secret("hunter2"))
        .await
        .unwrap();
    assert!(driver.probe().await);
}

#[tokio::test]
async fn a_probe_only_asks_if_the_server_answers() {
    for status in [200, 404] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .mount(&server)
            .await;
        let (driver, _proxy) = configured(*server.address()).await;
        assert!(driver.probe().await);
    }
}

#[tokio::test]
async fn a_driver_without_a_configuration_says_so() {
    let (driver, _proxy) = unconfigured(FakeNetwork::to("127.0.0.1:9".parse().unwrap()), &[]);
    assert!(!driver.probe().await);
    assert_eq!(
        invoke(&driver).await,
        Err(permanent("the driver is not configured"))
    );
}

#[tokio::test]
async fn a_bad_configuration_is_refused_without_naming_a_secret() {
    let good = settings("http://model.test/v1");
    let without = |name: &str| {
        let mut settings = good.clone();
        settings.remove(name);
        settings
    };
    let mut lost = good.clone();
    lost.insert("ca_file".to_owned(), "/srv/lost.pem".to_owned());
    let mut two = secret("hunter2");
    two.insert("other".to_owned(), b"hunter2".to_vec());
    let cases = [
        (without("base_url"), secret("hunter2"), "`base_url`"),
        (without("model"), secret("hunter2"), "`model`"),
        (lost, secret("hunter2"), "/srv/lost.pem"),
        (good.clone(), two, "one secret"),
        (good.clone(), secret("hunter2\n"), "header"),
    ];
    let (driver, _proxy) = unconfigured(FakeNetwork::to("127.0.0.1:9".parse().unwrap()), &[]);
    for (settings, secrets, wanted) in cases {
        let refused = driver.configure(&settings, &secrets).await;
        let Err(DriverError::Permanent { reason }) = refused else {
            panic!("{wanted}: {refused:?}");
        };
        assert!(reason.contains(wanted), "{reason}");
        for hidden in ["hunter2", "provider", "other"] {
            assert!(!reason.contains(hidden), "{reason}");
        }
    }
    driver.configure(&good, &secret("hunter2")).await.unwrap();
}

#[tokio::test]
async fn a_generation_never_logs_its_credential_or_its_text() {
    let (log, _guard) = Capture::start();
    let provider = Provider::streaming().await;
    let (driver, _proxy) = configured(provider.address).await;
    provider.say(&text_event("hunter2"));
    provider.say(&end_events());
    invoke(&driver).await.unwrap();
    assert!(!log.text().contains("hunter2"), "{}", log.text());
}

async fn limited_by(host: &str, field: Option<&str>) -> serde_json::Value {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{ "finish_reason": "stop", "message": { "content": "done" } }],
        })))
        .mount(&server)
        .await;
    let network = FakeNetwork::to(*server.address()).answering(&[PUBLIC]);
    let rule = format!("{host}:80");
    let (driver, _proxy) = unconfigured(network, &[&rule]);
    let mut settings = settings(&format!("http://{host}/v1"));
    settings.extend(field.map(|field| ("max_tokens_field".to_owned(), field.to_owned())));
    driver.configure(&settings, &secret("x")).await.unwrap();
    let request = grusmi_abi::CpuRequest {
        max_tokens: Some(64),
        ..request()
    };
    let mut stream = driver.generate(request);
    while let Some(event) = timeout(PATIENCE, stream.next()).await.unwrap() {
        event.unwrap();
    }
    server.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap()
}

#[tokio::test]
async fn the_node_sends_its_limit_in_the_field_of_its_provider() {
    let sent = |body: &serde_json::Value| {
        ["max_tokens", "max_completion_tokens"].map(|field| body[field].as_u64())
    };
    let openai = limited_by("api.openai.com", None).await;
    assert_eq!(sent(&openai), [None, Some(64)]);
    let other = limited_by("model.test", None).await;
    assert_eq!(sent(&other), [Some(64), None]);
    let chosen = limited_by("model.test", Some("max_completion_tokens")).await;
    assert_eq!(sent(&chosen), [None, Some(64)]);
}

#[tokio::test]
async fn an_unknown_field_for_the_limit_does_not_configure() {
    let server = MockServer::start().await;
    let network = FakeNetwork::to(*server.address()).answering(&[PUBLIC]);
    let (driver, _proxy) = unconfigured(network, &["model.test:80"]);
    let mut settings = settings("http://model.test/v1");
    settings.insert("max_tokens_field".to_owned(), "num_predict".to_owned());
    assert_eq!(
        driver.configure(&settings, &secret("x")).await,
        Err(permanent(
            "the setting `max_tokens_field` must be max_tokens or max_completion_tokens"
        ))
    );
}

fn private(host_and_port: &str) -> DriverError {
    let host = host_and_port.rsplit_once(':').unwrap().0;
    permanent(&format!(
        "the address of {host} is private and the node does not allow it; if it is the right \
         one, add network = [\"{host_and_port}/private\"] to the node; if not, check the DNS of \
         this machine"
    ))
}

#[tokio::test]
async fn a_private_address_says_which_line_to_add() {
    for (url, rule, expected) in [
        ("http://model.test/v1", "model.test:80", "model.test:80"),
        ("https://model.test/v1", "model.test", "model.test:443"),
        (
            "http://model.test:11434/v1",
            "model.test:11434",
            "model.test:11434",
        ),
    ] {
        let network = FakeNetwork::to("127.0.0.1:9".parse().unwrap()).answering(&["10.0.0.1"]);
        let (driver, _proxy) = towards(network, &[rule], url).await;
        assert_eq!(invoke(&driver).await, Err(private(expected)), "{url}");
        assert!(driver.probe().await, "the job must reach the reason: {url}");
    }
}
