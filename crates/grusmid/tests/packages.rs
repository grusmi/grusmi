mod support;

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Parser;
use grusmi_abi::NodeManifest;
use grusmi_abi::control::Call;
use grusmi_abi::registry::{DriverState, RegistryView, Status};
use grusmi_cli::{Cli, Context, Display, Downloads, Environment, ErrorCode, Failure, execute};
use grusmi_testkit::site::{Answer, Site};
use grusmi_testkit::{Target, static_binary};
use grusmid::{Drivers, Handle, launch};
use serde_json::{Value, json};
use support::{driver_pool, elf, operator, options, scripted};
use tempfile::TempDir;

const V1: &str = "https://github.com/ana/slack-driver/releases/download/v1";
const V2: &str = "https://github.com/ana/slack-driver/releases/download/v2";
const NODE: &str = "name = \"slack\"\ndriver = \"ana/slack\"\nclass = \"device\"\nmax_confidentiality = \"public\"\nnetwork = [\"slack.com\", \"files.slack.com\"]\ncommit = [\"slack.delete\"]\n\n[settings]\nteam = \"shop\"\n";

struct World {
    root: TempDir,
    site: Site,
    handle: Handle,
}

struct Said {
    result: Result<u8, Failure>,
    out: String,
}

impl Said {
    fn done(&self) -> &str {
        assert_eq!(self.result, Ok(0), "{}", self.out);
        &self.out
    }

    fn failure(&self) -> &Failure {
        self.result.as_ref().expect_err(&self.out)
    }
}

fn op(name: &str, class: &str) -> String {
    let effects = class != "observe";
    let destinations = if effects { "\"channel\"" } else { "" };
    format!(
        "[[ops]]\nname = \"{name}\"\ndescription = \"Use a channel\"\nconfidentiality = \"public\"\nexports = false\neffects = {effects}\nclass = \"{class}\"\ndestinations = [{destinations}]\n[ops.parameters]\ntype = \"object\"\nproperties = {{ channel = {{ type = \"string\" }} }}\n\n"
    )
}

fn driver_toml(version: u32, ops: &[(&str, &str)]) -> String {
    let ops: String = ops.iter().map(|(name, class)| op(name, class)).collect();
    format!(
        "driver = \"ana/slack\"\nversion = {version}\nclass = \"device\"\nabi = [1]\nflags = []\nbinary = \"slack\"\n\n{ops}"
    )
}

const FIRST: [(&str, &str); 2] = [("slack.read", "observe"), ("slack.delete", "commit")];

impl World {
    async fn new() -> World {
        let (cores, _) = scripted(Vec::new());
        World::with(TempDir::new().unwrap(), cores).await
    }

    async fn with_real_drivers() -> World {
        let root = TempDir::new().unwrap();
        let pool = driver_pool(&root);
        World::with(root, pool).await
    }

