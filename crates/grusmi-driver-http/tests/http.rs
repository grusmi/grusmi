mod support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::device::DriverClass;
use grusmi_abi::{Confidentiality, LARGEST_IMAGE};
use grusmi_devices::http_manifest;
use grusmi_driver_http::Http;
use grusmi_egress::Limits;
use grusmi_hal::{DeviceDriver, Driver, DriverError};
use grusmi_testkit::images::png;
use serde_json::json;
use support::egress::web::Authority;
use support::egress::{Capture, FakeNetwork, PUBLIC, listen, serve};
use support::{
    Invoke, call, driver, scoped_call, secrets, settings, towards, unconfigured, unconfigured_with,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DIGEST: &str = "17f82cea1d83a56874f6b86a0e3c7f179bb1ef82a7cc7cd760951138237f30e7";

fn nowhere() -> SocketAddr {
    "127.0.0.1:9".parse().unwrap()
}

#[tokio::test]
async fn a_listed_host_is_fetched() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/page"))
        .respond_with(ResponseTemplate::new(200).set_body_string("the page"))
        .expect(1)
        .mount(&server)
        .await;
    let (http, _proxy) = driver(&[&local(&server)]).await;
    let body = http
        .invoke(
            "http.get",
            &json!({ "url": format!("{}/page", server.uri()) }),
        )
        .await
        .unwrap();
    assert_eq!(body, "the page");
}

#[tokio::test]
async fn unlisted_hosts_are_refused_without_a_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let (http, _proxy) = driver(&["example.com"]).await;
    let sent = scoped_call("http.get", &json!({ "url": server.uri() }), &[]);
    assert_eq!(http.call(&sent).await, out_of_scope("127.0.0.1"));
}

#[tokio::test]
async fn an_empty_host_list_refuses_everything() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let (http, _proxy) = driver(&[]).await;
    let sent = scoped_call("http.get", &json!({ "url": server.uri() }), &[]);
    assert_eq!(http.call(&sent).await, out_of_scope("127.0.0.1"));
}

#[tokio::test]
async fn only_http_and_https_are_allowed() {
    let (http, _proxy) = driver(&["127.0.0.1", "localhost"]).await;
    for url in [
        "file:///etc/passwd",
        "ftp://127.0.0.1/file",
        "data:text/plain,hi",
    ] {
        let error = http
            .invoke("http.get", &json!({ "url": url }))
            .await
            .unwrap_err();
        assert_eq!(
            error, "the scheme of the url is not allowed, only http and https",
            "{url}"
        );
    }
    let error = http
        .invoke("http.get", &json!({ "url": "not a url" }))
        .await
        .unwrap_err();
    assert!(error.contains("invalid url"), "{error}");
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "http://example.org/elsewhere"),
        )
        .mount(&server)
        .await;
    let (http, _proxy) = driver(&[&local(&server)]).await;
    let error = http
        .invoke("http.get", &json!({ "url": server.uri() }))
        .await
        .unwrap_err();
    assert!(error.contains("302"), "{error}");
}

#[tokio::test]
async fn failing_statuses_are_errors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_string("gone"))
        .mount(&server)
        .await;
    let (http, _proxy) = driver(&[&local(&server)]).await;
    let error = http
        .invoke("http.get", &json!({ "url": server.uri() }))
        .await
        .unwrap_err();
    assert!(error.contains("404"), "{error}");
}

#[tokio::test]
async fn a_body_of_more_than_one_mebibyte_is_refused_and_never_cut() {
    let limit = 1024 * 1024;
    for size in [limit, limit + 1, 2 * limit] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("y".repeat(size)))
            .mount(&server)
            .await;
        let (http, _proxy) = driver(&[&local(&server)]).await;
        let body = http
            .invoke("http.get", &json!({ "url": server.uri() }))
            .await;
        if size == limit {
            assert_eq!(body.unwrap().len(), limit);
        } else {
            assert_eq!(body.unwrap_err(), "the answer is larger than 1 MiB");
        }
    }
}

#[test]
fn http_get_exports() {
    let manifest = http_manifest();
    assert_eq!(manifest.driver, "http");
    assert_eq!(manifest.ops.len(), 1);
    assert_eq!(manifest.ops[0].name, "http.get");
    assert!(manifest.ops[0].exports);
    assert_eq!(manifest.ops[0].confidentiality, Confidentiality::Public);
    assert!(!manifest.ops[0].effects);
}

