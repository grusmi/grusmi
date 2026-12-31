mod protocol;
mod tools;

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::sync::Arc;

use clap::ValueEnum;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tokio::task::{AbortHandle, JoinSet};

use crate::context::Environment;
use crate::error::Failure;
use crate::output::{escaped, written};
use protocol::{Era, Incoming, Protocol, ToolCall, result, unknown_tool};
use tools::{Tools, tool_list};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Allowed {
    ApprovePrograms,
    ApproveActions,
    AnswerQuestions,
}

impl Allowed {
    pub const ALL: [Allowed; 3] = [
        Allowed::ApprovePrograms,
        Allowed::ApproveActions,
        Allowed::AnswerQuestions,
    ];
}

pub struct McpServer {
    tools: Arc<Tools>,
    list: Vec<Value>,
}

impl McpServer {
    pub fn new(environment: Environment, allowed: impl IntoIterator<Item = Allowed>) -> McpServer {
        let allowed: BTreeSet<Allowed> = allowed.into_iter().collect();
        McpServer {
            list: tool_list(&allowed),
            tools: Arc::new(Tools::new(environment, allowed)),
        }
    }

    pub async fn serve(
        self,
        input: impl AsyncBufRead + Unpin,
        out: &mut impl Write,
    ) -> Result<u8, Failure> {
        let mut lines = input.lines();
        let mut protocol = Protocol::default();
        let mut calls = Calls::default();
        loop {
            tokio::select! {
                line = lines.next_line() => {
                    let line = line.map_err(|error| {
                        Failure::daemon(format!("cannot read from the MCP client: {error}"))
                    })?;
                    let Some(line) = line else { return Ok(0) };
                    if line.trim().is_empty() {
                        continue;
                    }
                    match protocol.read(&line) {
                        Incoming::Reply(reply) => send(out, &reply)?,
                        Incoming::ListTools { id, era } => {
                            let list = era.cacheable(json!({ "tools": self.list }));
                            send(out, &result(&id, list))?;
                        }
                        Incoming::CallTool { id, call, .. } if !self.offers(&call.name) => {
                            send(out, &unknown_tool(&id, &call.name))?;
                        }
                        Incoming::CallTool { id, era, call } => {
                            calls.start(id, era, call, self.tools.clone());
                        }
                        Incoming::Cancelled(id) => calls.cancel(&id),
                        Incoming::Ignored => {}
                    }
                }
                Some(reply) = calls.next() => {
                    if let Some(reply) = reply {
                        send(out, &reply)?;
                    }
                }
            }
        }
    }

    fn offers(&self, name: &str) -> bool {
        self.list.iter().any(|tool| tool["name"] == *name)
    }
}

fn send(out: &mut impl Write, message: &Value) -> Result<(), Failure> {
    let line = escaped(&message.to_string());
    written(writeln!(out, "{line}").and_then(|()| out.flush()))
}

#[derive(Default)]
struct Calls {
    running: JoinSet<(Value, Value)>,
    handles: HashMap<String, AbortHandle>,
}

impl Calls {
    fn start(&mut self, id: Value, era: Era, call: ToolCall, tools: Arc<Tools>) {
        let key = id.to_string();
        let handle = self.running.spawn(async move {
            let (text, failed) = match tools.call(&call.name, call.arguments).await {
                Ok(text) => (text, false),
                Err(failure) => (failure.to_text(), true),
            };
            let content = json!([{ "type": "text", "text": text }]);
            let answer = era.complete(json!({ "content": content, "isError": failed }));
            let reply = result(&id, answer);
            (id, reply)
        });
        self.handles.insert(key, handle);
    }

    fn cancel(&mut self, id: &Value) {
        if let Some(handle) = self.handles.remove(&id.to_string()) {
            handle.abort();
        }
    }

    async fn next(&mut self) -> Option<Option<Value>> {
        let finished = self.running.join_next().await?;
        Some(finished.ok().and_then(|(id, reply)| {
            self.handles.remove(&id.to_string())?;
            Some(reply)
        }))
    }
}
