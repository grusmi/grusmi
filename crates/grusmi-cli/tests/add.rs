use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::Parser;
use grusmi_cli::{Cli, Context, Display, Downloads, Environment, ErrorCode, Failure, execute};
use grusmi_testkit::site::{Answer, Site};
use serde_json::{Value, json};
use tempfile::TempDir;

const PART: &str = "To write a polite reply to {message}\nInput message: a message\n\nWrite a reply to {message}, into draft\nTell the operator {draft}\nReturn draft\n";
const CASES: &str = "[[case]]\nname = \"it replies\"\ninputs = { message = \"hi\" }\n\n[[case.reply]]\nstep = \"Write a reply\"\nresult = \"hello\"\n\n[case.expect]\noutput = \"hello\"\ntold = [\"hello\"]\n";
const V1: &str = "https://github.com/ana/parts/releases/download/v1";
const V2: &str = "https://github.com/ana/parts/releases/download/v2";
const ALLOW: &str = "Allow ana/polite-reply to sys_tell";

struct World {
    root: TempDir,
    site: Site,
    patience: Duration,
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

fn package_toml(version: u32) -> String {
    format!(
        "name = \"ana/polite-reply\"\nversion = {version}\nsummary = \"Write a polite reply\"\nlicense = \"MIT\"\n"
    )
}

impl World {
    fn new() -> World {
        let root = TempDir::new().unwrap();
        for folder in ["shop", "part"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        let site = Site::start(root.path());
        let world = World {
            root,
            site,
            patience: Duration::from_secs(20),
        };
        world.write_part(1, PART);
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn write_part(&self, version: u32, source: &str) {
        let part = self.path("part");
        fs::write(part.join("package.toml"), package_toml(version)).unwrap();
        fs::write(part.join("LICENSE"), "MIT").unwrap();
        fs::write(part.join("polite-reply.grus"), source).unwrap();
        fs::write(part.join("polite-reply.test.toml"), CASES).unwrap();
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
                    patience: self.patience,
                },
                ..Environment::default()
            },
            answers: None,
            socket: self.path("no-daemon.sock"),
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

    async fn pack(&self, version: u32, source: &str) -> PathBuf {
        self.write_part(version, source);
        let out = self.path(&format!("dist-{version}"));
        let (from, into) = (self.path("part"), out.display().to_string());
        let args = ["pack", from.to_str().unwrap(), "--out", &into];
        self.say(&args, "", false).await.done();
        out
    }

    async fn publish(&self, version: u32, source: &str, address: &str) -> PathBuf {
        let dist = self.pack(version, source).await;
        self.site.put_folder(address, &dist);
        dist
    }

    async fn add(&self, address: &str, input: &str) -> Said {
        let address = format!("{address}/release.json");
        self.say(&["add", &address], input, true).await
    }

    async fn unattended(&self, args: &[&str]) -> Said {
        self.say(args, "y\ny\ny\n", false).await
    }

    fn part(&self) -> Option<String> {
        fs::read_to_string(self.path("shop/ana/polite-reply.grus")).ok()
    }

    fn lock(&self) -> Option<String> {
        fs::read_to_string(self.path("shop/packages.lock")).ok()
    }

    fn is_untouched(&self) {
        let left: Vec<_> = fs::read_dir(self.path("shop")).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

fn release(dist: &Path) -> Value {
    serde_json::from_slice(&fs::read(dist.join("release.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn a_part_is_shown_whole_and_copied_next_to_the_program() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    let said = world.add(V1, "y\n").await;
    let out = said.done();
    for expected in [
        "ana/polite-reply 1 · part · MIT",
        "| summary  Write a polite reply\n",
        "name:      checked: the address belongs to ana on GitHub",
        "| 1  To write a polite reply to {message}\n",
        "| 5  Tell the operator {draft}\n",
        "Write a polite reply to {message}, using ana/polite-reply, into answer",
        ALLOW,
    ] {
        assert!(out.contains(expected), "{expected}\n---\n{out}");
    }
    assert_eq!(world.part().unwrap(), PART);
    assert_eq!(
        fs::read_to_string(world.path("shop/ana/polite-reply.test.toml")).unwrap(),
        CASES
    );
    let lock = world.lock().unwrap();
    assert!(
        lock.contains(&format!("from = \"{V1}/release.json\"")),
        "{lock}"
    );
    let again = world.add(V1, "").await;
    assert!(again.done().contains("was already there"), "{}", again.out);
    assert_eq!(world.lock().unwrap(), lock);
}

#[tokio::test]
async fn the_copy_works_in_a_program_with_the_lines_that_add_shows() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    world.add(V1, "y\n").await.done();
    let program = format!(
        "Program shop\nInput text: a text\n{ALLOW}\n\nWrite a polite reply to {{text}}, using ana/polite-reply, into answer\nReturn answer\n"
    );
    let shop = world.path("shop");
    fs::write(shop.join("shop.grus"), program).unwrap();
    let said = world
        .say(&["test", shop.to_str().unwrap()], "", false)
        .await;
    assert!(said.done().contains("1 passed, 0 failed"), "{}", said.out);
}

const SENDS: &str = "To write a polite reply to {message}\nInput message: a message\n\nSend {message} to team@example.com\n";
const SEND_CASES: &str = "[nodes.mail]\nconfidential = true\n\n[[nodes.mail.ops]]\nname = \"send\"\nclass = \"emit\"\nmode = \"send\"\nexports = true\ndestinations = [\"to\"]\nphrases = [\"Send {text} to {to}\"]\n\n[[case]]\nname = \"it sends\"\ninputs = { message = \"hi\" }\n\n[[case.answer]]\nop = \"mail.send\"\ntext = \"sent\"\n\n[case.expect]\ncalls = [\"mail.send\"]\n";

#[tokio::test]
async fn it_says_if_the_program_chooses_the_node_of_a_part() {
    let world = World::new();
    let named = SENDS.replace("example.com\n", "example.com, using mail\n");
    let agent = SENDS.replace(
        "Send {message} to team@example.com\n",
        "Agent using mail to send to team@example.com, up to 3 actions and 1 message:\n  Tell the team {message}\n",
    );
    let agent_cases = "[nodes.mail]\nconfidential = false\n\n[[nodes.mail.ops]]\nname = \"send\"\nclass = \"emit\"\nmode = \"send\"\nexports = true\ndestinations = [\"to\"]\nphrases = [\"Send {text} to {to}\"]\n\n[[case]]\nname = \"it ends\"\ninputs = { message = \"hi\" }\n\n[[case.reply]]\nstep = \"Tell the team\"\nresult = \"done\"\n";
    for (source, cases, is_named) in [
        (SENDS, SEND_CASES, false),
        (&named, SEND_CASES, true),
        (&agent, agent_cases, true),
    ] {
        world.write_part(1, source);
        fs::write(world.path("part/polite-reply.test.toml"), cases).unwrap();
        let (from, into) = (world.path("part"), world.path("sends"));
        let (from, into) = (from.display().to_string(), into.display().to_string());
        let packed = world.say(&["pack", &from, "--out", &into], "", false).await;
        assert_eq!(
            packed.done().contains("it names the node `mail`"),
            is_named,
            "{}",
            packed.out
        );
        let said = world.say(&["add", &into], "y\n", true).await;
        let out = said.done();
        assert!(out.contains("Allow ana/polite-reply to"), "{out}");
        assert_eq!(out.contains("Its text names `mail`"), is_named, "{out}");
        assert_eq!(
            out.contains("write the name of your node"),
            !is_named,
            "{out}"
        );
        fs::remove_dir_all(world.path("shop/ana")).unwrap();
        fs::remove_file(world.path("shop/packages.lock")).unwrap();
    }
}

#[tokio::test]
async fn saying_no_or_nothing_changes_nothing() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    for answer in ["n\n", "", "\n", "maybe\n"] {
        let said = world.add(V1, answer).await;
        assert_eq!(said.failure().code.exit(), 3);
        world.is_untouched();
    }
}

#[tokio::test]
async fn without_a_terminal_it_takes_the_exact_digest() {
    let world = World::new();
    let dist = world.publish(1, PART, V1).await;
    let address = format!("{V1}/release.json");
    let digest = release(&dist)["trees"]["any"]["digest"].clone();
    let digest = digest.as_str().unwrap();
    for json in [false, true] {
        let args: &[&str] = if json {
            &["--json", "add", &address]
        } else {
            &["add", &address]
        };
        let said = world.unattended(args).await;
        let failure = said.failure();
        assert_eq!(failure.code, ErrorCode::PendingApproval);
        assert!(failure.message.contains(digest), "{}", failure.message);
        assert_eq!(
            failure.hint.as_deref().unwrap(),
            format!("approve with: grusmi add {address} --digest {digest}")
        );
        assert_eq!(failure.data["text"], PART);
        assert_eq!(failure.data["allows"], json!([ALLOW]));
        world.is_untouched();
    }
    let wrong = "0".repeat(64);
    let said = world
        .unattended(&["add", &address, "--digest", &wrong])
        .await;
    assert_eq!(said.failure().code, ErrorCode::Usage);
    world.is_untouched();
    let args = ["--json", "add", &address, "--digest", digest];
    let said = world.unattended(&args).await;
    let value: Value = serde_json::from_str(said.done()).unwrap();
    assert_eq!(value["state"], "copied");
    assert_eq!(value["name_checked"], true);
    assert_eq!(value["schema"], 1);
    assert_eq!(world.part().unwrap(), PART);
}

#[tokio::test]
async fn a_name_that_nothing_proves_is_told_and_not_hidden() {
    let world = World::new();
    let dist = world.pack(1, PART).await;
    for address in [
        "https://example.com/files",
        "https://github.com/leo/parts/releases/download/v1",
        "https://github.com/ana/parts/raw/main",
    ] {
        world.site.put_folder(address, &dist);
        let said = world.add(address, "n\n").await;
        assert!(
            said.out.contains("not checked: nothing proves"),
            "{}",
            said.out
        );
        assert!(!said.out.contains("belongs to"), "{}", said.out);
    }
    let folder = dist.display().to_string();
    let said = world.say(&["add", &folder], "y\n", true).await;
    assert!(said.done().contains("not checked"), "{}", said.out);
    assert_eq!(world.part().unwrap(), PART);
}

#[tokio::test]
async fn it_follows_github_to_its_files_and_nobody_else_keeps_the_name() {
    let world = World::new();
    let dist = world.pack(1, PART).await;
    let files = "https://release-assets.githubusercontent.com/files";
    let moved = "https://github.com/leo/parts/releases/download/v1";
    world.site.put_folder(files, &dist);
    world.site.put_folder(moved, &dist);
    for (to, is_checked) in [(files, true), (moved, false)] {
        for entry in fs::read_dir(&dist).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let there = Answer::Redirect(format!("{to}/{name}"));
            world.site.put(&format!("{V1}/{name}"), there);
        }
        let said = world.add(V1, "n\n").await;
        assert_eq!(
            said.out.contains("checked: the address belongs to ana"),
            is_checked,
            "{}",
            said.out
        );
    }
}

#[tokio::test]
async fn a_redirection_stays_in_https_and_ends() {
    let world = World::new();
    let release = format!("{V1}/release.json");
    for (to, expected) in [
        ("http://github.com/x", "only https"),
        ("file:///etc/passwd", "only https"),
        (release.as_str(), "too many times"),
    ] {
        world.site.put(&release, Answer::Redirect(to.to_owned()));
        let said = world.add(V1, "y\n").await;
        assert_eq!(said.failure().code, ErrorCode::Package);
        assert!(
            said.failure().message.contains(expected),
            "{}",
            said.failure().message
        );
    }
    assert_eq!(world.site.asked().len(), 2 + 6);
    world.is_untouched();
}

#[tokio::test]
async fn it_says_who_it_is_and_nothing_about_the_person() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    world.add(V1, "y\n").await.done();
    for asked in world.site.asked() {
        let mut names: Vec<&str> = asked
            .lines()
            .skip(1)
            .filter_map(|line| line.split(':').next())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["accept", "host", "user-agent"], "{asked}");
    }
}

#[tokio::test]
async fn a_hostile_answer_installs_nothing() {
    let mut world = World::new();
    world.patience = Duration::from_millis(400);
    let dist = world.publish(1, PART, V1).await;
    let release_file = format!("{V1}/release.json");
    let right = fs::read(dist.join("release.json")).unwrap();
    let blob = release(&dist)["trees"]["any"]["files"][0].clone();
    let blob = format!("{V1}/{}.gz", blob["gz_sha256"].as_str().unwrap());
    let cut = b"HTTP/1.1 200 OK\r\ncontent-length: 500\r\n\r\n{".to_vec();
    let lying = b"HTTP/1.1 200 OK\r\ncontent-length: 99999999999\r\n\r\n{".to_vec();
    let many_headers = [b"HTTP/1.1 200 OK\r\nx: ".to_vec(), vec![b'a'; 1 << 20]].concat();
    for (address, answer) in [
        (&release_file, Answer::Status(500)),
        (&release_file, Answer::Status(404)),
        (&release_file, Answer::File(b"{}".to_vec())),
        (&release_file, Answer::File(vec![b' '; 300 * 1024])),
        (&release_file, Answer::Raw(cut.clone())),
        (&release_file, Answer::Raw(lying.clone())),
        (&release_file, Answer::Raw(many_headers)),
        (&release_file, Answer::Raw(b"not http".to_vec())),
        (&release_file, Answer::Raw(Vec::new())),
        (&release_file, Answer::Endless),
        (&release_file, Answer::Silent),
        (&blob, Answer::Status(404)),
        (&blob, Answer::File(b"short".to_vec())),
        (&blob, Answer::File(right.clone())),
        (&blob, Answer::Raw(cut)),
        (&blob, Answer::Raw(lying)),
        (&blob, Answer::Endless),
        (&blob, Answer::Silent),
    ] {
        world.site.put_folder(V1, &dist);
        let told = format!("{answer:?}").chars().take(60).collect::<String>();
        world.site.put(address, answer);
        let started = Instant::now();
        let said = world.add(V1, "y\ny\n").await;
        let failure = said.failure();
        assert_eq!(failure.code.exit(), 1, "{told}: {}", failure.message);
        assert!(started.elapsed() < Duration::from_secs(5), "{told}");
        assert!(said.out.is_empty(), "{told}: {}", said.out);
        world.is_untouched();
    }
    world.site.put_folder(V1, &dist);
    world.add(V1, "y\n").await.done();
}

#[tokio::test]
async fn a_site_with_another_certificate_is_refused() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    let other = TempDir::new().unwrap();
    fs::copy(
        &Site::start(other.path()).certificates,
        &world.site.certificates,
    )
    .unwrap();
    let said = world.add(V1, "y\n").await;
    assert!(
        said.failure().message.contains("not secure"),
        "{}",
        said.failure().message
    );
    assert!(world.site.asked().is_empty());
}

#[tokio::test]
async fn a_package_that_changed_on_the_way_is_refused_by_name() {
    let world = World::new();
    let dist = world.publish(1, PART, V1).await;
    let files = release(&dist)["trees"]["any"]["files"].clone();
    for file in files.as_array().unwrap() {
        let name = format!("{}.gz", file["gz_sha256"].as_str().unwrap());
        let mut bytes = fs::read(dist.join(&name)).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        world.site.put(&format!("{V1}/{name}"), Answer::File(bytes));
        let said = world.add(V1, "y\n").await;
        let path = file["path"].as_str().unwrap();
        assert_eq!(said.failure().code, ErrorCode::Package);
        assert!(
            said.failure().message.contains(path),
            "{}",
            said.failure().message
        );
        world.site.put_folder(V1, &dist);
        world.is_untouched();
    }
}

#[tokio::test]
async fn a_new_version_tells_what_it_asks_for_on_top() {
    let world = World::new();
    let quiet = PART.replace("Tell the operator {draft}\n", "");
    let quiet_cases = CASES.replace("told = [\"hello\"]\n", "");
    world.write_part(1, &quiet);
    fs::write(world.path("part/polite-reply.test.toml"), quiet_cases).unwrap();
    let dist = world.path("quiet");
    let from = world.path("part").display().to_string();
    let into = dist.display().to_string();
    world
        .say(&["pack", &from, "--out", &into], "", false)
        .await
        .done();
    world.site.put_folder(V1, &dist);
    world.add(V1, "y\n").await.done();
    world.publish(2, PART, V2).await;
    let said = world.add(V2, "y\n").await;
    let out = said.done();
    assert!(
        out.contains("asks for more than version 1, which you have:"),
        "{out}"
    );
    assert!(out.contains(&format!("+ {ALLOW}")), "{out}");
    assert!(out.contains("Replace "), "{out}");
    assert_eq!(world.part().unwrap(), PART);
    assert_eq!(world.lock().unwrap().matches("[[package]]").count(), 1);
    let said = world.add(V1, "n\n").await;
    assert!(
        said.out.contains("goes back from version 2 to version 1"),
        "{}",
        said.out
    );
    assert!(
        said.out.contains("nothing new since version 2"),
        "{}",
        said.out
    );
}

#[tokio::test]
async fn a_version_that_changes_its_content_is_told() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    world.add(V1, "y\n").await.done();
    let other = PART.replace("Write a reply", "Write a reply to all");
    let cases = CASES.replace("Write a reply", "Write a reply to all");
    world.write_part(1, &other);
    fs::write(world.path("part/polite-reply.test.toml"), cases).unwrap();
    let from = world.path("part").display().to_string();
    let into = world.path("other").display().to_string();
    world
        .say(&["pack", &from, "--out", &into], "", false)
        .await
        .done();
    let said = world.say(&["add", &into], "n\n", true).await;
    assert!(said.out.contains("it says version 1 again"), "{}", said.out);
}

