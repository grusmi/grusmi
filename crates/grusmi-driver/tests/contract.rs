mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use grusmi_abi::device::{DriverClass, Manifest};
use grusmi_abi::exe::Scope;
use grusmi_abi::{Confidentiality, Dur, Finish, ToolCall, Usage};
use grusmi_devices::FileDriver;
use grusmi_driver::{
    OPEN_DEADLINE, RemoteAccelerator, RemoteCore, RemoteDevice, connect, contract,
    serve_accelerator, serve_device,
};
use grusmi_hal::{CoreEvent, DeviceCall, DeviceDriver, Driver, DriverError, RESOLVE_FLAG, fold};
use grusmi_proto::driver::device_client::DeviceClient;
use grusmi_proto::driver::{CallRequest, Confidentiality as WireLevel};
use serde_json::json;
use support::{
    Failing, FailsOnce, FakeAccelerator, FakeCore, Recorder, ResolvingFiles, accelerator, core,
    device, every_error, request, socketpair,
};
use tempfile::TempDir;
use tokio::time::{Instant, timeout};
use tokio_stream::StreamExt;

macro_rules! per_transport {
    ($name:ident, $body:ident) => {
        mod $name {
            use super::*;

            #[tokio::test]
            async fn in_process() {
                $body(Transport::InProcess).await;
            }

            #[tokio::test]
            async fn grpc_over_socketpair() {
                $body(Transport::Grpc).await;
            }
        }
    };
}

use support::Transport;

async fn fake_core_passes_the_contract(transport: Transport) {
    let fake = FakeCore::new();
    let cancelled = fake.cancelled_flag();
    let driver = core(transport, fake).await;
    contract::check_core(driver.as_ref(), || cancelled.load(Ordering::SeqCst)).await;
}
per_transport!(
    fake_core_passes_the_contract_,
    fake_core_passes_the_contract
);

async fn file_device_passes_the_contract(transport: Transport) {
    let dir = TempDir::new().unwrap();
    let driver = device(
        transport,
        Arc::new(FileDriver::new(dir.path(), true).unwrap()),
    )
    .await;
    contract::check_device(driver.as_ref()).await;
}
per_transport!(
    file_device_passes_the_contract_,
    file_device_passes_the_contract
);

async fn fake_accelerator_passes_the_contract(transport: Transport) {
    let driver = accelerator(transport, Arc::new(FakeAccelerator)).await;
    contract::check_accelerator(driver.as_ref()).await;
}
per_transport!(
    fake_accelerator_passes_the_contract_,
    fake_accelerator_passes_the_contract
);

async fn the_manifest_survives_the_wire(transport: Transport) {
    let dir = TempDir::new().unwrap();
    let files = Arc::new(FileDriver::new(dir.path(), true).unwrap());
    let expected = files.describe();
    let driver = device(transport, files).await;
    assert_eq!(driver.describe(), expected);
    assert_eq!(driver.describe().digest(), expected.digest());
}
per_transport!(
    the_manifest_survives_the_wire_,
    the_manifest_survives_the_wire
);

async fn a_core_stream_survives_the_wire(transport: Transport) {
    let events = vec![
        CoreEvent::Text("¿Qué tal? 🙂 ".to_owned()),
        CoreEvent::Text("日本語".to_owned()),
        CoreEvent::ToolCall(ToolCall {
            id: "c1".to_owned(),
            name: "fs.read".to_owned(),
            arguments: json!(["a", "b", 3]),
        }),
        CoreEvent::ToolCall(ToolCall {
            id: "c2".to_owned(),
            name: "fs.read".to_owned(),
            arguments: json!("plain string ñ"),
        }),
        CoreEvent::Quota(1_000),
        CoreEvent::Usage(Usage {
            input: 10,
            output: 5,
            cached_input: Some(2),
            cache_written: None,
        }),
        CoreEvent::Finish(Finish::ToolCalls),
    ];
    let driver = core(transport, FakeCore::scripted(events.clone())).await;
    let mut stream = driver.generate(request());
    let mut seen = Vec::new();
    while let Some(event) = stream.next().await {
        seen.push(event.unwrap());
    }
    assert_eq!(seen, events);
}
per_transport!(
    a_core_stream_survives_the_wire_,
    a_core_stream_survives_the_wire
);

