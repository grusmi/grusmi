#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Cursor, Write};

use clap::Parser;
use grusmi_abi::control::{Call, Client, Installed, ProgramRow, ProgramState, Request, Response};
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::registry::RequestKind;
use grusmi_abi::review::review;
use grusmi_abi::schedule::Pausing;
use grusmi_cli::{
    Allowed, Answers, Cli, Context, Display, Environment, McpServer, Seen, Size, Typed, execute,
    seen_on_install,
};
use grusmi_devices::prefixed_files_manifest;
use grusmi_lang::{CompileError, Phrases, compile};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::net::UnixListener;

pub const ID: &str = "program-shop-dddddddddddd";

#[derive(Clone, Debug, Default)]
pub struct Written {
    pub source: String,
    pub parts: BTreeMap<String, String>,
}

impl Written {
    pub fn new(source: &str, part: &str) -> Written {
        let part = Some(part).filter(|part| !part.is_empty());
        let parts = part.map(|part| ("ana/reply".to_owned(), part.to_owned()));
        Written {
            source: source.to_owned(),
            parts: parts.into_iter().collect(),
        }
    }
}

fn storing() -> OpSpec {
    OpSpec {
        name: "db.write".to_owned(),
        description: "store".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" }, "table": { "type": "string" } },
            "required": ["text", "table"],
        }),
        confidentiality: grusmi_abi::Confidentiality::Confidential,
        exports: false,
        effects: true,
        class: OpClass::Change,
        mode: None,
        destinations: vec!["table".to_owned()],
        phrases: vec!["Store {text} in {table}".to_owned()],
        returns: None,
    }
}

pub fn installed(
    written: &Written,
    before: Option<&Installed>,
    pauses: Vec<Pausing>,
) -> Result<Installed, CompileError> {
    let mut ops = prefixed_files_manifest("fs", true).ops;
    ops.push(storing());
    let phrases = Phrases::new(&ops)
        .unwrap()
        .with_parts(written.parts.clone());
    let executable = compile(&written.source, &phrases)?;
    let find = |name: &str| ops.iter().find(|op| op.name == name);
    Ok(Installed {
        name: "shop".to_owned(),
        digest: "d".repeat(64),
        can: executable.can_text(),
        permissions: executable.permissions(),
        state: ProgramState::Pending,
        request: Some(ID.to_owned()),
        previous_can: before.map(|before| before.can.clone()),
        pending_digest: None,
        unoffered: Vec::new(),
        review: Some(review(&executable, &find)),
        previous_review: before.and_then(|before| before.review.clone()),
        pauses,
    })
}

fn row(from: &Installed, state: ProgramState) -> ProgramRow {
    ProgramRow {
        name: from.name.clone(),
        goal: None,
        inputs: Vec::new(),
        digest: from.digest.clone(),
        can: from.can.clone(),
        permissions: from.permissions.clone(),
        allowed: Vec::new(),
        readers: Vec::new(),
        state,
        problem: None,
        review: from.review.clone(),
        pauses: from.pauses.clone(),
    }
}

fn item(from: &Installed, exe: Option<&str>) -> InboxItem {
    InboxItem::Install {
        id: ID.to_owned(),
        request: RequestKind::Program,
        name: from.name.clone(),
        digest: from.digest.clone(),
        can: from.can.clone(),
        permissions: from.permissions.clone(),
        review: from.review.clone().map(Box::new),
        previous_review: from.previous_review.clone().map(Box::new),
        previous_can: from.previous_can.clone(),
        pauses: from.pauses.clone(),
        requested_by: Client {
            uid: 1000,
            exe: exe.map(str::to_owned),
        },
        created_ms: 1,
    }
}

struct NobodyTypes;

impl Answers for NobodyTypes {
    fn discard(&mut self) {}

    fn poll(&mut self) -> io::Result<Typed> {
        Ok(Typed::Closed)
    }
}

struct OneAnswer {
    text: Vec<u8>,
    input: Option<DuplexStream>,
}

impl Write for OneAnswer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.text.extend_from_slice(bytes);
        if bytes.ends_with(b"\n") {
            self.input = None;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Shop {
    dir: TempDir,
    pub seen: Seen,
    pub now: Installed,
}

impl Shop {
    pub fn new(
        written: &Written,
        now: Installed,
        before: Option<&Installed>,
        exe: Option<&str>,
    ) -> Shop {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("shop.grus"), &written.source).unwrap();
        for (name, text) in &written.parts {
            let path = dir.path().join(format!("{name}.grus"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let approved = before.map(|before| row(before, ProgramState::Approved));
        let rows: Vec<ProgramRow> = approved
            .into_iter()
            .chain([row(&now, ProgramState::Pending)])
            .collect();
        let waiting = json!([item(&now, exe)]);
        let listener = UnixListener::bind(dir.path().join("grusmi.sock")).unwrap();
        let seen = seen_on_install(&now);
        let sent = now.clone();
        tokio::spawn(async move {
            let reply = |call: &Call| match call {
                Call::Inbox => waiting.clone(),
                Call::Programs => json!(rows),
                Call::ProgramInstall { .. } | Call::ProgramCheck { .. } => json!(sent),
                _ => json!({}),
            };
            while let Ok((stream, _)) = listener.accept().await {
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let request = Request::parse(&line).unwrap();
                    let answer = Response::result(request.id, reply(&request.call));
                    let line = format!("{}\n", answer.to_line());
                    writer.write_all(line.as_bytes()).await.unwrap();
                }
            }
        });
        Shop { dir, seen, now }
    }

    pub async fn cli(&self, args: &[&str]) -> String {
        self.cli_in(80, args).await
    }

    pub async fn cli_in(&self, width: usize, args: &[&str]) -> String {
        let file = self.dir.path().join("shop.grus").display().to_string();
        let args = args
            .iter()
            .map(|arg| if *arg == "FILE" { &file } else { *arg });
        let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args)).unwrap();
        let (mut out, mut asked) = (Vec::new(), Vec::new());
        let context = Context {
            environment: Environment::default(),
            answers: Some(&mut NobodyTypes),
            socket: self.dir.path().join("grusmi.sock"),
            json: cli.json,
            terminal: !cli.json,
            display: Display {
                terminal: !cli.json,
                size: Size { width, height: 24 },
                ..Display::default()
            },
            input: &mut Cursor::new(b"n\n".to_vec()),
        };
        if let Err(failure) = execute(cli.command, context, &mut out, &mut asked).await {
            writeln!(out, "{}", json!(failure.data)).unwrap();
        }
        String::from_utf8([asked, out].concat()).unwrap()
    }

    pub async fn mcp(&self, tool: &str, arguments: Value) -> Value {
        let meta = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let params = json!({ "name": tool, "arguments": arguments, "_meta": meta });
        let asked = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        let environment = Environment {
            socket: Some(self.dir.path().join("grusmi.sock")),
            ..Environment::default()
        };
        let (mut input, theirs) = duplex(1 << 20);
        let asked = format!("{asked}\n");
        input.write_all(asked.as_bytes()).await.unwrap();
        let mut out = OneAnswer {
            text: Vec::new(),
            input: Some(input),
        };
        McpServer::new(environment, Allowed::ALL)
            .serve(BufReader::new(theirs), &mut out)
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&out.text).unwrap();
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    }
}