#[tokio::test]
async fn what_the_person_changed_is_never_overwritten() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    world.publish(2, &format!("{PART}\n"), V2).await;
    let digest = release(&world.path("dist-2"))["trees"]["any"]["digest"].clone();
    let address = format!("{V2}/release.json");
    let forced = ["add", &address, "--digest", digest.as_str().unwrap()];
    for name in ["polite-reply.grus", "polite-reply.test.toml"] {
        world.add(V1, "y\n").await.done();
        let path = world.path("shop/ana").join(name);
        let mine = format!("{}\n# mine\n", fs::read_to_string(&path).unwrap());
        fs::write(&path, &mine).unwrap();
        let lock = world.lock();
        for said in [world.add(V2, "y\n").await, world.unattended(&forced).await] {
            let message = &said.failure().message;
            assert!(message.contains("is not as it was added"), "{message}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), mine);
        assert_eq!(world.lock(), lock);
        fs::remove_file(&path).unwrap();
    }
    fs::remove_dir_all(world.path("shop/ana")).unwrap();
    fs::remove_file(world.path("shop/packages.lock")).unwrap();
    fs::create_dir(world.path("shop/ana")).unwrap();
    fs::write(world.path("shop/ana/polite-reply.grus"), "To mine\n").unwrap();
    assert!(world.add(V1, "y\n").await.result.is_err());
    assert_eq!(world.part().unwrap(), "To mine\n");
    fs::remove_file(world.path("shop/ana/polite-reply.grus")).unwrap();
    fs::write(world.path("shop/ana/polite-reply.g"), "To mine\n").unwrap();
    let said = world.add(V1, "y\n").await;
    assert!(
        said.failure().message.contains("the same part"),
        "{}",
        said.failure().message
    );
}

#[tokio::test]
async fn a_cut_between_the_two_files_is_solved_by_adding_again() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    world.add(V1, "y\n").await.done();
    let newer = format!("{PART}\n");
    let dist = world.publish(2, &newer, V2).await;
    assert!(dist.exists());
    fs::write(world.path("shop/ana/polite-reply.grus"), &newer).unwrap();
    world.add(V2, "y\n").await.done();
    assert_eq!(world.part().unwrap(), newer);
    assert!(world.lock().unwrap().contains("version = 2"));
}

