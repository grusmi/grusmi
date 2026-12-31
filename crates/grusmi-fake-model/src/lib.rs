use std::convert::Infallible;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::CONTENT_TYPE;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
use tokio::time::sleep;

const SHOWN_OF_A_PROMPT: usize = 200;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    name: String,
    arguments: Value,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Turn {
    calls: Vec<Call>,
    result: Option<Value>,
    reason: Option<String>,
    despite: Option<Vec<String>>,
    seconds: f64,
}

impl Turn {
    fn calls(&self) -> Vec<Call> {
        if !self.calls.is_empty() {
            return self.calls.clone();
        }
        let outcome = if self.reason.is_some() {
            "failed"
        } else {
            "done"
        };
        let mut arguments = Map::from_iter([("outcome".to_owned(), json!(outcome))]);
        let given = [
            ("result", self.result.clone()),
            ("reason", self.reason.clone().map(Value::from)),
            ("despite", self.despite.clone().map(Value::from)),
        ];
        for (name, value) in given {
            if let Some(value) = value {
                arguments.insert(name.to_owned(), value);
            }
        }
        vec![Call {
            name: "sys_exit".to_owned(),
            arguments: Value::Object(arguments),
        }]
    }
}

#[derive(Debug)]
pub struct Replies(Vec<(String, Vec<Turn>)>);

struct InOrder;

impl<'de> Visitor<'de> for InOrder {
    type Value = Replies;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object with a list of turns for each text of a prompt")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Replies, A::Error> {
        let mut replies = Vec::new();
        while let Some((opening, turns)) = map.next_entry::<String, Vec<Turn>>()? {
            if turns.is_empty() {
                return Err(serde::de::Error::custom(format!(
                    "`{opening}` has no turns"
                )));
            }
            replies.push((opening, turns));
        }
        Ok(Replies(replies))
    }
}

impl<'de> Deserialize<'de> for Replies {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Replies, D::Error> {
        deserializer.deserialize_map(InOrder)
    }
}

pub struct Answer {
    pub body: Value,
    pub delay: Duration,
}

impl Replies {
    pub fn answer(&self, messages: &[Value]) -> Result<Answer, String> {
        let prompt = messages
            .iter()
            .filter(|message| message["role"] == "user")
            .map(|message| text_of(&message["content"]))
            .collect::<Vec<_>>()
            .join("\n");
        let answered = messages
            .iter()
            .filter(|message| message["role"] == "assistant")
            .count();
        let turn = self
            .0
            .iter()
            .find(|(opening, _)| prompt.contains(opening))
            .and_then(|(_, turns)| turns.get(answered).or(turns.last()))
            .ok_or_else(|| format!("no reply for: {}", ending(&prompt)))?;
        Ok(Answer {
            body: completion(answered, &turn.calls()),
            delay: Duration::try_from_secs_f64(turn.seconds).unwrap_or_default(),
        })
    }
}

fn ending(prompt: &str) -> &str {
    let skipped = prompt.chars().count().saturating_sub(SHOWN_OF_A_PROMPT);
    let start = prompt.char_indices().nth(skipped).map_or(0, |(at, _)| at);
    &prompt[start..]
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn completion(answered: usize, calls: &[Call]) -> Value {
    let calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            json!({
                "id": format!("call_{answered}_{index}"),
                "type": "function",
                "function": { "name": call.name, "arguments": call.arguments.to_string() },
            })
        })
        .collect();
    json!({
        "choices": [{
            "index": 0,
            "finish_reason": "tool_calls",
            "message": { "role": "assistant", "content": null, "tool_calls": calls },
        }],
        "usage": { "prompt_tokens": 200, "completion_tokens": 40 },
    })
}

fn respond(status: StatusCode, body: &Value) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    response
}

async fn reply(replies: &Replies, request: Request<Incoming>) -> Result<Answer, String> {
    let body = request
        .into_body()
        .collect()
        .await
        .map_err(|error| error.to_string())?
        .to_bytes();
    let asked: Value = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
    let messages = asked["messages"]
        .as_array()
        .ok_or("the request has no `messages`")?;
    replies.answer(messages)
}

async fn handle(
    replies: Arc<Replies>,
    request: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    if request.method() == Method::GET {
        return Ok(respond(StatusCode::OK, &json!({ "data": [] })));
    }
    Ok(match reply(&replies, request).await {
        Ok(answer) => {
            sleep(answer.delay).await;
            respond(StatusCode::OK, &answer.body)
        }
        Err(message) => respond(
            StatusCode::BAD_REQUEST,
            &json!({ "error": { "message": message } }),
        ),
    })
}

pub async fn serve(listener: TcpListener, replies: Replies) -> io::Result<()> {
    let replies = Arc::new(replies);
    loop {
        let (stream, _) = listener.accept().await?;
        let replies = Arc::clone(&replies);
        tokio::spawn(async move {
            let service = service_fn(move |request| handle(Arc::clone(&replies), request));
            if let Err(error) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                eprintln!("a connection ended early: {error}");
            }
        });
    }
}
