#[path = "support/nodes.rs"]
mod nodes;
#[path = "support/stock.rs"]
mod stock;
mod support;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use grusmi_abi::control::JobStatus;
use grusmi_sandbox::fingerprint;
use nodes::{add_node, stopped};
use stock::{Opening, Shop, WAITS, stock_server, survey};
use support::decide;
use tempfile::TempDir;
use tokio::time::{Instant, sleep};

const PATIENCE: Duration = Duration::from_secs(60);
const LOOK: &str = "Look around, into seen\nReturn seen";
const TAKE: &str =
    "Set aside \"30\" of \"flour\"\nHold \"go\"\nCount \"flour\", into left\nReturn left";
const GIVEN_BY_PODMAN: [&str; 5] = ["HOME", "HOSTNAME", "PATH", "TERM", "container"];

fn podman(arguments: &[&str]) -> String {
    let output = Command::new("podman").args(arguments).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct Image(String);

impl Image {
    fn of_the_server() -> Image {
        let folder = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        fs::copy(stock_server(), folder.path().join("stock")).unwrap();
        let layer = folder.path().join("layer.tar");
        let packed = Command::new("tar")
            .arg("--create")
            .arg("--file")
            .arg(&layer)
            .arg("--directory")
            .arg(folder.path())
            .arg("stock")
            .status()
            .unwrap();
        assert!(packed.success());
        let id = podman(&["import", "--quiet", layer.to_str().unwrap()]);
        Image(if id.starts_with("sha256:") {
            id
        } else {
            format!("sha256:{id}")
        })
    }

    fn opening<'o>(&'o self, words: &'o [&'o str]) -> Opening<'o> {
        Opening {
            podman: Path::new("podman"),
            image: &self.0,
            words,
            at_once: 4,
        }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = Command::new("podman").args(["rmi", &self.0]).output();
    }
}

fn boxes_of(state: &Path) -> usize {
    let kernel = fingerprint(&state.canonicalize().unwrap());
    let filter = format!("--filter=label=grusmi.kernel={kernel}");
    podman(&["ps", "--all", "--quiet", &filter]).lines().count()
}

async fn until(what: &str, holds: impl Fn() -> bool) {
    let limit = Instant::now() + PATIENCE;
    while !holds() {
        assert!(Instant::now() < limit, "{what}");
        sleep(Duration::from_millis(100)).await;
    }
}

async fn no_box_is_left(state: &Path) {
    until("no box is left", || boxes_of(state) == 0).await;
}

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn a_server_reaches_only_its_folders_and_changes_only_what_the_node_says() {
    let image = Image::of_the_server();
    let mut shop = Shop::open(&image.opening(&[])).await;
    fs::write(shop.shelf.path().join("stock.txt"), "rye bread 7\n").unwrap();
    let left = shop.answer("left", "Count \"rye bread\", into left\nReturn left");
    assert_eq!(left.await, "7 rye bread");
    let seen = shop.answer("look", LOOK).await;
    for expected in [
        "network: no",
        "its own files: no",
        "temporary files: yes",
        "read the folder: yes",
        "write in the folder: no",
    ] {
        assert!(seen.contains(expected), "{seen}");
    }
    let names = seen.split_once("environment: ").unwrap().1;
    for name in names.split_whitespace() {
        assert!(GIVEN_BY_PODMAN.contains(&name), "{seen}");
    }
    let mark = shop.shelf.path().join("mark");
    assert!(!mark.exists());
    let server_box = shop.node.server_box.as_mut().unwrap();
    server_box.folders[0].change = true;
    add_node(shop.handle(), &shop.node).await;
    let seen = shop.answer("look_again", LOOK).await;
    assert!(seen.contains("write in the folder: yes"), "{seen}");
    assert!(mark.exists());
    no_box_is_left(shop.state.path()).await;
    stopped(shop.daemon).await;
}

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn jobs_at_once_have_their_own_boxes_and_none_is_left() {
    let image = Image::of_the_server();
    let mut shop = Shop::unprovided(&image.opening(&[])).await;
    shop.node.server_box.as_mut().unwrap().folders[0].change = true;
    let surveyed = survey(shop.handle(), &shop.node, true).await.unwrap();
    let node = stock::signed(&shop.node, &surveyed);
    add_node(shop.handle(), &node).await;
    no_box_is_left(shop.state.path()).await;
    let first = shop.run("take", TAKE).await;
    let second = shop.run("take", TAKE).await;
    let waits = shop.shelf.path().join(WAITS);
    until("both wait", || {
        fs::read_to_string(&waits).is_ok_and(|waits| waits.lines().count() == 2)
    })
    .await;
    assert_eq!(boxes_of(shop.state.path()), 2);
    shop.bring("go");
    for job in [first, second] {
        let ended = shop.ended(job).await;
        assert_eq!(ended.output.as_deref(), Some("10 flour"), "{ended:?}");
    }
    no_box_is_left(shop.state.path()).await;
    stopped(shop.daemon).await;
}

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn a_server_that_takes_too_much_memory_or_cannot_start_is_told() {
    let image = Image::of_the_server();
    let shop = Shop::open(&image.opening(&[])).await;
    let told = shop.failure("fill", "Fill \"300\" of memory, into said\nReturn said");
    let told = told.await;
    assert!(
        told.contains("it was killed, as happens to one that goes over its 64 MiB"),
        "{told}"
    );
    assert!(told.contains("it may have taken effect"), "{told}");
    let mut other = shop.node.clone();
    other.ops.clear();
    other.server_box.as_mut().unwrap().run = vec!["/nothing".to_owned()];
    let refused = survey(shop.handle(), &other, true).await.unwrap_err();
    assert!(
        refused.message.contains("its box did not start"),
        "{refused:?}"
    );
    no_box_is_left(shop.state.path()).await;
    stopped(shop.daemon).await;
}

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn a_killed_daemon_leaves_boxes_that_the_next_one_removes() {
    let image = Image::of_the_server();
    let mut shop = Shop::unprovided(&image.opening(&["--stubborn"])).await;
    shop.node.server_box.as_mut().unwrap().folders[0].change = true;
    let surveyed = survey(shop.handle(), &shop.node, true).await.unwrap();
    let node = stock::signed(&shop.node, &surveyed);
    add_node(shop.handle(), &node).await;
    let waits = shop.shelf.path().join(WAITS);
    let asked_for = || fs::read_to_string(&waits).unwrap_or_default();
    let both_wait = async || until("both wait", || asked_for().lines().count() == 2).await;
    let programs = [
        ("looks", "Watch \"go\", into said\nReturn said"),
        ("changes", "Hold \"go\", into said\nReturn said"),
    ];
    let (closed, jobs) = shop.killed_when(&programs, both_wait).await;
    assert_eq!(boxes_of(closed.state.path()), 2);
    let shop = closed.open().await;
    let asked = shop.approvals().await;
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("a restart interrupted"), "{asked:?}");
    until("the one that looks is repeated", || {
        asked_for().lines().count() == 3
    })
    .await;
    assert_eq!(boxes_of(shop.state.path()), 1);
    shop.bring("go");
    let looked = shop.ended(jobs[0]).await;
    assert_eq!(looked.output.as_deref(), Some("it came"), "{looked:?}");
    decide(shop.handle(), jobs[1], true).await;
    assert_eq!(shop.ended(jobs[1]).await.status, JobStatus::Failed);
    no_box_is_left(shop.state.path()).await;
    assert_eq!(asked_for().lines().count(), 3);
    stopped(shop.daemon).await;
}