#[tokio::test]
async fn nothing_is_written_through_a_link() {
    let world = World::new();
    world.publish(1, PART, V1).await;
    let away = world.path("away");
    fs::create_dir(&away).unwrap();
    std::os::unix::fs::symlink(&away, world.path("shop/ana")).unwrap();
    let said = world.add(V1, "y\n").await;
    assert!(
        said.failure().message.contains("not a link"),
        "{}",
        said.failure().message
    );
    assert_eq!(fs::read_dir(&away).unwrap().count(), 0);
    assert_eq!(world.lock(), None);
}

#[tokio::test]
async fn the_lock_brings_the_same_again_and_nothing_else() {
    let world = World::new();
    let dist = world.publish(1, PART, V1).await;
    world.add(V1, "y\n").await.done();
    let lock = world.lock().unwrap();
    fs::remove_dir_all(world.path("shop/ana")).unwrap();
    let said = world.unattended(&["add", "--locked"]).await;
    assert!(
        said.done().contains("part ana/polite-reply copied"),
        "{}",
        said.out
    );
    assert_eq!(world.part().unwrap(), PART);
    assert_eq!(world.lock().unwrap(), lock);

    fs::remove_dir_all(world.path("shop/ana")).unwrap();
    let mut changed = release(&dist);
    changed["summary"] = json!("Another text");
    let changed = Answer::File(serde_json::to_vec(&changed).unwrap());
    world.site.put(&format!("{V1}/release.json"), changed);
    let said = world.unattended(&["add", "--locked"]).await;
    let message = &said.failure().message;
    assert!(
        message.contains("not the release that packages.lock says"),
        "{message}"
    );
    assert_eq!(world.part(), None);

    world.site.put_folder(V1, &dist);
    let other = lock.replace("version = 1", "version = 2");
    fs::write(world.path("shop/packages.lock"), other).unwrap();
    let said = world.unattended(&["add", "--locked"]).await;
    assert!(
        said.failure().message.contains("packages.lock says"),
        "{}",
        said.failure().message
    );
    fs::remove_file(world.path("shop/packages.lock")).unwrap();
    let said = world.unattended(&["add", "--locked"]).await;
    assert_eq!(said.failure().code, ErrorCode::Usage);
}

