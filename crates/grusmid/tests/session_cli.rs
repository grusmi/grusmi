#[path = "support/nodes.rs"]
mod nodes;
#[path = "../../grusmi-driver-mcp/tests/support/office.rs"]
mod office;
#[path = "../../grusmi-driver-mcp/tests/support/server.rs"]
mod server;
#[path = "support/signing.rs"]
mod signing;
mod support;

use std::fs;
use std::io::{self, Cursor, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use clap::Parser;
use grusmi_cli::{Answers, Cli, Context, Display, Environment, ErrorCode, Failure, Typed, execute};
use grusmid::{Service, launch};
use office::Office;
use serde_json::{Value, json};
use server::Server;
use support::{FakeClock, driver_pool, install_driver, options, packaged};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Mutex as Turn, MutexGuard};

static PORTS: Turn<()> = Turn::const_new(());

#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<u8>>>);

impl Screen {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn address(&self) -> Option<String> {
        let text = self.text();
        let mut lines = text.lines().map(str::trim);
        let address = lines.find(|line| line.starts_with("https://") && line.contains("state="))?;
        text.contains("paste it here").then(|| address.to_owned())
    }
}

impl Write for Screen {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Browser,
    Paste,
    Nothing,
}

struct Person {
    office: Office,
    screen: Screen,
    way: Way,
    lines: Vec<String>,
    is_done: bool,
}

async fn browse(address: String) {
    let (_, rest) = address.split_once("://localhost:").unwrap();
    let (port, target) = rest.split_once('/').unwrap();
    let port: u16 = port.parse().unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!("GET /{target} HTTP/1.1\r\nHost: localhost\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer).await;
    assert!(answer.contains("Go back to the terminal"), "{answer}");
}

impl Answers for Person {
    fn discard(&mut self) {}

    fn poll(&mut self) -> io::Result<Typed> {
        if let Some(line) = self.lines.pop() {
            return Ok(Typed::Line(line));
        }
        let Some(address) = self.screen.address().filter(|_| !self.is_done) else {
            return Ok(Typed::Nothing);
        };
        self.is_done = true;
        let answer = self.office.consent(&address);
        match self.way {
            Way::Browser => {
                tokio::spawn(browse(answer));
            }
            Way::Paste => {
                self.lines.push(format!("  {answer}\n"));
                self.lines.push("what do I paste?\n".to_owned());
                self.lines.push("\n".to_owned());
            }
            Way::Nothing => {}
        }
        Ok(Typed::Nothing)
    }
}

struct Home {
    folder: TempDir,
    service: Service,
    office: Office,
    server: Server,
    _turn: MutexGuard<'static, ()>,
}

struct Shown {
    text: String,
    failure: Option<Failure>,
}

impl Home {
    async fn open() -> Home {
        let turn = PORTS.lock().await;
        let folder = TempDir::new().unwrap();
        let server = Server::open().await;
        let office = Office::before(server.address).await;
        let mut options = options(&folder.path().join("state"));
        options.clock = Arc::new(FakeClock::at(signing::START));
        let socket = folder.path().join("grusmi.sock");
        let service = launch(options, &socket, driver_pool(&folder))
            .await
            .unwrap();
        install_driver(&service.handle, packaged("grusmi-driver-mcp", "mcp")).await;
        Home {
            folder,
            service,
            office,
            server,
            _turn: turn,
        }
    }

    fn socket(&self) -> PathBuf {
        self.folder.path().join("grusmi.sock")
    }

    fn place(&self) -> String {
        format!("localhost:{}", self.office.address.port())
    }

    async fn grusmi(&self, args: &[&str], typed: &str, way: Way) -> Shown {
        let cli = Cli::try_parse_from([&["grusmi"], args].concat()).unwrap();
        let screen = Screen::default();
        let mut person = Person {
            office: self.office.clone(),
            screen: screen.clone(),
            way,
            lines: Vec::new(),
            is_done: false,
        };
        let terminal = !cli.json;
        let context = Context {
            environment: Environment {
                home: Some(self.folder.path().to_path_buf()),
                ..Environment::default()
            },
            answers: terminal.then_some(&mut person as &mut dyn Answers),
            socket: self.socket(),
            json: cli.json,
            terminal,
            display: Display::default(),
            input: &mut Cursor::new(typed.to_owned().into_bytes()),
        };
        let mut out = screen.clone();
        let mut err = screen.clone();
        let ended = execute(cli.command, context, &mut out, &mut err).await;
        Shown {
            text: screen.text(),
            failure: ended.err(),
        }
    }

    fn start<'a>(&self, more: &[&'a str]) -> Vec<String> {
        let mut args: Vec<String> = ["session", "start", "shop"].map(str::to_owned).into();
        args.extend([
            "--mcp".to_owned(),
            self.office.url(),
            "--network".to_owned(),
            format!("{}/private", self.place()),
            "--ca-file".to_owned(),
            self.office.root.display().to_string(),
        ]);
        args.extend(more.iter().map(|word| (*word).to_owned()));
        args
    }

    async fn starts(&self, more: &[&str], typed: &str, way: Way) -> Shown {
        let args = self.start(more);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.grusmi(&args, typed, way).await
    }

    async fn json(&self, args: &[&str]) -> Value {
        let shown = self
            .grusmi(&[&["--json"], args].concat(), "", Way::Nothing)
            .await;
        assert_eq!(shown.failure, None);
        serde_json::from_str(&shown.text).unwrap()
    }
}