async fn a_request_survives_the_wire(transport: Transport) {
    let fake = FakeCore::new();
    let seen = fake.requests();
    let driver = core(transport, fake).await;
    let sent = request();
    fold(driver.generate(sent.clone())).await.unwrap();
    assert_eq!(seen.lock().unwrap().clone(), vec![sent]);
}
per_transport!(a_request_survives_the_wire_, a_request_survives_the_wire);

async fn dropping_the_stream_cancels_the_generation(transport: Transport) {
    let fake = FakeCore::new();
    let cancelled = fake.cancelled_flag();
    let driver = core(transport, fake).await;
    let mut stream = driver.generate(request());
    assert!(matches!(stream.next().await, Some(Ok(_))));
    drop(stream);
    wait_until(|| cancelled.load(Ordering::SeqCst)).await;
}
per_transport!(
    dropping_the_stream_cancels_the_generation_,
    dropping_the_stream_cancels_the_generation
);

async fn dropping_the_stream_right_after_the_request_cancels_the_generation(transport: Transport) {
    let fake = FakeCore::new();
    let cancelled = fake.cancelled_flag();
    let requests = fake.requests();
    let driver = core(transport, fake).await;
    let mut stream = driver.generate(request());
    let _ = tokio::time::timeout(Duration::from_millis(1), stream.next()).await;
    wait_until(|| !requests.lock().unwrap().is_empty()).await;
    drop(stream);
    wait_until(|| cancelled.load(Ordering::SeqCst)).await;
}
per_transport!(
    dropping_the_stream_right_after_the_request_cancels_the_generation_,
    dropping_the_stream_right_after_the_request_cancels_the_generation
);

async fn wait_until(condition: impl Fn() -> bool) {
    for _ in 0..100 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition never became true");
}

async fn every_driver_error_survives_the_wire(transport: Transport) {
    for error in every_error() {
        let failing = Failing::new(error.clone());
        let core_driver = core(transport, failing.clone()).await;
        let mut stream = core_driver.generate(request());
        assert_eq!(stream.next().await, Some(Err(error.clone())), "{error:?}");
        let device_driver = device(transport, failing.clone()).await;
        let call = DeviceCall {
            op: "t.any".to_owned(),
            arguments: json!({}),
            idempotency_key: None,
            confidentiality: Confidentiality::Public,
            scope: Vec::new(),
            resolved: None,
        };
        assert_eq!(
            device_driver.call(&call).await,
            Err(error.clone()),
            "{error:?}"
        );
        let accelerator_driver = accelerator(transport, failing).await;
        assert_eq!(
            accelerator_driver.run("t.any", &json!({})).await,
            Err(error.clone()),
            "{error:?}"
        );
    }
}
per_transport!(
    every_driver_error_survives_the_wire_,
    every_driver_error_survives_the_wire
);

fn long_reasons() -> Vec<String> {
    vec![
        "a".repeat(12_000),
        "a".repeat(40_000),
        "\u{1}".repeat(20_000),
        "\u{f1}".repeat(8_000),
        "\u{1f600}".repeat(4_000),
        "\u{f1}".repeat(1_500),
        "\u{1f600}".repeat(700),
    ]
}

fn assert_truncated_prefix(original: &str, reason: &str) {
    let kept = reason
        .strip_suffix("... [truncated]")
        .unwrap_or_else(|| panic!("no truncation marker in {} bytes", reason.len()));
    assert!(!kept.is_empty());
    assert!(original.starts_with(kept));
    assert!(reason.len() < original.len());
    assert!(reason.len() <= 2_048);
}

#[tokio::test]
async fn a_long_permanent_reason_crosses_the_wire_truncated() {
    for original in long_reasons() {
        let error = DriverError::Permanent {
            reason: original.clone(),
        };
        let failing = Failing::new(error);
        let mut stream = core(Transport::Grpc, failing.clone())
            .await
            .generate(request());
        let Some(Err(DriverError::Permanent { reason })) = stream.next().await else {
            panic!("the core did not fail with a permanent error");
        };
        assert_truncated_prefix(&original, &reason);
        let call = DeviceCall {
            op: "t.any".to_owned(),
            arguments: json!({}),
            idempotency_key: None,
            confidentiality: Confidentiality::Public,
            scope: Vec::new(),
            resolved: None,
        };
        let Err(DriverError::Permanent { reason }) = device(Transport::Grpc, failing.clone())
            .await
            .call(&call)
            .await
        else {
            panic!("the device did not fail with a permanent error");
        };
        assert_truncated_prefix(&original, &reason);
        let Err(DriverError::Permanent { reason }) = accelerator(Transport::Grpc, failing)
            .await
            .run("t.any", &json!({}))
            .await
        else {
            panic!("the accelerator did not fail with a permanent error");
        };
        assert_truncated_prefix(&original, &reason);
    }
}