#[test]
fn the_http_driver_declares_the_device_class_and_revision_one() {
    let manifest = http_manifest();
    assert_eq!(manifest.class, DriverClass::Device);
    assert_eq!(manifest.abi, vec![1]);
}

#[tokio::test]
async fn an_unknown_operation_is_a_typed_error() {
    let (http, _proxy) = driver(&["127.0.0.1"]).await;
    let error = http.call(&call("http.post", &json!({}))).await.unwrap_err();
    assert_eq!(
        error,
        DriverError::UnknownOperation {
            op: "http.post".to_owned()
        }
    );
}

fn local(server: &MockServer) -> String {
    format!("127.0.0.1:{}", server.address().port())
}

fn out_of_scope(host: &str) -> Result<String, DriverError> {
    Err(DriverError::OutOfScope {
        op: "http.get".to_owned(),
        target: host.to_owned(),
    })
}

async fn refusing() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_get_to_the_scoped_host_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/page"))
        .respond_with(ResponseTemplate::new(200).set_body_string("the page"))
        .expect(1)
        .mount(&server)
        .await;
    let (http, _proxy) = driver(&[&local(&server)]).await;
    let sent = scoped_call(
        "http.get",
        &json!({ "url": format!("{}/page", server.uri()) }),
        &["on 127.0.0.1"],
    );
    assert_eq!(http.call(&sent).await, Ok("the page".to_owned()));
}

#[tokio::test]
async fn a_host_that_only_starts_with_the_scope_is_out_of_scope() {
    let (http, _proxy) = driver(&["api.example.com", "api.example.com.evil.com"]).await;
    let sent = scoped_call(
        "http.get",
        &json!({ "url": "http://api.example.com.evil.com/" }),
        &["on api.example.com"],
    );
    assert_eq!(
        http.call(&sent).await,
        out_of_scope("api.example.com.evil.com")
    );
}

#[tokio::test]
async fn a_host_named_in_the_query_is_out_of_scope() {
    let (http, _proxy) = driver(&["api.example.com", "evil.com"]).await;
    let sent = scoped_call(
        "http.get",
        &json!({ "url": "http://evil.com/?api.example.com" }),
        &["on api.example.com"],
    );
    assert_eq!(http.call(&sent).await, out_of_scope("evil.com"));
}

#[tokio::test]
async fn userinfo_in_the_url_is_refused() {
    let (http, _proxy) = driver(&["api.example.com", "evil.com"]).await;
    for url in [
        "http://user@api.example.com@evil.com/",
        "http://user:secret@api.example.com/",
        "http://user@api.example.com/",
    ] {
        let sent = scoped_call("http.get", &json!({ "url": url }), &["on api.example.com"]);
        let error = http.call(&sent).await.unwrap_err();
        assert!(
            matches!(&error, DriverError::Permanent { reason } if reason.contains("user")),
            "{url}: {error:?}"
        );
    }
}

#[tokio::test]
async fn uppercase_cannot_dodge_the_host_comparison() {
    let (http, _proxy) = driver(&["api.example.com", "API.Example.COM.evil.com"]).await;
    let sent = scoped_call(
        "http.get",
        &json!({ "url": "http://API.EXAMPLE.COM.EVIL.COM/" }),
        &["on API.example.com"],
    );
    assert_eq!(
        http.call(&sent).await,
        out_of_scope("api.example.com.evil.com")
    );
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .expect(1)
        .mount(&server)
        .await;
    let port = server.address().port();
    let (http, _proxy) = driver(&[&format!("LOCALHOST:{port}")]).await;
    let sent = scoped_call(
        "http.get",
        &json!({ "url": format!("http://LocalHost:{port}/") }),
        &["on Localhost"],
    );
    assert_eq!(http.call(&sent).await, Ok("ok".to_owned()));
}

#[tokio::test]
async fn a_port_outside_the_node_list_is_refused() {
    let server = refusing().await;
    for hosts in [["127.0.0.1"], ["127.0.0.1:1"]] {
        let (http, _proxy) = driver(&hosts).await;
        for scope in [&["on 127.0.0.1"][..], &[]] {
            let sent = scoped_call("http.get", &json!({ "url": server.uri() }), scope);
            let answer = http.call(&sent).await;
            assert_eq!(answer, out_of_scope(&local(&server)), "{hosts:?}");
        }
    }
}

