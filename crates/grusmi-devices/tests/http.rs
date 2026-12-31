mod support;

use std::sync::{Arc, Mutex};

use grusmi_devices::{Fetch, Fetched, HttpDriver, http_manifest};
use grusmi_hal::{BoxFuture, DeviceDriver, Driver, DriverError};
use serde_json::json;
use support::{Invoke, call, scoped_call};
use url::Url;

fn out_of_scope(host: &str) -> Result<String, DriverError> {
    Err(DriverError::OutOfScope {
        op: "http.get".to_owned(),
        target: host.to_owned(),
    })
}

struct Canned {
    asked: Mutex<Vec<String>>,
    answer: Fetched,
}

impl Fetch for Canned {
    fn fetch<'a>(&'a self, url: Url, _: usize) -> BoxFuture<'a, Result<Fetched, DriverError>> {
        self.asked.lock().unwrap().push(url.to_string());
        Box::pin(async { Ok(self.answer.clone()) })
    }
}

fn canned(status: u16, body: &[u8]) -> (Arc<Canned>, HttpDriver) {
    let fetch = Arc::new(Canned {
        asked: Mutex::default(),
        answer: Fetched {
            status,
            body: body.to_vec(),
        },
    });
    let driver = HttpDriver::with_fetch(["example.com"], fetch.clone()).unwrap();
    (fetch, driver)
}

#[tokio::test]
async fn another_transport_answers_an_admitted_url() {
    let (fetch, http) = canned(200, b"hello");
    let body = http
        .invoke("http.get", &json!({ "url": "https://example.com/a?b=c" }))
        .await
        .unwrap();
    assert_eq!(body, "hello");
    assert_eq!(*fetch.asked.lock().unwrap(), ["https://example.com/a?b=c"]);
    let (_, http) = canned(404, b"gone");
    let error = http
        .invoke("http.get", &json!({ "url": "https://example.com" }))
        .await
        .unwrap_err();
    assert_eq!(error, "the server answered 404 Not Found");
}

#[tokio::test]
async fn every_check_runs_before_another_transport() {
    let (fetch, http) = canned(200, b"x");
    for url in [
        "ftp://example.com/",
        "https://user@example.com/",
        "https://example.org/",
        "https://example.com:8443/",
    ] {
        assert!(
            http.invoke("http.get", &json!({ "url": url }))
                .await
                .is_err(),
            "{url}"
        );
    }
    let sent = scoped_call(
        "http.get",
        &json!({ "url": "https://example.com/" }),
        &["on example.org"],
    );
    assert_eq!(http.call(&sent).await, out_of_scope("example.com"));
    assert!(fetch.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_unknown_operation_is_a_typed_error() {
    let (_, http) = canned(200, b"x");
    assert_eq!(http.describe(), http_manifest());
    assert_eq!(
        http.call(&call("http.post", &json!({}))).await,
        Err(DriverError::UnknownOperation {
            op: "http.post".to_owned()
        })
    );
}

#[test]
fn the_http_driver_declares_its_phrase() {
    let manifest = http_manifest();
    assert_eq!(manifest.check(), Ok(()));
    assert_eq!(manifest.ops[0].phrases, ["Fetch {url}"]);
}

#[tokio::test]
async fn an_answer_is_given_whole_or_not_at_all() {
    let limit = HttpDriver::BODY_LIMIT;
    let url = json!({ "url": "https://example.com/" });
    let fetch = async |body: Vec<u8>| canned(200, &body).1.invoke("http.get", &url).await;
    assert_eq!(fetch(vec![b'x'; limit]).await.unwrap().len(), limit);
    assert_eq!(
        fetch(vec![b'x'; limit + 1]).await.unwrap_err(),
        "the answer is larger than 1 MiB"
    );
    assert_eq!(
        fetch(vec![0xff, b'a']).await.unwrap_err(),
        "the answer is not UTF-8 text"
    );
}
