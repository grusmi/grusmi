mod support;

use std::fs;
use std::sync::{Arc, Mutex, PoisonError};

use grusmi_abi::device::Manifest;
use grusmi_abi::{
    Confidentiality, CpuRequest, CpuResponse, Finish, ImageRef, Message, MessageImage, Usage,
};
use grusmi_devices::FileDriver;
use grusmi_hal::{
    CoreDriver, CoreStream, DeviceCall, Driver, DriverError, core_manifest, fold, stream_of,
};
use grusmi_testkit::images::png;
use serde_json::json;
use support::{Failing, Recorder, Transport, core, device, request};
use tempfile::TempDir;

const LARGE: usize = 7 * 1024 * 1024;

fn call(op: &str, path: &str) -> DeviceCall {
    DeviceCall {
        op: op.to_owned(),
        arguments: json!({ "path": path }),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: vec!["in photos/".parse().unwrap()],
        resolved: None,
    }
}

#[tokio::test]
async fn a_large_image_crosses_the_channel() {
    let folder = TempDir::new().unwrap();
    let content = png(&vec![0xff; LARGE]);
    fs::create_dir(folder.path().join("photos")).unwrap();
    fs::write(folder.path().join("photos/a.png"), &content).unwrap();
    let files = Arc::new(FileDriver::new(folder.path(), false).unwrap());
    let driver = device(Transport::Grpc, files).await;
    let seen = driver.look(&call("fs.read", "photos/a.png")).await;
    assert_eq!(seen.unwrap().len(), content.len());
    assert_eq!(
        driver.look(&call("fs.read", "other/a.png")).await,
        Err(DriverError::OutOfScope {
            op: "fs.read".to_owned(),
            target: "other/a.png".to_owned()
        })
    );
}

#[tokio::test]
async fn a_driver_without_images_says_so_through_the_channel() {
    let refused = Err(DriverError::Permanent {
        reason: "the driver does not bring images".to_owned(),
    });
    let recorder = Recorder::new();
    let driver = device(Transport::Grpc, recorder).await;
    assert_eq!(driver.look(&call("t.any", "a")).await, refused);
    let failing = Failing::new(DriverError::Unavailable);
    let driver = device(Transport::Grpc, failing).await;
    assert_eq!(driver.look(&call("t.any", "a")).await, refused);
}

#[derive(Default)]
struct Viewer {
    seen: Mutex<Vec<Message>>,
}

impl Driver for Viewer {
    fn describe(&self) -> Manifest {
        core_manifest("viewer")
    }
}

impl CoreDriver for Viewer {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = request.messages;
        stream_of(Ok(CpuResponse {
            text: Some("seen".to_owned()),
            tool_calls: Vec::new(),
            finish: Finish::Stop,
            usage: Usage::default(),
            echo: None,
        }))
    }
}

#[tokio::test]
async fn a_core_gets_the_content_of_an_image() {
    let content = png(&vec![0xff; LARGE]);
    let message = Message {
        images: vec![MessageImage {
            name: "photo".to_owned(),
            at: 5,
            image: ImageRef::of(&content).unwrap(),
            content,
        }],
        ..Message::user("look here")
    };
    let viewer = Arc::new(Viewer::default());
    let driver = core(Transport::Grpc, viewer.clone()).await;
    let request = CpuRequest {
        messages: vec![message.clone()],
        ..request()
    };
    fold(driver.generate(request)).await.unwrap();
    let seen = viewer.seen.lock().unwrap_or_else(PoisonError::into_inner);
    assert!(*seen == [message]);
}