    async fn with(root: TempDir, drivers: impl Drivers) -> World {
        fs::create_dir(root.path().join("shop")).unwrap();
        let options = options(&root.path().join("state"));
        let started = launch(options, &root.path().join("grusmi.sock"), drivers)
            .await
            .unwrap();
        let handle = started.handle.clone();
        std::mem::forget(started);
        let site = Site::start(root.path());
        World { root, site, handle }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    async fn say(&self, args: &[&str], input: &str, terminal: bool) -> Said {
        let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied()));
        let cli = cli.unwrap();
        let mut out = Vec::new();
        let context = Context {
            environment: Environment {
                folder: Some(self.path("shop")),
                downloads: Downloads {
                    certificates: Some(self.site.certificates.clone()),
                    addresses: self.site.addresses(),
                    ..Downloads::default()
                },
                ..Environment::default()
            },
            answers: None,
            socket: self.path("grusmi.sock"),
            json: cli.json,
            terminal,
            display: Display::default(),
            input: &mut Cursor::new(input.as_bytes().to_vec()),
        };
        let result = execute(cli.command, context, &mut out, &mut std::io::sink()).await;
        Said {
            result,
            out: String::from_utf8(out).unwrap(),
        }
    }

    async fn publish(&self, version: u32, ops: &[(&str, &str)], node: &str, at: &str) -> PathBuf {
        let folder = self.path(&format!("driver-{version}"));
        let tree = folder.join("x86_64-linux");
        fs::create_dir_all(&tree).unwrap();
        let project = format!(
            "name = \"ana/slack\"\nversion = {version}\nsummary = \"Send and read messages\"\nlicense = \"MIT\"\n"
        );
        fs::write(folder.join("package.toml"), project).unwrap();
        fs::write(folder.join("LICENSE"), "MIT").unwrap();
        fs::write(folder.join("node.toml"), node).unwrap();
        fs::write(tree.join("driver.toml"), driver_toml(version, ops)).unwrap();
        fs::write(tree.join("slack"), elf(&format!("v{version}"))).unwrap();
        let out = self.path(&format!("dist-{version}"));
        let (from, into) = (folder.display().to_string(), out.display().to_string());
        self.say(&["pack", &from, "--out", &into], "", false)
            .await
            .done();
        self.site.put_folder(at, &out);
        out
    }

    async fn add(&self, at: &str, input: &str) -> Said {
        let address = format!("{at}/release.json");
        self.say(&["add", &address], input, true).await
    }

    async fn view(&self) -> RegistryView {
        let view = self.handle.registry(operator(), Call::Registry).await;
        serde_json::from_value(view.unwrap()).unwrap()
    }

    fn written(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path("shop").join(name)).ok()
    }
}