#[tokio::test]
async fn a_host_outside_the_node_list_is_refused_even_in_scope() {
    let server = refusing().await;
    let (http, _proxy) = driver(&["example.com"]).await;
    let sent = scoped_call(
        "http.get",
        &json!({ "url": server.uri() }),
        &["on 127.0.0.1"],
    );
    assert_eq!(http.call(&sent).await, out_of_scope("127.0.0.1"));
}

#[tokio::test]
async fn an_ipv6_address_can_be_listed() {
    let Ok(listener) = std::net::TcpListener::bind("[::1]:0") else {
        return;
    };
    let server = MockServer::builder().listener(listener).start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;
    let port = server.address().port();
    let listed = format!("[0:0::1]:{port}");
    let (http, _proxy) = towards(FakeNetwork::to(*server.address()), &[&listed]).await;
    let get = |url: &str| scoped_call("http.get", &json!({ "url": url }), &[]);
    for host in ["[::1]", "[0::0:1]"] {
        let answer = http.call(&get(&format!("http://{host}:{port}/"))).await;
        assert_eq!(answer, Ok("ok".to_owned()), "{host}");
    }
    let answer = http.call(&get("http://[::1]/")).await;
    assert_eq!(answer, out_of_scope("[::1]:80"));
    let answer = http.call(&get("http://[::2]/")).await;
    assert_eq!(answer, out_of_scope("[::2]"));
}

#[tokio::test]
async fn a_bad_configuration_is_refused() {
    let (http, _proxy) = unconfigured(nowhere(), &[]);
    let mut cases = [
        "",
        "a.test,",
        "host:port",
        "a:1:2",
        "host:",
        "[::1",
        "[::1]x",
        ":80",
        "host:70000",
    ]
    .map(|hosts| ("hosts", hosts))
    .to_vec();
    cases.extend(["0", "-1", "soon", ""].map(|seconds| ("timeout_secs", seconds)));
    cases.push(("ca_file", "/srv/lost.pem"));
    for (name, value) in cases {
        let refused = http
            .configure(&settings(&[(name, value)]), &secrets())
            .await;
        assert!(
            matches!(refused, Err(DriverError::Permanent { .. })),
            "{name}={value}: {refused:?}"
        );
    }
}

#[tokio::test]
async fn a_failed_request_never_repeats_its_url() {
    let (http, _proxy) = driver(&["127.0.0.1:1"]).await;
    let error = http
        .invoke(
            "http.get",
            &json!({ "url": "http://127.0.0.1:1/?q=hunter2" }),
        )
        .await
        .unwrap_err();
    assert!(error.contains("request failed"), "{error}");
    assert!(!error.contains("hunter2"), "{error}");
}

#[tokio::test]
async fn a_refused_scheme_never_repeats_the_url() {
    let (http, _proxy) = driver(&["127.0.0.1"]).await;
    let error = http
        .invoke("http.get", &json!({ "url": "hunter2:secret" }))
        .await
        .unwrap_err();
    assert!(error.contains("scheme"), "{error}");
    assert!(!error.contains("hunter2"), "{error}");
}

#[tokio::test]
async fn a_driver_without_a_configuration_says_so() {
    let (http, _proxy) = unconfigured(nowhere(), &[]);
    let error = http
        .invoke("http.get", &json!({ "url": "http://a.test/" }))
        .await;
    assert_eq!(error, Err("the driver is not configured".to_owned()));
}

#[tokio::test]
async fn a_host_out_of_scope_never_reaches_the_proxy() {
    let (log, _guard) = Capture::start();
    let network = Arc::new(FakeNetwork::to(nowhere()).answering(&[PUBLIC]));
    let (stream, proxy) = serve(&["a.test:80"], Limits::default(), &network);
    let http = Http::new(stream);
    let hosts = settings(&[("hosts", "a.test,b.test")]);
    http.configure(&hosts, &secrets()).await.unwrap();
    let get = |url: &str, scope: &[&str]| scoped_call("http.get", &json!({ "url": url }), scope);
    for (url, scope) in [
        ("http://a.test/", vec!["on b.test"]),
        ("http://c.test/", vec![]),
        ("http://a.test:81/", vec![]),
        ("http://user:pass@a.test/", vec![]),
        ("ftp://a.test/", vec![]),
    ] {
        assert!(http.call(&get(url, &scope)).await.is_err(), "{url}");
    }
    drop(proxy);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(log.lines().is_empty(), "{:?}", log.lines());
    assert!(network.queries().is_empty());
}

