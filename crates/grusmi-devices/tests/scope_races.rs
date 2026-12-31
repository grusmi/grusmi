mod support;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use grusmi_hal::{DeviceCall, DriverError};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde_json::json;
use support::{Place, scoped_call};

const ATTEMPTS: u32 = 4000;
const BUDGET: Duration = Duration::from_secs(4);

macro_rules! in_every_place {
    ($($name:ident)*) => {
        mod in_a_node {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $name() {
                super::$name(super::Place::node()).await;
            })*
        }

        mod in_a_copy {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $name() {
                super::$name(super::Place::copy()).await;
            })*
        }
    };
}

in_every_place! {
    a_symlink_swapped_in_during_a_read_never_leaks_outside_the_scope
    a_symlink_swapped_in_during_a_write_never_writes_outside_the_scope
    a_path_swapped_after_the_kernel_decided_is_refused
}

struct Swapper {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Swapper {
    fn exchange(first: PathBuf, second: PathBuf) -> Swapper {
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !running.load(Ordering::Relaxed) {
                renameat_with(CWD, &first, CWD, &second, RenameFlags::EXCHANGE).unwrap();
            }
        });
        Swapper {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Swapper {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn swapping(place: Place) -> Place {
    let root = place.path();
    std::fs::create_dir_all(root.join("reports/inner")).unwrap();
    std::fs::write(root.join("reports/inner/x.txt"), "public").unwrap();
    std::fs::create_dir_all(root.join("secret")).unwrap();
    std::fs::write(root.join("secret/x.txt"), "TOPSECRET").unwrap();
    symlink("../secret", root.join("reports/swap")).unwrap();
    place
}

fn secret_entries(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root.join("secret"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

async fn a_symlink_swapped_in_during_a_read_never_leaks_outside_the_scope(place: Place) {
    let place = swapping(place);
    let root = place.path();
    let files = &place.driver;
    let swapper = Swapper::exchange(root.join("reports/inner"), root.join("reports/swap"));
    let sent = scoped_call(
        &place.op("read"),
        &json!({ "path": "reports/inner/x.txt" }),
        &["in reports/"],
    );
    let deadline = Instant::now() + BUDGET;
    let mut leaked = 0u32;
    for _ in 0..ATTEMPTS {
        if Instant::now() > deadline {
            break;
        }
        if let Ok(text) = files.call(&sent).await
            && text == "TOPSECRET"
        {
            leaked += 1;
        }
    }
    drop(swapper);
    assert_eq!(leaked, 0);
}

async fn a_symlink_swapped_in_during_a_write_never_writes_outside_the_scope(place: Place) {
    let place = swapping(place);
    let root = place.path();
    let files = &place.driver;
    let swapper = Swapper::exchange(root.join("reports/inner"), root.join("reports/swap"));
    let sent = scoped_call(
        &place.op("write"),
        &json!({ "path": "reports/inner/x.txt", "content": "OWNED" }),
        &["in reports/"],
    );
    let deadline = Instant::now() + BUDGET;
    for _ in 0..ATTEMPTS {
        if Instant::now() > deadline {
            break;
        }
        let _ = files.call(&sent).await;
        let secret = std::fs::read_to_string(root.join("secret/x.txt")).unwrap();
        assert_eq!(secret, "TOPSECRET");
        assert_eq!(secret_entries(root), vec!["x.txt".to_owned()]);
    }
    drop(swapper);
}

fn decided_call(op: &str, arguments: serde_json::Value, decided: Option<String>) -> DeviceCall {
    DeviceCall {
        resolved: decided,
        ..support::call(op, &arguments)
    }
}

async fn a_path_swapped_after_the_kernel_decided_is_refused(place: Place) {
    let root = place.path();
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::write(root.join("notes/x.txt"), "public").unwrap();
    std::fs::create_dir_all(root.join("secret")).unwrap();
    std::fs::write(root.join("secret/x.txt"), "TOPSECRET").unwrap();
    let files = &place.driver;
    let path = json!({ "path": "notes/x.txt" });
    let decided = files.resolve(&place.op("read"), &path).await.unwrap();
    assert_eq!(decided.as_deref(), Some("notes/x.txt"));
    std::fs::rename(root.join("notes"), root.join("parked")).unwrap();
    symlink("secret", root.join("notes")).unwrap();
    let read = files
        .call(&decided_call(&place.op("read"), path, decided.clone()))
        .await;
    assert!(
        matches!(read, Err(DriverError::Permanent { .. })),
        "{read:?}"
    );
    let written = files
        .call(&decided_call(
            &place.op("write"),
            json!({ "path": "notes/x.txt", "content": "OWNED" }),
            decided,
        ))
        .await;
    assert!(
        matches!(written, Err(DriverError::Permanent { .. })),
        "{written:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("secret/x.txt")).unwrap(),
        "TOPSECRET"
    );
}