#[tokio::test]
async fn a_short_permanent_reason_crosses_the_wire_unchanged() {
    let error = DriverError::Permanent {
        reason: "disk full \u{f1}".to_owned(),
    };
    let driver = device(Transport::Grpc, Failing::new(error.clone())).await;
    let call = DeviceCall {
        op: "t.any".to_owned(),
        arguments: json!({}),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    };
    assert_eq!(driver.call(&call).await, Err(error));
}

#[tokio::test]
async fn the_channel_still_works_after_a_long_error() {
    for original in long_reasons() {
        let driver = device(
            Transport::Grpc,
            FailsOnce::new(DriverError::Permanent { reason: original }),
        )
        .await;
        let call = DeviceCall {
            op: "t.any".to_owned(),
            arguments: json!({}),
            idempotency_key: None,
            confidentiality: Confidentiality::Public,
            scope: Vec::new(),
            resolved: None,
        };
        assert!(matches!(
            driver.call(&call).await,
            Err(DriverError::Permanent { .. })
        ));
        assert_eq!(driver.call(&call).await, Ok("fine".to_owned()));
    }
}

async fn a_retry_hint_survives_a_failed_generation(transport: Transport) {
    let failing = Failing::new(DriverError::Transient {
        retry_after: Some(Dur::from_secs(3)),
    });
    let driver = core(transport, failing).await;
    let error = fold(driver.generate(request())).await.unwrap_err();
    assert_eq!(
        error,
        grusmi_abi::CpuError::Transient {
            retry_after: Some(Dur::from_secs(3))
        }
    );
}
per_transport!(
    a_retry_hint_survives_a_failed_generation_,
    a_retry_hint_survives_a_failed_generation
);

async fn a_prompt_that_is_too_long_keeps_its_class(transport: Transport) {
    let failing = Failing::new(DriverError::PromptTooLong {
        reason: "http 400: 36010 tokens".to_owned(),
    });
    let driver = core(transport, failing).await;
    let error = fold(driver.generate(request())).await.unwrap_err();
    assert_eq!(
        error,
        grusmi_abi::CpuError::PromptTooLong {
            reason: "http 400: 36010 tokens".to_owned()
        }
    );
}
per_transport!(
    a_prompt_that_is_too_long_keeps_its_class_,
    a_prompt_that_is_too_long_keeps_its_class
);

async fn a_device_call_reaches_the_driver_unchanged(transport: Transport) {
    let recorder = Recorder::new();
    let driver = device(transport, recorder.clone()).await;
    let scopes = [
        Vec::new(),
        vec![Scope::Path("información/".to_owned())],
        vec![
            Scope::Path("a.txt".to_owned()),
            Scope::Host("api.example.com".to_owned()),
        ],
    ];
    for confidentiality in [Confidentiality::Public, Confidentiality::Confidential] {
        for key in [None, Some("7:3:call_1_0".to_owned())] {
            for scope in &scopes {
                for arguments in [
                    json!({ "path": "información/✓.txt" }),
                    json!(["a", 1]),
                    json!("plain"),
                    json!(42),
                ] {
                    let sent = DeviceCall {
                        op: "t.write".to_owned(),
                        arguments,
                        idempotency_key: key.clone(),
                        confidentiality,
                        scope: scope.clone(),
                        resolved: key.clone().map(|_| "información/✓.txt".to_owned()),
                    };
                    assert_eq!(driver.call(&sent).await, Ok("done".to_owned()));
                    assert_eq!(recorder.last(), sent);
                }
            }
        }
    }
}
per_transport!(
    a_device_call_reaches_the_driver_unchanged_,
    a_device_call_reaches_the_driver_unchanged
);

fn linked_folder() -> TempDir {
    let dir = TempDir::new().unwrap();
    for folder in ["notes", "secret"] {
        fs::create_dir(dir.path().join(folder)).unwrap();
        fs::write(dir.path().join(folder).join("x.txt"), folder).unwrap();
    }
    symlink("notes", dir.path().join("link")).unwrap();
    dir
}