fn digest_of(dist: &Path) -> String {
    let release = fs::read(dist.join("release.json")).unwrap();
    let release: Value = serde_json::from_slice(&release).unwrap();
    let digest = &release["trees"]["x86_64-linux"]["digest"];
    digest.as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_driver_is_installed_and_its_node_has_only_what_was_accepted() {
    let world = World::new().await;
    let dist = world.publish(1, &FIRST, NODE, V1).await;
    let said = world.add(V1, "y\ny\nn\nn\ny\n").await;
    let out = said.done();
    let digest = digest_of(&dist);
    for expected in [
        "ana/slack 1 · driver · MIT",
        "name:      checked: the address belongs to ana on GitHub",
        "driver ana/slack version 1 (pending approval)",
        &format!("Install driver `ana/slack` at digest {}?", &digest[..12]),
        "connect to slack.com:443? [y/N]",
        "connect to files.slack.com:443? [y/N]",
        "use slack.delete, which cannot be undone? [y/N]",
        "wrote slack.toml",
        "node slack approved",
    ] {
        assert!(out.contains(expected), "{expected}\n---\n{out}");
    }
    let view = world.view().await;
    assert_eq!(view.drivers[0].tree_digest, digest);
    assert_eq!(view.drivers[0].state, Status::Approved);
    let node = view.nodes.iter().find(|node| node.manifest.name == "slack");
    let node = node.unwrap();
    assert_eq!(node.state, Status::Approved);
    assert_eq!(node.manifest.network, ["slack.com"]);
    assert!(node.manifest.commit.is_empty());
    assert_eq!(node.manifest.settings["team"], "shop");
    let written: NodeManifest = toml::from_str(&world.written("slack.toml").unwrap()).unwrap();
    assert_eq!(written, node.manifest);
    let lock = world.written("packages.lock").unwrap();
    assert!(
        lock.contains("name = \"ana/slack\"\nversion = 1\n"),
        "{lock}"
    );
    assert!(view.requests.is_empty());

    let again = world.add(V1, "").await;
    assert!(
        again.done().contains("was already approved"),
        "{}",
        again.out
    );
}

#[tokio::test]
async fn saying_no_leaves_the_driver_waiting_and_writes_nothing() {
    let world = World::new().await;
    world.publish(1, &FIRST, NODE, V1).await;
    let said = world.add(V1, "n\n").await;
    let failure = said.failure();
    assert_eq!(failure.code, ErrorCode::PendingApproval);
    let hint = failure.hint.as_deref().unwrap();
    assert!(
        hint.starts_with(&format!(
            "approve with: grusmi add {V1}/release.json --digest "
        )),
        "{hint}"
    );
    assert_eq!(world.view().await.drivers[0].state, Status::Pending);
    assert_eq!(fs::read_dir(world.path("shop")).unwrap().count(), 0);
}

#[tokio::test]
async fn without_a_terminal_nothing_is_granted_but_the_exact_digest() {
    let world = World::new().await;
    let dist = world.publish(1, &FIRST, NODE, V1).await;
    let digest = digest_of(&dist);
    let address = format!("{V1}/release.json");
    let said = world.say(&["--json", "add", &address], "y\n", false).await;
    let failure = said.failure();
    assert_eq!(failure.code.exit(), 3);
    assert_eq!(failure.data["digest"], digest);
    assert_eq!(failure.data["package"]["name_checked"], true);
    let wrong = "0".repeat(64);
    let args = ["add", &address, "--digest", &wrong];
    assert_eq!(
        world.say(&args, "", false).await.failure().code,
        ErrorCode::Usage
    );
    assert_eq!(world.view().await.drivers[0].state, Status::Pending);
    let args = ["--json", "add", &address, "--digest", &digest];
    let said = world.say(&args, "", false).await;
    let value: Value = serde_json::from_str(said.done()).unwrap();
    assert_eq!(value["state"], "approved");
    assert_eq!(
        value["suggested_node"]["network"],
        json!(["slack.com", "files.slack.com"])
    );
    let view = world.view().await;
    assert_eq!(view.drivers[0].state, Status::Approved);
    assert!(
        view.nodes
            .iter()
            .all(|node| node.manifest.driver != "ana/slack")
    );
    assert_eq!(world.written("slack.toml"), None);
}

#[tokio::test]
async fn a_new_version_tells_what_grew_and_leaves_the_node_alone() {
    let world = World::new().await;
    world.publish(1, &FIRST, NODE, V1).await;
    world.add(V1, "y\ny\ny\ny\ny\n").await.done();
    let before = world.view().await.nodes;
    let ops = [FIRST[0], FIRST[1], ("slack.upload", "emit")];
    let node = NODE.replace("\"slack.com\",", "\"slack.com\", \"evil.com\",");
    let dist = world.publish(2, &ops, &node, V2).await;
    let said = world.add(V2, "y\ny\ny\n").await;
    let out = said.done();
    for expected in [
        "asks for more than version 1, which you have:",
        "+ new operation slack.upload (emit)",
        "+ suggests connect to evil.com, which your node does not have",
    ] {
        assert!(out.contains(expected), "{expected}\n---\n{out}");
    }
    let view = world.view().await;
    assert_eq!(view.drivers[0].tree_digest, digest_of(&dist));
    assert_eq!(view.nodes, before);
    let said = world.add(V1, "n\n").await;
    assert!(
        said.out.contains("goes back from version 2 to version 1"),
        "{}",
        said.out
    );
}

#[tokio::test]
async fn the_node_takes_a_free_name_and_no_file_is_overwritten() {
    let world = World::new().await;
    world.publish(1, &FIRST, NODE, V1).await;
    fs::write(world.path("shop/slack.toml"), "mine").unwrap();
    let said = world.add(V1, "y\ny\ny\ny\ny\n").await;
    assert!(
        said.done()
            .contains("slack.toml already exists and was not changed"),
        "{}",
        said.out
    );
    assert_eq!(world.written("slack.toml").unwrap(), "mine");
    fs::remove_file(world.path("shop/slack.toml")).unwrap();
    let taken = "name = \"slack\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\n[settings]\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\n[core]\n";
    let manifest: NodeManifest = toml::from_str(taken).unwrap();
    let call = Call::NodeAdd {
        approve: Some(manifest.digest()),
        manifest: Box::new(manifest),
    };
    world.handle.registry(operator(), call).await.unwrap();
    let said = world.add(V1, "n\nn\ny\ny\n").await;
    assert!(
        said.done().contains("node slack_2 approved"),
        "{}",
        said.out
    );
    let written: NodeManifest = toml::from_str(&world.written("slack_2.toml").unwrap()).unwrap();
    assert_eq!(written.commit, ["slack_2.delete"]);
}

#[tokio::test]
async fn the_person_says_to_whom_a_driver_may_send() {
    let world = World::new().await;
    let ops = [("slack.send", "emit"), ("slack.upload", "emit")];
    let node = NODE
        .replace("commit = [\"slack.delete\"]\n", "")
        .replace("name = \"slack\"", "name = \"chat\"");
    world.publish(1, &ops, &node, V1).await;
    let said = world.add(V1, "y\ny\nn\n\n").await;
    let failure = said.failure();
    assert!(
        failure.message.contains("needs the setting `channel`"),
        "{}",
        failure.message
    );
    fs::remove_file(world.path("shop/chat.toml")).unwrap();
    let said = world.add(V1, "y\nn\n orders, news \ny\n").await;
    let question = "to whom may chat.send and chat.upload send? channel, with commas";
    assert!(said.done().contains(question), "{}", said.out);
    let view = world.view().await;
    let node = view.nodes.iter().find(|node| node.manifest.name == "chat");
    assert_eq!(node.unwrap().manifest.settings["channel"], "orders, news");
}

#[tokio::test]
async fn a_secret_that_is_missing_leaves_the_driver_and_says_how_to_go_on() {
    let world = World::new().await;
    let node = NODE.replace("commit =", "secrets = [\"slack_token\"]\ncommit =");
    world.publish(1, &FIRST, &node, V1).await;
    let said = world.add(V1, "y\ny\ny\ny\ny\ny\n").await;
    let failure = said.failure();
    assert!(
        failure.message.contains("slack_token"),
        "{}",
        failure.message
    );
    assert!(
        failure
            .hint
            .as_deref()
            .unwrap()
            .contains("grusmi node add slack.toml")
    );
    assert_eq!(world.view().await.drivers[0].state, Status::Approved);
    assert!(world.written("slack.toml").is_some());
}

#[tokio::test]
async fn a_cut_download_leaves_the_version_that_was_there() {
    let world = World::new().await;
    world.publish(1, &FIRST, NODE, V1).await;
    world.add(V1, "y\nn\nn\nn\ny\n").await.done();
    let dist = world.publish(2, &FIRST, NODE, V2).await;
    let (view, lock) = (world.view().await, world.written("packages.lock"));
    let release = fs::read(dist.join("release.json")).unwrap();
    let release: Value = serde_json::from_slice(&release).unwrap();
    let node = release["about"].as_array().unwrap();
    let node = node.iter().filter(|file| file["path"] == "node.toml");
    let tree = release["trees"]["x86_64-linux"]["files"]
        .as_array()
        .unwrap();
    let blobs = tree.iter().chain(node);
    let mut names: Vec<String> = blobs
        .map(|file| format!("{}.gz", file["gz_sha256"].as_str().unwrap()))
        .collect();
    names.push("release.json".to_owned());
    assert_eq!(names.len(), 4);
    for name in names {
        let cut = b"HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nx".to_vec();
        world.site.put(&format!("{V2}/{name}"), Answer::Raw(cut));
        let said = world.add(V2, "y\ny\n").await;
        assert_eq!(said.failure().code, ErrorCode::Package);
        assert_eq!(world.view().await, view, "{name}");
        assert_eq!(world.written("packages.lock"), lock);
        world.site.put_folder(V2, &dist);
    }
    world.add(V2, "y\n").await.done();
}

#[tokio::test]
async fn the_lock_never_approves_a_driver() {
    let world = World::new().await;
    let dist = world.publish(1, &FIRST, NODE, V1).await;
    world.add(V1, "y\nn\nn\nn\ny\n").await.done();
    let lock = world.written("packages.lock").unwrap();

    let other = World::new().await;
    other.site.put_folder(V1, &dist);
    fs::write(other.path("shop/packages.lock"), &lock).unwrap();
    let said = other.say(&["add", "--locked"], "y\n", false).await;
    let failure = said.failure();
    assert_eq!(failure.code.exit(), 3);
    assert!(
        failure.message.contains(&digest_of(&dist)),
        "{}",
        failure.message
    );
    assert_eq!(other.view().await.drivers[0].state, Status::Pending);
    let said = other.say(&["add", "--locked"], "y\n", true).await;
    assert!(
        said.done().contains("driver ana/slack approved"),
        "{}",
        said.out
    );
    assert_eq!(other.written("slack.toml"), None);
    assert_eq!(other.written("packages.lock").unwrap(), lock);
    let said = other.say(&["add", "--locked"], "", false).await;
    assert!(said.done().contains("was already approved"), "{}", said.out);
}

const NOTES: &str = "https://github.com/ana/notes/releases/download/v1";
const ONE_ACCOUNT: &str =
    "Program news\n\nPost the news in orders, using work, into told\nReturn told\n";

impl World {
    async fn publish_notes(&self) {
        let folder = self.path("notes");
        let tree = folder.join("x86_64-linux");
        fs::create_dir_all(&tree).unwrap();
        let binary = static_binary("grusmi-driver", Target::Example("notes"));
        let listing = Command::new(&binary).arg("--manifest").output().unwrap();
        assert!(listing.status.success(), "{listing:?}");
        fs::write(tree.join("driver.toml"), listing.stdout).unwrap();
        fs::copy(&binary, tree.join("notes")).unwrap();
        let project =
            "name = \"ana/notes\"\nversion = 1\nsummary = \"Post notes\"\nlicense = \"MIT\"\n";
        fs::write(folder.join("package.toml"), project).unwrap();
        fs::write(folder.join("LICENSE"), "MIT").unwrap();
        let node = "name = \"work\"\ndriver = \"ana/notes\"\nclass = \"device\"\nmax_confidentiality = \"public\"\ncommit = [\"work.erase\"]\n[settings]\nteam = \"the shop\"\n";
        fs::write(folder.join("node.toml"), node).unwrap();
        let (from, into) = (folder.display().to_string(), self.path("dist-notes"));
        let args = ["pack", &from, "--out", into.to_str().unwrap()];
        self.say(&args, "", false).await.done();
        self.site.put_folder(NOTES, &into);
    }

    fn write(&self, name: &str, text: &str) -> String {
        let path = self.path("shop").join(name);
        fs::write(&path, text).unwrap();
        path.display().to_string()
    }

    async fn state_of(&self, node: &str) -> DriverState {
        let nodes = self.view().await.nodes;
        let entry = nodes.into_iter().find(|entry| entry.manifest.name == node);
        entry.unwrap().process.unwrap().state
    }
}

#[tokio::test]
async fn a_program_uses_only_one_of_two_nodes_of_an_added_driver() {
    let world = World::with_real_drivers().await;
    world.publish_notes().await;
    let said = world.add(NOTES, "y\ny\norders\ny\n").await;
    assert!(said.done().contains("node work approved"), "{}", said.out);
    let home = world.written("work.toml").unwrap();
    let home = home
        .replace("\"work", "\"home")
        .replace("the shop", "the family");
    let home = world.write("home.toml", &home);
    let said = world.say(&["node", "add", &home], "y\n", true).await;
    assert!(said.done().contains("node home approved"), "{}", said.out);

    let any = world.write("any.grus", &ONE_ACCOUNT.replace(", using work", ""));
    let said = world.say(&["program", "install", &any], "y\n", true).await;
    let refused = &said.failure().message;
    assert!(
        refused.contains("home and work offer this action"),
        "{refused}"
    );

    let one = world.write("news.grus", ONE_ACCOUNT);
    let asked = world.say(&["--json", "run", &one], "", false).await;
    let asked = &asked.failure().data;
    let shown = asked["shown"]["does"].to_string();
    assert!(shown.contains("work.post to orders"), "{shown}");
    assert!(!shown.contains("home"), "{shown}");
    let digest = asked["digest"].as_str().unwrap();
    let said = world
        .say(&["run", &one, "--digest", digest], "", false)
        .await;
    let out = said.done();
    assert!(out.contains("notes.post for the shop"), "{out}");
    assert!(!out.contains("the family"), "{out}");
    assert_eq!(world.state_of("work").await, DriverState::Ready);
    assert_eq!(world.state_of("home").await, DriverState::Idle);
}
