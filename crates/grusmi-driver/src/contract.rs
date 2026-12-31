use std::time::Duration;

use grusmi_abi::Confidentiality;
use grusmi_abi::device::DriverClass;
use grusmi_abi::{CpuRequest, Message, normalize_path};
use grusmi_hal::{AcceleratorDriver, CoreDriver, CoreEvent, DeviceCall, DeviceDriver, DriverError};
use serde_json::{Value, json};
use tokio_stream::StreamExt;

const UNDECLARED_OPERATION: &str = "contract.undeclared";
const CANCELLATION_DEADLINE: Duration = Duration::from_secs(1);

pub fn request() -> CpuRequest {
    CpuRequest {
        messages: vec![Message::system("contract"), Message::user("generate")],
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    }
}

pub async fn check_core(driver: &dyn CoreDriver, cancelled: impl Fn() -> bool) {
    let manifest = driver.describe();
    assert!(
        manifest.abi.contains(&1),
        "the driver must support ABI revision 1, it supports {:?}",
        manifest.abi
    );
    assert_eq!(
        manifest.class,
        DriverClass::Core,
        "the driver must be a core"
    );
    assert!(
        driver.probe().await,
        "a healthy driver must answer its probe"
    );

    let mut stream = driver.generate(request());
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.expect("a healthy driver must generate without errors"));
    }
    assert!(
        matches!(events.last(), Some(CoreEvent::Finish(_))),
        "the last event of a generation must be Finish, got {events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, CoreEvent::Finish(_)))
            .count(),
        1,
        "a generation must emit exactly one Finish"
    );

    let mut stream = driver.generate(request());
    let first = stream
        .next()
        .await
        .expect("a generation must emit at least one event")
        .expect("a healthy driver must generate without errors");
    assert!(
        !matches!(first, CoreEvent::Finish(_)),
        "the contract needs a generation with more than one event to test cancellation"
    );
    drop(stream);
    let observed = tokio::time::timeout(CANCELLATION_DEADLINE, async {
        while !cancelled() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        observed.is_ok(),
        "dropping the stream must cancel the generation within one second"
    );
}

pub async fn check_device(driver: &dyn DeviceDriver) {
    let manifest = driver.describe();
    assert!(
        manifest.abi.contains(&1),
        "the driver must support ABI revision 1, it supports {:?}",
        manifest.abi
    );
    assert_eq!(
        manifest.class,
        DriverClass::Device,
        "the driver must be a device"
    );
    assert!(
        driver.probe().await,
        "a healthy driver must answer its probe"
    );
    let call = DeviceCall {
        op: UNDECLARED_OPERATION.to_owned(),
        arguments: json!({}),
        idempotency_key: None,
        confidentiality: Confidentiality::Confidential,
        scope: Vec::new(),
        resolved: None,
    };
    assert_eq!(
        driver.call(&call).await,
        Err(DriverError::UnknownOperation {
            op: UNDECLARED_OPERATION.to_owned()
        }),
        "an undeclared operation must be UnknownOperation"
    );
}

pub async fn check_resolving_device(
    driver: &dyn DeviceDriver,
    op: &str,
    arguments: Value,
    change: impl FnOnce(),
) {
    let decided = driver
        .resolve(op, &arguments)
        .await
        .expect("a driver that resolves must answer")
        .expect("the arguments of this check must name a path");
    assert_eq!(
        normalize_path(&decided).as_ref(),
        Some(&decided),
        "a resolved path must be normal"
    );
    change();
    let call = DeviceCall {
        op: op.to_owned(),
        arguments,
        idempotency_key: None,
        confidentiality: Confidentiality::Confidential,
        scope: Vec::new(),
        resolved: Some(decided),
    };
    assert!(
        driver.call(&call).await.is_err(),
        "a call must fail when its path is no longer the decided one"
    );
}

pub async fn check_accelerator(driver: &dyn AcceleratorDriver) {
    let manifest = driver.describe();
    assert!(
        manifest.abi.contains(&1),
        "the driver must support ABI revision 1, it supports {:?}",
        manifest.abi
    );
    assert_eq!(
        manifest.class,
        DriverClass::Accelerator,
        "the driver must be an accelerator"
    );
    assert!(
        driver.probe().await,
        "a healthy driver must answer its probe"
    );
    assert_eq!(
        driver.run(UNDECLARED_OPERATION, &json!({})).await,
        Err(DriverError::UnknownOperation {
            op: UNDECLARED_OPERATION.to_owned()
        }),
        "an undeclared operation must be UnknownOperation"
    );
}