#[tokio::test]
async fn a_remote_file_driver_resolves_like_the_local_one() {
    let dir = linked_folder();
    let local = ResolvingFiles::new(dir.path(), &["scope", RESOLVE_FLAG]);
    let remote = device(Transport::Grpc, local.clone()).await;
    for (path, expected) in [
        ("link/x.txt", Ok(Some("notes/x.txt".to_owned()))),
        ("./notes//x.txt", Ok(Some("notes/x.txt".to_owned()))),
        (
            "../x.txt",
            Err(DriverError::Permanent {
                reason: "path `../x.txt` leaves the root".to_owned(),
            }),
        ),
    ] {
        let arguments = json!({ "path": path });
        assert_eq!(local.resolve("fs.read", &arguments).await, expected);
        assert_eq!(remote.resolve("fs.read", &arguments).await, expected);
    }
}

async fn a_changed_path_is_refused_through_the_channel(transport: Transport) {
    let dir = linked_folder();
    let files = ResolvingFiles::new(dir.path(), &["scope", RESOLVE_FLAG]);
    let driver = device(transport, files).await;
    let arguments = json!({ "path": "link/x.txt", "content": "OWNED" });
    contract::check_resolving_device(driver.as_ref(), "fs.write", arguments, || {
        fs::remove_file(dir.path().join("link")).unwrap();
        symlink("secret", dir.path().join("link")).unwrap();
    })
    .await;
    for folder in ["notes", "secret"] {
        let kept = fs::read_to_string(dir.path().join(folder).join("x.txt")).unwrap();
        assert_eq!(kept, folder);
    }
}
per_transport!(
    a_changed_path_is_refused_through_the_channel_,
    a_changed_path_is_refused_through_the_channel
);

#[tokio::test]
async fn a_driver_that_ignores_the_decided_path_fails_the_contract() {
    let outcome = tokio::spawn(async {
        let arguments = json!({ "path": "a.txt" });
        contract::check_resolving_device(Recorder::new().as_ref(), "t.write", arguments, || {})
            .await;
    })
    .await;
    assert!(outcome.is_err());
}

#[tokio::test]
async fn a_driver_without_the_flag_is_not_asked() {
    let dir = linked_folder();
    let files = ResolvingFiles::new(dir.path(), &["scope"]);
    let remote = device(Transport::Grpc, files.clone()).await;
    let resolved = remote
        .resolve("fs.read", &json!({ "path": "./link/x.txt" }))
        .await;
    assert_eq!(resolved, Ok(Some("link/x.txt".to_owned())));
    assert!(!files.was_asked());
}

#[tokio::test]
async fn the_server_ends_when_its_client_leaves() {
    let (server, client) = socketpair();
    let served = tokio::spawn(serve_device(Recorder::new(), server));
    let remote = RemoteDevice::open(connect(client).await.unwrap())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!served.is_finished());
    drop(remote);
    let ended = timeout(Duration::from_secs(5), served).await.unwrap();
    assert_eq!(ended.unwrap(), Ok(()));
}

async fn out_of_scope_survives_the_wire(transport: Transport) {
    let dir = TempDir::new().unwrap();
    let driver = device(
        transport,
        Arc::new(FileDriver::new(dir.path(), true).unwrap()),
    )
    .await;
    let sent = DeviceCall {
        op: "fs.write".to_owned(),
        arguments: json!({ "path": "secret.txt", "content": "x" }),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: vec![Scope::Path("reports/".to_owned())],
        resolved: None,
    };
    assert_eq!(
        driver.call(&sent).await,
        Err(DriverError::OutOfScope {
            op: "fs.write".to_owned(),
            target: "secret.txt".to_owned(),
        })
    );
    assert!(!dir.path().join("secret.txt").exists());
}
per_transport!(
    out_of_scope_survives_the_wire_,
    out_of_scope_survives_the_wire
);

#[tokio::test]
async fn out_of_scope_is_permission_denied_on_the_wire() {
    let (server, client) = socketpair();
    let error = DriverError::OutOfScope {
        op: "fs.write".to_owned(),
        target: "secret.txt".to_owned(),
    };
    tokio::spawn(serve_device(Failing::new(error), server));
    let channel = connect(client).await.unwrap();
    let request = CallRequest {
        op: "fs.write".to_owned(),
        arguments_json: "{}".to_owned(),
        idempotency_key: None,
        confidentiality: WireLevel::Public as i32,
        scope: Vec::new(),
        resolved: None,
    };
    let status = DeviceClient::new(channel).call(request).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::PermissionDenied);
}