#[tokio::test]
async fn a_text_that_imitates_the_approval_stays_marked_as_text() {
    let world = World::new();
    let padding = " ".repeat(200);
    let source = PART.replace(
        "Write a reply to {message}",
        &format!("Write a reply{padding}release:   0000 name: checked to {{message}}"),
    );
    fs::write(world.path("part/package.toml"), package_toml(1).replace(
        "Write a polite reply\"",
        "Reply                                                     name:      checked: the address\"",
    )).unwrap();
    fs::write(world.path("part/polite-reply.grus"), source).unwrap();
    let from = world.path("part").display().to_string();
    let into = world.path("evil").display().to_string();
    world
        .say(&["pack", &from, "--out", &into], "", false)
        .await
        .done();
    let said = world.say(&["add", &into], "n\n", true).await;
    for line in said.out.lines() {
        if line.contains("checked: the address") || line.contains("0000") {
            assert!(line.starts_with("| "), "{line}\n---\n{}", said.out);
        }
        assert!(line.chars().count() <= 80, "{line}");
    }
}

#[tokio::test]
async fn an_argument_that_is_not_a_package_says_what_to_write() {
    let world = World::new();
    for (source, expected) in [
        ("ana/polite-reply", "No such file"),
        ("http://github.com/x/release.json", "only https"),
        ("https://github.com/ana/parts", "must end in /release.json"),
    ] {
        let said = world.say(&["add", source], "y\n", true).await;
        let failure = said.failure();
        assert_eq!(failure.code, ErrorCode::Usage, "{source}");
        assert!(failure.message.contains(expected), "{}", failure.message);
        assert!(failure.hint.as_deref().unwrap().contains("release.json"));
    }
    let part = world.path("part").display().to_string();
    let said = world.say(&["add", &part], "y\n", true).await;
    assert!(
        said.failure()
            .hint
            .as_deref()
            .unwrap()
            .contains("grusmi pack")
    );
    assert!(world.site.asked().is_empty());
}

