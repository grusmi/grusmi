mod support;

use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::Finish;
use grusmi_driver_openai::OpenAi;
use grusmi_egress::{Dialer, HostNetwork, Proxy};
use grusmi_hal::{CoreDriver, CoreEvent, Driver};
use support::{request, settings};
use tokio::net::UnixStream;
use tokio_stream::StreamExt;

#[tokio::test]
#[ignore = "needs a local Ollama with qwen3:4b-instruct"]
async fn a_small_local_model_answers_in_pieces() {
    let (stream, daemon) = UnixStream::pair().unwrap();
    let rules = vec!["localhost:11434".parse().unwrap()];
    let dialer = Dialer::new(Arc::new(HostNetwork));
    let limit = Duration::from_secs(120);
    let _proxy = Proxy::new("local".to_owned(), rules, limit, dialer).serve(daemon);
    let driver = OpenAi::new(stream);
    let settings = settings("http://localhost:11434/v1");
    driver
        .configure(&settings, &Default::default())
        .await
        .unwrap();
    assert!(driver.probe().await);
    let mut stream = driver.generate(request());
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }
    let pieces = events
        .iter()
        .filter(|event| matches!(event, CoreEvent::Text(_)));
    assert!(pieces.count() > 1, "{events:?}");
    assert_eq!(events.last(), Some(&CoreEvent::Finish(Finish::Stop)));
}