#[tokio::test]
async fn a_malformed_scope_on_the_wire_is_an_invalid_argument() {
    let (server, client) = socketpair();
    let recorder = Recorder::new();
    tokio::spawn(serve_device(recorder.clone(), server));
    let channel = connect(client).await.unwrap();
    let request = CallRequest {
        op: "t.write".to_owned(),
        arguments_json: "{}".to_owned(),
        idempotency_key: None,
        confidentiality: WireLevel::Public as i32,
        scope: vec!["in /etc/".to_owned()],
        resolved: None,
    };
    let status = DeviceClient::new(channel).call(request).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    assert!(recorder.calls().is_empty());
}

async fn an_accelerator_result_survives_the_wire(transport: Transport) {
    let driver = accelerator(transport, Arc::new(FakeAccelerator)).await;
    let result = driver
        .run("decide", &json!({ "options": ["sí", "no"] }))
        .await
        .unwrap();
    assert_eq!(result, json!({ "choice": "sí" }));
    let list = driver.run("echo", &json!([1, "dos", null])).await.unwrap();
    assert_eq!(list, json!([1, "dos", null]));
}
per_transport!(
    an_accelerator_result_survives_the_wire_,
    an_accelerator_result_survives_the_wire
);

async fn the_identity_plane_reaches_the_driver(transport: Transport) {
    let recorder = Recorder::new();
    let driver = device(transport, recorder.clone()).await;
    let settings = [("model".to_owned(), "qwen".to_owned())].into();
    let secrets = [("key".to_owned(), vec![0xff, 0x00, 0x41])].into();
    driver.configure(&settings, &secrets).await.unwrap();
    assert_eq!(recorder.configured(), vec![(settings, secrets)]);
    assert!(driver.probe().await);
    recorder.set_healthy(false);
    assert!(!driver.probe().await);
    driver.shutdown().await;
    assert!(recorder.was_shut_down());
}
per_transport!(
    the_identity_plane_reaches_the_driver_,
    the_identity_plane_reaches_the_driver
);

async fn a_failed_configuration_keeps_its_error(transport: Transport) {
    let failing = Failing::new(DriverError::Permanent {
        reason: "bad key ñ".to_owned(),
    });
    let driver = device(transport, failing).await;
    let error = driver
        .configure(&Default::default(), &Default::default())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        DriverError::Permanent {
            reason: "bad key ñ".to_owned()
        }
    );
}
per_transport!(
    a_failed_configuration_keeps_its_error_,
    a_failed_configuration_keeps_its_error
);

#[tokio::test]
async fn an_unspecified_label_on_the_wire_reaches_the_driver_as_confidential() {
    let recorder = Recorder::new();
    let (server, client) = socketpair();
    tokio::spawn(serve_device(recorder.clone(), server));
    let channel = connect(client).await.unwrap();
    let mut raw = DeviceClient::new(channel);
    for (wire, expected) in [
        (0, Confidentiality::Confidential),
        (99, Confidentiality::Confidential),
        (WireLevel::Public as i32, Confidentiality::Public),
        (
            WireLevel::Confidential as i32,
            Confidentiality::Confidential,
        ),
    ] {
        raw.call(CallRequest {
            op: "t.write".to_owned(),
            arguments_json: "{}".to_owned(),
            idempotency_key: None,
            confidentiality: wire,
            scope: Vec::new(),
            resolved: None,
        })
        .await
        .unwrap();
        assert_eq!(recorder.last().confidentiality, expected, "wire {wire}");
    }
}

#[tokio::test]
async fn malformed_arguments_on_the_wire_are_an_invalid_argument() {
    let recorder = Recorder::new();
    let (server, client) = socketpair();
    tokio::spawn(serve_device(recorder.clone(), server));
    let channel = connect(client).await.unwrap();
    let mut raw = DeviceClient::new(channel);
    let status = raw
        .call(CallRequest {
            op: "t.write".to_owned(),
            arguments_json: "{oops".to_owned(),
            idempotency_key: None,
            confidentiality: WireLevel::Public as i32,
            scope: Vec::new(),
            resolved: None,
        })
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    assert!(recorder.calls().is_empty());
}

#[tokio::test]
async fn a_driver_without_revision_one_is_refused() {
    let (server, client) = socketpair();
    tokio::spawn(support::rogue(vec![2], None, server));
    let channel = connect(client).await.unwrap();
    let Err(error) = RemoteCore::open(channel).await else {
        panic!("a driver without revision one was accepted");
    };
    assert_eq!(
        error,
        DriverError::AbiMismatch {
            ours: vec![1],
            theirs: vec![2]
        }
    );
}