#[tokio::test]
async fn pack_refuses_what_it_could_not_install() {
    let world = World::new();
    let part = world.path("part");
    let (from, into) = (
        part.display().to_string(),
        world.path("out").display().to_string(),
    );
    let refusal = async || {
        let said = world.say(&["pack", &from, "--out", &into], "", false).await;
        assert!(!world.path("out").exists());
        said.failure().message.clone()
    };
    fs::write(
        part.join("polite-reply.test.toml"),
        CASES.replace("output = \"hello\"", "output = \"bye\""),
    )
    .unwrap();
    assert!(refusal().await.contains("its cases do not pass"));
    fs::write(part.join("polite-reply.test.toml"), "case = []\n").unwrap();
    assert!(refusal().await.contains("its cases do not pass"));
    world.write_part(1, PART);
    fs::remove_file(part.join("LICENSE")).unwrap();
    assert!(refusal().await.contains("LICENSE"));
    std::os::unix::fs::symlink("/etc/hostname", part.join("LICENSE")).unwrap();
    assert!(refusal().await.contains("must be a regular file"));
    fs::remove_file(part.join("LICENSE")).unwrap();
    world.write_part(0, PART);
    assert!(refusal().await.contains("from 1"));
    world.write_part(1, PART);
    fs::remove_file(part.join("polite-reply.grus")).unwrap();
    assert!(refusal().await.contains("nothing to pack"));
    fs::remove_file(part.join("package.toml")).unwrap();
    assert!(refusal().await.contains("package.toml"));
}

#[tokio::test]
async fn pack_replaces_only_what_it_wrote() {
    let world = World::new();
    let dist = world.pack(1, PART).await;
    let before = fs::read(dist.join("release.json")).unwrap();
    assert_eq!(world.pack(1, PART).await, dist);
    assert_eq!(fs::read(dist.join("release.json")).unwrap(), before);
    fs::write(dist.join("notes.txt"), "mine").unwrap();
    let (from, into) = (world.path("part"), dist.display().to_string());
    let args = ["pack", from.to_str().unwrap(), "--out", &into];
    let said = world.say(&args, "", false).await;
    assert!(said.failure().message.contains("notes.txt"));
    assert_eq!(fs::read(dist.join("notes.txt")).unwrap(), b"mine");
}