#[tokio::test]
async fn a_person_signs_in_from_the_browser_and_drafts_a_node() {
    let home = Home::open().await;
    let shown = home.starts(&[], "y\ny\ny\n", Way::Browser).await;
    assert_eq!(shown.failure, None, "{}", shown.text);
    let place = home.place();
    for line in [
        format!("Go to {place}? it is an address of your own network [y/N]"),
        format!("{place} asks you to sign in"),
        format!("  sign in at:   {place}"),
        "  permissions:  read (the server does not say what it covers)".to_owned(),
        "  as client:    https://grusmi.com/oauth/client.json".to_owned(),
        "signed in as user u-1, workspace \"Bakery\"".to_owned(),
        "session shop kept".to_owned(),
        format!(
            "next: grusmi node draft shop --mcp {} --session shop --network {place}/private --ca-file {}",
            home.office.url(),
            home.office.root.display()
        ),
    ] {
        assert!(shown.text.contains(&line), "{line}\n{}", shown.text);
    }
    assert!(!shown.text.contains("hunter2"), "{}", shown.text);

    let list = home.grusmi(&["session", "list"], "", Way::Nothing).await;
    assert!(list.text.contains("user u-1, workspace \"Bakery\""));
    assert!(list.text.contains("open"), "{}", list.text);
    let show = home
        .grusmi(&["session", "show", "shop"], "", Way::Nothing)
        .await;
    assert!(show.text.contains("session shop (open)"), "{}", show.text);
    let row = &home.json(&["session", "show", "shop"]).await["session"];
    assert_eq!(row["signed_in"]["account"]["named"]["user"], json!("u-1"));
    assert!(!row.to_string().contains("hunter2"), "{row}");

    let url = home.office.url();
    let network = format!("{place}/private");
    let root = home.office.root.display().to_string();
    let draft = [
        "node",
        "draft",
        "tracker",
        "--mcp",
        &url,
        "--session",
        "shop",
        "--network",
        &network,
        "--ca-file",
        &root,
    ];
    let tools = home.grusmi(&draft, "y\n", Way::Nothing).await;
    assert_eq!(tools.failure, None, "{}", tools.text);
    assert!(tools.text.contains("docs_search"), "{}", tools.text);
    assert!(
        tools.text.contains("--session shop --network"),
        "{}",
        tools.text
    );
    let draft = [&["--json"], &draft[..], &["--tool", "docs_search"]].concat();
    let bare = home.grusmi(&draft, "", Way::Nothing).await.failure.unwrap();
    let digest = bare.hint.unwrap();
    let digest = digest.rsplit(' ').next().unwrap();
    let drafted = home
        .json(&[&draft[1..], &["--digest", digest]].concat())
        .await;
    let text = drafted["file"].as_str().unwrap();
    assert!(text.contains("session = \"shop\""), "{text}");
    let text: String = text
        .lines()
        .filter(|line| !line.starts_with("suggested"))
        .map(|line| format!("{line}\n"))
        .collect();
    let file = home.folder.path().join("tracker.toml");
    fs::write(&file, &text).unwrap();
    let path = file.display().to_string();
    let added = home
        .grusmi(&["node", "add", &path], "y\n", Way::Nothing)
        .await;
    assert_eq!(added.failure, None, "{}", added.text);
    for line in [
        "  session:             shop\n",
        "  account:             user u-1, workspace \"Bakery\"\n",
        "  permissions:         read\n",
    ] {
        assert!(added.text.contains(line), "{line}{}", added.text);
    }
    let compared = home
        .grusmi(&["node", "draft", "tracker", "--compare"], "", Way::Nothing)
        .await;
    assert_eq!(compared.failure, None, "{}", compared.text);
    assert!(
        compared.text.contains("session = \"shop\""),
        "{}",
        compared.text
    );
    assert!(!compared.text.contains("signed_in"), "{}", compared.text);
    assert!(!home.server.seen("tools/list").is_empty());
    let doctor = home.json(&["doctor"]).await;
    let checks = doctor["checks"].as_array().unwrap();
    let session = checks.iter().find(|check| check["name"] == "session shop");
    assert_eq!(session.unwrap()["status"], "ok", "{doctor}");

    let renewed = home
        .grusmi(&["session", "renew", "shop"], "y\n", Way::Nothing)
        .await;
    assert_eq!(renewed.failure, None, "{}", renewed.text);
    assert!(renewed.text.contains("session shop renewed"));
    let ended = home
        .grusmi(&["session", "end", "shop"], "", Way::Nothing)
        .await;
    assert!(
        ended.text.contains("its keys were closed in the server"),
        "{}",
        ended.text
    );
    assert!(ended.text.contains("cannot work without it: tracker"));
    let doctor = home.json(&["doctor"]).await;
    let checks = doctor["checks"].as_array().unwrap();
    let node = checks.iter().find(|check| check["name"] == "node tracker");
    assert_eq!(
        node.unwrap()["fix"],
        "grusmi session start shop",
        "{doctor}"
    );
    home.service.stop().await.unwrap();
}

