use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{env, fs, io, process, thread};

use serde_json::{Map, Value, json};

const CURRENT: &str = "2026-07-28";
const EARLIER: &str = "2025-06-18";
const SHELF: &str = "stock.txt";
const ORDERS: &str = "orders.txt";
const WAITS: &str = "waits.txt";
const OUTSIDE: &str = "1.1.1.1:80";
const LONGEST_WAIT: Duration = Duration::from_secs(120);

struct Stock {
    left: BTreeMap<String, i64>,
    folder: Option<PathBuf>,
    is_earlier: bool,
}

fn tool(name: &str, description: &str, parameters: &[(&str, &str)], annotations: &Value) -> Value {
    let properties: Map<String, Value> = parameters
        .iter()
        .map(|(name, kind)| ((*name).to_owned(), json!({ "type": kind })))
        .collect();
    let required: Vec<&str> = parameters.iter().map(|(name, _)| *name).collect();
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required },
        "annotations": annotations,
    })
}

fn tools() -> Value {
    let (reads, adds, other) = (
        json!({ "readOnlyHint": true }),
        json!({ "destructiveHint": false }),
        json!({}),
    );
    json!([
        tool(
            "count",
            "How many of a product are left",
            &[("product", "string")],
            &reads
        ),
        tool(
            "reserve",
            "Set some of a product aside",
            &[("product", "string"), ("amount", "integer")],
            &adds
        ),
        tool(
            "discard",
            "Forget a product for good",
            &[("product", "string")],
            &other
        ),
        tool("look_around", "What this server can reach", &[], &reads),
        tool("leave", "End at once", &[("code", "integer")], &reads),
        tool(
            "wait_for",
            "Wait for a file of the folder",
            &[("file", "string")],
            &other
        ),
        tool("fill", "Take memory", &[("megabytes", "integer")], &other),
    ])
}

fn shelf(folder: Option<&Path>) -> BTreeMap<String, i64> {
    let written = folder.and_then(|folder| fs::read_to_string(folder.join(SHELF)).ok());
    let written = written.unwrap_or_else(|| "flour 40\nyeast 2\n".to_owned());
    let entries = written.lines().filter_map(|line| {
        let (product, amount) = line.rsplit_once(' ')?;
        Some((product.to_owned(), amount.parse().ok()?))
    });
    entries.collect()
}

fn outcome(name: &str, tried: io::Result<()>) -> String {
    match tried {
        Ok(()) => format!("{name}: yes"),
        Err(error) => format!("{name}: no, {}", error.kind()),
    }
}

fn note(folder: &Path, file: &str, line: &str) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    let mut notes = options.append(true).create(true).open(folder.join(file))?;
    writeln!(notes, "{line}")
}

impl Stock {
    fn count(&self, product: &str) -> String {
        let left = self.left.get(product).copied().unwrap_or_default();
        format!("{left} {product}")
    }

    fn reserve(&mut self, product: &str, amount: i64) -> Result<String, String> {
        let left = self.left.entry(product.to_owned()).or_default();
        if *left < amount {
            return Err(format!("only {left} {product} left"));
        }
        *left -= amount;
        if let Some(folder) = &self.folder {
            note(folder, ORDERS, &format!("{product} {amount}"))
                .map_err(|error| format!("cannot write the order: {error}"))?;
        }
        Ok(format!("reserved {amount} {product}"))
    }

    fn look_around(&self) -> String {
        let outside: SocketAddr = OUTSIDE.parse().expect("the address is written well");
        let network = TcpStream::connect_timeout(&outside, Duration::from_secs(2)).map(drop);
        let mut seen = vec![
            outcome("network", network),
            outcome("its own files", fs::write("/mark", "")),
            outcome("temporary files", fs::write("/tmp/mark", "")),
        ];
        if let Some(folder) = &self.folder {
            seen.push(outcome("read the folder", fs::read_dir(folder).map(drop)));
            seen.push(outcome(
                "write in the folder",
                fs::write(folder.join("mark"), ""),
            ));
        }
        let names: Vec<String> = env::vars().map(|(name, _)| name).collect();
        seen.push(format!("environment: {}", names.join(" ")));
        seen.join("\n")
    }

    fn wait_for(&self, file: &str) -> Result<String, String> {
        let folder = self.folder.as_deref().ok_or("there is no folder")?;
        let _ = note(folder, WAITS, file);
        let limit = Instant::now() + LONGEST_WAIT;
        while !folder.join(file).exists() {
            if Instant::now() > limit {
                return Err("it never came".to_owned());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok("it came".to_owned())
    }

    fn call(&mut self, name: &str, arguments: &Value) -> Result<String, String> {
        let text = |key: &str| arguments[key].as_str().unwrap_or_default().to_owned();
        let number = |key: &str| arguments[key].as_i64().unwrap_or_default();
        match name {
            "count" => Ok(self.count(&text("product"))),
            "reserve" => self.reserve(&text("product"), number("amount")),
            "discard" => {
                self.left.remove(&text("product"));
                Ok("discarded".to_owned())
            }
            "look_around" => Ok(self.look_around()),
            "leave" => {
                eprintln!("the shelf fell");
                process::exit(i32::try_from(number("code")).unwrap_or(1));
            }
            "wait_for" => self.wait_for(&text("file")),
            "fill" => {
                let size = usize::try_from(number("megabytes")).unwrap_or_default() << 20;
                let filled = vec![1_u8; size];
                Ok(format!(
                    "{} bytes",
                    filled.iter().filter(|b| **b == 1).count()
                ))
            }
            other => Err(format!("no tool {other}")),
        }
    }

    fn answer(&mut self, question: &Value) -> Option<Value> {
        let id = question.get("id")?.clone();
        let refused = |code: i64, message: &str| json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
        let result = match question["method"].as_str().unwrap_or_default() {
            "server/discover" if !self.is_earlier => json!({
                "resultType": "complete",
                "supportedVersions": [CURRENT],
                "capabilities": { "tools": {} },
            }),
            "initialize" if self.is_earlier => json!({
                "protocolVersion": EARLIER,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "stock", "version": "1" },
            }),
            "tools/list" => json!({ "resultType": "complete", "tools": tools() }),
            "tools/call" => {
                let params = &question["params"];
                let name = params["name"].as_str().unwrap_or_default();
                let called = self.call(name, &params["arguments"]);
                let is_error = called.is_err();
                let text = called.unwrap_or_else(|problem| problem);
                json!({
                    "resultType": "complete",
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error,
                })
            }
            _ => return Some(refused(-32_601, "method not found")),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }
}

fn main() {
    let (flags, folders): (Vec<String>, Vec<String>) =
        env::args().skip(1).partition(|word| word.starts_with("--"));
    let is = |flag: &str| flags.iter().any(|given| given == flag);
    let folder = folders.first().map(PathBuf::from);
    let mut stock = Stock {
        left: shelf(folder.as_deref()),
        folder,
        is_earlier: is("--earlier"),
    };
    if is("--chatty") {
        println!("Stock server ready");
    }
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let question: Value = serde_json::from_str(&line).unwrap_or_default();
        if let Some(answer) = stock.answer(&question) {
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{answer}").and_then(|()| out.flush());
        }
    }
    while is("--stubborn") {
        thread::sleep(Duration::from_secs(1));
    }
}