#[tokio::test]
async fn what_the_proxy_refuses_for_safety_is_out_of_scope() {
    let sent = scoped_call("http.get", &json!({ "url": "http://a.test/" }), &[]);
    for (address, rule) in [("10.0.0.1", "a.test"), (PUBLIC, "b.test")] {
        let network = FakeNetwork::to(nowhere()).answering(&[address]);
        let (stream, _proxy) = serve(
            &[&format!("{rule}:80")],
            Limits::default(),
            &Arc::new(network),
        );
        let http = Http::new(stream);
        let hosts = settings(&[("hosts", "a.test")]);
        http.configure(&hosts, &secrets()).await.unwrap();
        assert_eq!(http.call(&sent).await, out_of_scope("a.test"), "{address}");
    }
    let (http, _proxy) = towards(FakeNetwork::to(nowhere()), &["a.test"]).await;
    let answer = http.call(&sent).await;
    assert!(
        matches!(&answer, Err(DriverError::Permanent { reason }) if reason.contains("unresolved")),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_silent_server_ends_at_the_timeout() {
    let server = listen(|stream| async move {
        std::future::pending::<()>().await;
        drop(stream);
    })
    .await;
    let network = FakeNetwork::to(server).answering(&[PUBLIC]);
    let (http, _proxy) = unconfigured_with(network, &["a.test"]);
    let settings = settings(&[("hosts", "a.test"), ("timeout_secs", "1")]);
    http.configure(&settings, &secrets()).await.unwrap();
    let error = http
        .invoke("http.get", &json!({ "url": "http://a.test/" }))
        .await;
    assert_eq!(error.unwrap_err(), "request failed: no answer in 1 s");
}

#[tokio::test]
async fn a_private_authority_can_be_declared() {
    let authority = Authority::new();
    let server = authority.serve().await;
    let url = json!({ "url": "https://secure.test/page" });
    let network = || FakeNetwork::to(server).answering(&[PUBLIC]);
    let (http, _proxy) = towards(network(), &["secure.test"]).await;
    let error = http.invoke("http.get", &url).await.unwrap_err();
    assert!(error.contains("certificate"), "{error}");
    let (http, _proxy) = unconfigured_with(network(), &["secure.test"]);
    let root = authority.root().display().to_string();
    let settings = settings(&[("hosts", "secure.test"), ("ca_file", &root)]);
    http.configure(&settings, &secrets()).await.unwrap();
    let body = http.invoke("http.get", &url).await;
    assert_eq!(body, Ok("you asked for /page".to_owned()));
}

#[tokio::test]
async fn an_image_larger_than_a_text_is_brought() {
    let server = MockServer::start().await;
    let content = png(&vec![0xff; 2 * 1024 * 1024]);
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(content.clone()))
        .mount(&server)
        .await;
    let (http, _proxy) = driver(&[&local(&server)]).await;
    let sent = call("http.get", &json!({ "url": server.uri() }));
    assert!(http.look(&sent).await.unwrap() == content);
    assert_eq!(
        http.call(&sent).await,
        Err(DriverError::Permanent {
            reason: "the answer is larger than 1 MiB".to_owned()
        })
    );
}

#[tokio::test]
async fn a_body_is_cut_one_byte_after_its_limit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(png(&vec![0; LARGEST_IMAGE])))
        .mount(&server)
        .await;
    let (http, _proxy) = driver(&[&local(&server)]).await;
    let sent = call("http.get", &json!({ "url": server.uri() }));
    assert_eq!(http.look(&sent).await.unwrap().len(), LARGEST_IMAGE + 1);
}

#[test]
fn the_manifest_did_not_change() {
    assert_eq!(http_manifest().digest(), DIGEST);
}

#[test]
fn the_http_driver_announces_the_scope_flag() {
    assert_eq!(
        http_manifest().flags,
        ["scope".to_owned(), "images".to_owned()]
    );
}
