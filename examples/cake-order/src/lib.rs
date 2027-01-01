use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::PathBuf;

use serde_json::{Value, json};

const REVISION: &str = "2026-07-28";
const FILE: &str = "stock.txt";
const METHOD_NOT_FOUND: i64 = -32_601;

type Shelf = BTreeMap<String, u64>;

pub struct Stock {
    folder: PathBuf,
}

fn tools() -> Value {
    let product = json!({ "type": "string", "description": "As the shelf names it" });
    json!([
        {
            "name": "list",
            "description": "Every product with how many are left",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "count",
            "description": "How many of a product are left",
            "inputSchema": {
                "type": "object",
                "properties": { "product": product },
                "required": ["product"],
            },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "reserve",
            "description": "Set some of a product aside",
            "inputSchema": {
                "type": "object",
                "properties": { "product": product, "amount": { "type": "integer", "minimum": 1 } },
                "required": ["product", "amount"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
        },
        {
            "name": "empty",
            "description": "Forget everything on the shelf",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
        },
    ])
}

fn written(shelf: &Shelf) -> String {
    let lines = shelf.iter().map(|(name, left)| format!("{name} {left}\n"));
    lines.collect()
}

impl Stock {
    pub fn in_folder(folder: PathBuf) -> Stock {
        Stock { folder }
    }

    fn shelf(&self) -> Result<Shelf, String> {
        let text = fs::read_to_string(self.folder.join(FILE))
            .map_err(|error| format!("cannot read {FILE}: {error}"))?;
        let entry = |line: &str| {
            let (name, left) = line.rsplit_once(' ')?;
            Some((name.to_owned(), left.parse().ok()?))
        };
        text.lines()
            .map(|line| {
                entry(line)
                    .ok_or_else(|| format!("{FILE} has a line that is not a product: {line}"))
            })
            .collect()
    }

    fn save(&self, shelf: &Shelf) -> Result<(), String> {
        let next = self.folder.join("stock.next");
        fs::write(&next, written(shelf))
            .and_then(|()| fs::rename(&next, self.folder.join(FILE)))
            .map_err(|error| format!("cannot write {FILE}: {error}"))
    }

    fn alone(&self) -> Result<File, String> {
        File::create(self.folder.join("stock.lock"))
            .and_then(|file| file.lock().map(|()| file))
            .map_err(|error| format!("cannot write {FILE}: {error}"))
    }

    fn left<'s>(shelf: &'s mut Shelf, product: &str) -> Result<&'s mut u64, String> {
        let problem = format!("there is no product called {product}");
        shelf.get_mut(product).ok_or(problem)
    }

    fn reserve(&self, product: &str, amount: u64) -> Result<String, String> {
        let _alone = self.alone()?;
        let mut shelf = self.shelf()?;
        let left = Stock::left(&mut shelf, product)?;
        *left = left
            .checked_sub(amount)
            .ok_or_else(|| format!("only {left} {product} left, and nothing was set aside"))?;
        let told = format!("{amount} {product} set aside, {left} left");
        self.save(&shelf)?;
        Ok(told)
    }

    fn call(&self, tool: &str, arguments: &Value) -> Result<String, String> {
        let product = arguments["product"].as_str().unwrap_or_default();
        match tool {
            "list" => self.shelf().map(|shelf| written(&shelf)),
            "count" => {
                let mut shelf = self.shelf()?;
                let left = Stock::left(&mut shelf, product)?;
                Ok(format!("{left} {product} left"))
            }
            "reserve" => {
                let amount = arguments["amount"].as_u64().filter(|amount| *amount > 0);
                self.reserve(product, amount.ok_or("amount must be 1 or more")?)
            }
            "empty" => self.save(&Shelf::new()).map(|()| "emptied".to_owned()),
            other => Err(format!("there is no tool called {other}")),
        }
    }

    pub fn answer(&self, line: &str) -> Option<String> {
        let question: Value = serde_json::from_str(line).ok()?;
        let id = question.get("id")?;
        let result = match question["method"].as_str()? {
            "server/discover" => json!({
                "resultType": "complete",
                "supportedVersions": [REVISION],
                "capabilities": { "tools": {} },
            }),
            "tools/list" => json!({ "resultType": "complete", "tools": tools() }),
            "tools/call" => {
                let params = &question["params"];
                let tool = params["name"].as_str().unwrap_or_default();
                let called = self.call(tool, &params["arguments"]);
                json!({
                    "resultType": "complete",
                    "isError": called.is_err(),
                    "content": [{ "type": "text", "text": called.unwrap_or_else(|problem| problem) }],
                })
            }
            method => {
                let message = format!("{method} is not supported");
                let error = json!({ "code": METHOD_NOT_FOUND, "message": message });
                return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string());
            }
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
    }
}