#[tokio::test]
async fn a_person_in_another_machine_pastes_the_last_address() {
    let home = Home::open().await;
    let shown = home.starts(&[], "y\ny\ny\n", Way::Paste).await;
    assert_eq!(shown.failure, None, "{}", shown.text);
    assert!(
        shown
            .text
            .contains("that is not the answer of this sign-in"),
        "{}",
        shown.text
    );
    assert!(shown.text.contains("session shop kept"), "{}", shown.text);
    home.service.stop().await.unwrap();
}

#[tokio::test]
async fn nothing_is_kept_without_a_yes() {
    let home = Home::open().await;
    for (typed, left) in [
        ("n\n", "nothing was asked there"),
        ("y\nn\n", "nothing was done"),
        ("y\ny\nn\n", "nothing was kept"),
    ] {
        let shown = home.starts(&[], typed, Way::Browser).await;
        let failure = shown.failure.unwrap();
        assert_eq!(failure.code, ErrorCode::PendingApproval);
        assert!(failure.message.contains(left), "{}", failure.message);
    }
    assert_eq!(home.office.visits("/revoke").len(), 1);
    let list = home.grusmi(&["session", "list"], "", Way::Nothing).await;
    assert_eq!(list.text.trim(), "no sessions");
    home.service.stop().await.unwrap();
}

#[tokio::test]
async fn the_person_chooses_when_the_server_does_not_say() {
    let home = Home::open().await;
    home.office.change(|script| script.scope = None);
    let shown = home.starts(&[], "y\n", Way::Nothing).await;
    let failure = shown.failure.unwrap();
    assert!(
        failure.message.contains("it offers: read, write"),
        "{failure:?}"
    );
    assert!(failure.hint.unwrap().ends_with("--scope <scope>"));
    let shown = home
        .starts(&["--scope", "write"], "y\ny\ny\n", Way::Browser)
        .await;
    assert_eq!(shown.failure, None, "{}", shown.text);
    assert!(shown.text.contains("  permissions:  write"));
    home.service.stop().await.unwrap();
}

#[tokio::test]
async fn without_a_terminal_nobody_signs_in() {
    let home = Home::open().await;
    let args = home.start(&[]);
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    args.insert(0, "--json");
    for args in [args, vec!["--json", "session", "renew", "shop"]] {
        let shown = home.grusmi(&args, "y\ny\ny\n", Way::Browser).await;
        let failure = shown.failure.unwrap();
        assert_eq!(failure.code, ErrorCode::PendingApproval);
        assert!(failure.message.starts_with("only a person"), "{failure:?}");
        assert!(failure.hint.unwrap().contains("grusmi session"));
    }
    assert!(home.office.visits("/mcp").is_empty());
    home.service.stop().await.unwrap();
}
