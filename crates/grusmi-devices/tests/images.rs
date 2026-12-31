mod support;

use std::fs;
use std::sync::{Arc, Mutex};

use grusmi_abi::device::Manifest;
use grusmi_abi::{Confidentiality, ImageRef, LARGEST_IMAGE};
use grusmi_devices::{Answer, DeviceTable, Fetch, Fetched, FileDriver, HttpDriver, Seen};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError, IMAGES_FLAG};
use grusmi_testkit::images::{jpeg, png, webp};
use serde_json::json;
use support::{call, scoped_call};
use tempfile::TempDir;
use url::Url;

fn files(folder: &TempDir) -> DeviceTable {
    let mut table = DeviceTable::new();
    let driver = FileDriver::new(folder.path(), true).unwrap();
    table.register(Arc::new(driver)).unwrap();
    table
}

fn reading(path: &str) -> DeviceCall {
    call("fs.read", &json!({ "path": path }))
}

fn failed(reason: &str) -> Result<Seen, Answer> {
    Err(Answer::Failed(reason.to_owned()))
}

#[tokio::test]
async fn an_image_file_is_seen_whole() {
    let folder = TempDir::new().unwrap();
    let table = files(&folder);
    let large = png(&vec![0xff; 3 * 1024 * 1024]);
    for content in [png(b"x"), jpeg(b"x"), webp(b"x"), large] {
        fs::write(folder.path().join("photo"), &content).unwrap();
        let image = ImageRef::of(&content).unwrap();
        assert_eq!(
            table.look(&reading("photo")).await,
            Ok(Seen { image, content })
        );
    }
}

#[tokio::test]
async fn the_extension_does_not_make_an_image() {
    let folder = TempDir::new().unwrap();
    let table = files(&folder);
    let whole = png(b"pixels");
    let cases = [
        (b"hello".to_vec(), "is not a PNG, JPEG or WebP image"),
        (Vec::new(), "is empty"),
        (
            whole[..whole.len() - 6].to_vec(),
            "is an image that was cut",
        ),
        (png(&vec![0; LARGEST_IMAGE]), "is larger than 8 MiB"),
    ];
    for (content, problem) in cases {
        fs::write(folder.path().join("photo.png"), content).unwrap();
        assert_eq!(
            table.look(&reading("photo.png")).await,
            failed(&format!("`photo.png` {problem}"))
        );
    }
}

#[tokio::test]
async fn an_image_keeps_the_limits_of_its_node() {
    let folder = TempDir::new().unwrap();
    let table = files(&folder);
    fs::write(folder.path().join("photo.png"), png(b"x")).unwrap();
    let elsewhere = scoped_call("fs.read", &json!({ "path": "photo.png" }), &["in photos/"]);
    assert_eq!(
        table.look(&elsewhere).await,
        Err(Answer::OutOfScope {
            op: "fs.read".to_owned(),
            target: "photo.png".to_owned()
        })
    );
    assert_eq!(
        table.look(&reading("missing.png")).await,
        failed("`missing.png` is not a file")
    );
    let writing = call("fs.write", &json!({ "path": "a.png", "content": "x" }));
    assert_eq!(
        table.look(&writing).await,
        failed("`fs.write` does not bring images")
    );
    assert!(!folder.path().join("a.png").exists());
}

#[tokio::test]
async fn reading_text_keeps_its_own_limit() {
    let folder = TempDir::new().unwrap();
    let table = files(&folder);
    fs::write(folder.path().join("long.txt"), vec![b'a'; 1024 * 1024 + 1]).unwrap();
    assert_eq!(
        table.answer(&reading("long.txt")).await,
        Answer::Failed("`long.txt` is larger than 1 MiB".to_owned())
    );
}

struct Site {
    status: u16,
    body: Vec<u8>,
    limits: Mutex<Vec<usize>>,
}

impl Fetch for Site {
    fn fetch<'a>(&'a self, _: Url, limit: usize) -> BoxFuture<'a, Result<Fetched, DriverError>> {
        self.limits.lock().unwrap().push(limit);
        let fetched = Fetched {
            status: self.status,
            body: self.body.clone(),
        };
        Box::pin(async move { Ok(fetched) })
    }
}

fn site(status: u16, body: Vec<u8>) -> (Arc<Site>, DeviceTable) {
    let site = Arc::new(Site {
        status,
        body,
        limits: Mutex::default(),
    });
    let driver = HttpDriver::with_fetch(["example.com"], site.clone()).unwrap();
    let mut table = DeviceTable::new();
    table.register(Arc::new(driver)).unwrap();
    (site, table)
}

fn fetching(url: &str) -> DeviceCall {
    call("http.get", &json!({ "url": url }))
}

#[tokio::test]
async fn an_image_is_fetched_with_its_own_limit() {
    let content = jpeg(b"x");
    let (site, table) = site(200, content.clone());
    let url = "https://example.com/a.jpg";
    let seen = table.look(&fetching(url)).await.unwrap();
    assert_eq!(seen.content, content);
    table.answer(&fetching(url)).await;
    assert_eq!(*site.limits.lock().unwrap(), [LARGEST_IMAGE, 1024 * 1024]);
}

#[tokio::test]
async fn a_page_that_is_not_an_image_is_refused() {
    let (_, table) = site(200, b"<html>".to_vec());
    assert_eq!(
        table.look(&fetching("https://example.com/a.png")).await,
        failed("`example.com` is not a PNG, JPEG or WebP image")
    );
    let (_, table) = site(404, png(b"x"));
    assert_eq!(
        table.look(&fetching("https://example.com/a.png")).await,
        failed("the server answered 404 Not Found")
    );
}

struct Blind(FileDriver);

impl Driver for Blind {
    fn describe(&self) -> Manifest {
        let mut manifest = self.0.describe();
        manifest.flags.retain(|flag| flag != IMAGES_FLAG);
        manifest
    }
}

impl DeviceDriver for Blind {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        self.0.call(call)
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        self.0.look(call)
    }
}

#[tokio::test]
async fn a_driver_that_does_not_announce_images_is_never_asked_for_one() {
    let folder = TempDir::new().unwrap();
    fs::write(folder.path().join("photo.png"), png(b"x")).unwrap();
    let mut table = DeviceTable::new();
    let driver = Blind(FileDriver::new(folder.path(), false).unwrap());
    table
        .register_as("fs", Arc::new(driver), Confidentiality::Public)
        .unwrap();
    assert_eq!(
        table.look(&reading("photo.png")).await,
        failed("`fs.read` does not bring images")
    );
}