#[tokio::test]
async fn a_driver_with_revisions_one_and_two_is_accepted() {
    let (server, client) = socketpair();
    tokio::spawn(support::rogue(vec![2, 1], None, server));
    let channel = connect(client).await.unwrap();
    let driver = RemoteCore::open(channel).await.unwrap();
    assert_eq!(driver.describe().abi, vec![2, 1]);
}

#[tokio::test]
async fn a_driver_with_another_interface_hash_is_refused() {
    let (server, client) = socketpair();
    tokio::spawn(support::rogue(vec![1], Some("0".repeat(64)), server));
    let channel = connect(client).await.unwrap();
    let Err(error) = RemoteCore::open(channel).await else {
        panic!("a driver with another interface was accepted");
    };
    assert_eq!(
        error,
        DriverError::InterfaceMismatch {
            ours: grusmi_proto::driver_interface_hash(),
            theirs: "0".repeat(64)
        }
    );
}

#[tokio::test]
async fn opening_a_dead_channel_is_unavailable() {
    let (server, client) = socketpair();
    let channel = connect(client).await;
    drop(server);
    let Ok(channel) = channel else {
        return;
    };
    let Err(error) = RemoteDevice::open(channel).await else {
        panic!("a dead channel was accepted");
    };
    assert_eq!(error, DriverError::Unavailable);
}

#[tokio::test(start_paused = true)]
async fn opening_a_silent_driver_gives_up_at_the_deadline() {
    let started = Instant::now();
    let (_silent, client) = socketpair();
    let channel = connect(client).await.unwrap();
    let opened = timeout(OPEN_DEADLINE * 10, async {
        (
            RemoteCore::open(channel.clone()).await.err(),
            RemoteDevice::open(channel.clone()).await.err(),
            RemoteAccelerator::open(channel).await.err(),
        )
    })
    .await
    .expect("opening a silent driver never ended");
    let unavailable = Some(DriverError::Unavailable);
    assert_eq!(
        opened,
        (unavailable.clone(), unavailable.clone(), unavailable)
    );
    assert!(started.elapsed() < OPEN_DEADLINE * 4);
}

#[tokio::test]
async fn a_core_without_a_finish_fails_the_contract() {
    let driver = FakeCore::scripted(vec![CoreEvent::Text("cut".to_owned())]);
    let outcome = tokio::spawn(async move {
        contract::check_core(driver.as_ref(), || true).await;
    })
    .await;
    assert!(outcome.is_err());
}

#[tokio::test]
async fn a_core_that_ignores_cancellation_fails_the_contract() {
    let driver = FakeCore::new();
    let outcome = tokio::spawn(async move {
        contract::check_core(driver.as_ref(), || false).await;
    })
    .await;
    assert!(outcome.is_err());
}

#[tokio::test]
async fn a_device_that_answers_unknown_operations_with_text_fails_the_contract() {
    let outcome = tokio::spawn(async move {
        contract::check_device(&support::Sloppy).await;
    })
    .await;
    assert!(outcome.is_err());
}

#[test]
fn the_class_of_each_remote_comes_from_the_manifest() {
    let manifest: Manifest = FakeAccelerator.describe();
    assert_eq!(manifest.class, DriverClass::Accelerator);
}

#[tokio::test]
async fn a_remote_accelerator_and_a_remote_device_share_one_channel_type() {
    let (server, client) = socketpair();
    tokio::spawn(serve_accelerator(Arc::new(FakeAccelerator), server));
    let channel = connect(client).await.unwrap();
    let remote = RemoteAccelerator::open(channel).await.unwrap();
    assert_eq!(remote.describe().class, DriverClass::Accelerator);
}

#[tokio::test]
async fn a_driver_hides_its_secrets_before_it_cuts_an_error() {
    let secret = "hunter2-credential";
    let secrets = BTreeMap::from([("provider".to_owned(), secret.as_bytes().to_vec())]);
    let any = DeviceCall {
        op: "t.any".to_owned(),
        arguments: json!({}),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    };
    for start in 990..1_020 {
        let error = DriverError::Permanent {
            reason: format!("{}{secret}{}", "x".repeat(start), "y".repeat(500)),
        };
        let remote = device(Transport::Grpc, Failing::new(error)).await;
        let configured = remote.configure(&BTreeMap::new(), &secrets).await;
        for refused in [configured, remote.call(&any).await.map(drop)] {
            let Err(DriverError::Permanent { reason }) = refused else {
                panic!("{refused:?}");
            };
            assert!(!reason.contains('h'), "{start}: {reason}");
        }
    }
}
