use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use grusmi_driver_llm::sse::Decoder;
use grusmi_egress::{Egress, EgressError, Failure, HttpsClient, Refusal, cause, https_client};
use http::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use http::{HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use serde_json::Value;

use crate::answer::quoted;

pub(crate) const MESSAGE_LIMIT: usize = 4 * 1024 * 1024;
const REFUSAL_LIMIT: usize = 64 * 1024;
const EVENTS: &str = "text/event-stream";
const ACCEPTED: &str = "application/json, text/event-stream";
const JSON: &str = "application/json";
const AGENT: &str = "grusmi";
pub(crate) const PING: &str = "ping";
const NEVER_RAN: [i64; 7] = [
    -32_700,
    -32_600,
    -32_601,
    -32_602,
    HEADER_MISMATCH,
    -32_021,
    UNSUPPORTED_REVISION,
];
pub(crate) const HEADER_MISMATCH: i64 = -32_020;
pub(crate) const UNSUPPORTED_REVISION: i64 = -32_022;

pub(crate) type Headers = Vec<(HeaderName, HeaderValue)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Trouble {
    Unsent(String),
    Refused {
        status: u16,
        code: Option<i64>,
        reason: String,
    },
    Lost(String),
    Ended,
}

impl Trouble {
    pub(crate) fn reason(&self) -> &str {
        match self {
            Trouble::Unsent(reason) | Trouble::Lost(reason) | Trouble::Refused { reason, .. } => {
                reason
            }
            Trouble::Ended => "the local server ended before the call",
        }
    }
}

pub(crate) struct Reply {
    pub(crate) headers: HeaderMap,
    pub(crate) result: Value,
    pub(crate) size: usize,
}

pub(crate) struct Wire {
    url: Uri,
    fixed: Headers,
    client: HttpsClient,
}

pub(crate) fn lost(reason: impl Into<String>) -> Trouble {
    Trouble::Lost(reason.into())
}

fn unsent(failure: &Failure, url: &Uri) -> Trouble {
    let host = url.host().unwrap_or_default();
    if cause(&**failure) == Some(&EgressError::Refused(Refusal::Private)) {
        let port = url.port_u16().unwrap_or(443);
        return Trouble::Unsent(format!(
            "the address of {host} is private and the node does not allow it; if it is the right one, add network = [\"{host}:{port}/private\"] to the node"
        ));
    }
    Trouble::Unsent(format!("cannot reach {host}: {failure}"))
}

fn is_plain(value: &str) -> bool {
    let is_visible = |byte: u8| byte == b' ' || byte == b'\t' || byte.is_ascii_graphic();
    let is_marked = value.starts_with("=?base64?") && value.ends_with("?=");
    value.bytes().all(is_visible) && value.trim() == value && !is_marked
}

pub(crate) fn header_text(value: &str) -> Result<HeaderValue, String> {
    let text = if is_plain(value) {
        value.to_owned()
    } else {
        format!("=?base64?{}?=", STANDARD.encode(value))
    };
    HeaderValue::from_str(&text).map_err(|_| "a value does not fit in a header".to_owned())
}

fn kind_of(headers: &HeaderMap) -> &str {
    let kind = headers
        .get(CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok());
    let kind = kind.unwrap_or_default().split(';').next();
    kind.unwrap_or_default().trim()
}

async fn whole(body: Incoming, limit: usize) -> Result<Bytes, Trouble> {
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(error) if error.is::<LengthLimitError>() => {
            Err(lost(format!("the answer has more than {limit} bytes")))
        }
        Err(_) => Err(lost("the answer was cut")),
    }
}

fn error_of(message: &Value) -> Option<(i64, String)> {
    let error = message.get("error")?;
    let code = error
        .get("code")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    let text = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some((code, format!("the server refused it; {}", quoted(text))))
}

pub(crate) fn settled(message: Value) -> Result<Value, Trouble> {
    if let Some((code, reason)) = error_of(&message) {
        return Err(if NEVER_RAN.contains(&code) {
            Trouble::Refused {
                status: StatusCode::OK.as_u16(),
                code: Some(code),
                reason,
            }
        } else {
            Trouble::Lost(reason)
        });
    }
    match message {
        Value::Object(mut map) => map
            .remove("result")
            .filter(Value::is_object)
            .ok_or_else(|| lost("the answer has neither a result nor an error")),
        _ => Err(lost("the answer is not one message")),
    }
}

enum Event {
    Aside,
    Answer(Value),
    Question,
}

fn read_event(text: &str, id: &Value) -> Result<Event, Trouble> {
    if text.trim().is_empty() {
        return Ok(Event::Aside);
    }
    let message: Value =
        serde_json::from_str(text).map_err(|_| lost("an event of the answer is not JSON"))?;
    match message.get("method").and_then(Value::as_str) {
        Some(PING) => Ok(Event::Aside),
        Some(_) if message.get("id").is_some() => Ok(Event::Question),
        Some(_) => Ok(Event::Aside),
        None if message.get("id") == Some(id) => Ok(Event::Answer(message)),
        None => Ok(Event::Aside),
    }
}

async fn from_events(
    mut body: Incoming,
    id: &Value,
    limit: usize,
) -> Result<(Value, usize), Trouble> {
    let mut decoder = Decoder::with_limit(limit);
    let mut size = 0;
    loop {
        let (events, is_over) = match body.frame().await {
            Some(Ok(frame)) => {
                let Ok(bytes) = frame.into_data() else {
                    continue;
                };
                size += bytes.len();
                if size > limit {
                    return Err(lost(format!("the answer has more than {limit} bytes")));
                }
                (decoder.push(&bytes).map_err(lost)?, false)
            }
            Some(Err(_)) => return Err(lost("the answer was cut")),
            None => {
                let last = std::mem::replace(&mut decoder, Decoder::with_limit(limit)).finish();
                (last.into_iter().collect(), true)
            }
        };
        for event in events {
            match read_event(&event, id)? {
                Event::Aside => {}
                Event::Answer(message) => return Ok((message, size)),
                Event::Question => {
                    return Err(lost(
                        "the server asked for something in the middle of the call, and Grusmi does not answer that",
                    ));
                }
            }
        }
        if is_over {
            return Err(lost("the answer ended before the result"));
        }
    }
}

async fn refusal(response: Response<Incoming>) -> Trouble {
    let status = response.status();
    let number = status.as_u16();
    if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
        return lost(format!("the server failed with HTTP {number}"));
    }
    if status.is_redirection() {
        return Trouble::Refused {
            status: number,
            code: None,
            reason: "the server sends to another address, and the driver does not follow it"
                .to_owned(),
        };
    }
    if [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN].contains(&status) {
        return Trouble::Refused {
            status: number,
            code: None,
            reason: format!(
                "the server does not let this node in (HTTP {number}): check its secret"
            ),
        };
    }
    let body = whole(response.into_body(), REFUSAL_LIMIT).await;
    let message = body
        .ok()
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok());
    let error = message.as_ref().and_then(error_of);
    let (code, reason) = error.map_or_else(
        || (None, format!("the server refused it with HTTP {number}")),
        |(code, reason)| (Some(code), reason),
    );
    Trouble::Refused {
        status: number,
        code,
        reason,
    }
}

impl Wire {
    pub(crate) fn new(
        url: Uri,
        fixed: Headers,
        egress: Egress,
        roots: Option<&Path>,
    ) -> Result<Wire, String> {
        Ok(Wire {
            url,
            fixed,
            client: https_client(egress, roots)?,
        })
    }

    async fn post(&self, message: &Value, headers: Headers) -> Result<Response<Incoming>, Trouble> {
        let mut request = Request::post(self.url.clone())
            .header(ACCEPT, ACCEPTED)
            .header(CONTENT_TYPE, JSON)
            .header(USER_AGENT, AGENT)
            .body(Full::new(Bytes::from(message.to_string())))
            .map_err(|error| Trouble::Unsent(format!("the url cannot be used: {error}")))?;
        for (name, value) in self.fixed.iter().cloned().chain(headers) {
            request.headers_mut().insert(name, value);
        }
        let response = self.client.request(request).await.map_err(|failure| {
            if failure.is::<hyper::Error>() {
                lost("the connection broke before the answer")
            } else {
                unsent(&failure, &self.url)
            }
        })?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(refusal(response).await)
        }
    }

    pub(crate) async fn notify(&self, message: &Value, headers: Headers) -> Result<(), Trouble> {
        self.post(message, headers).await.map(drop)
    }

    pub(crate) async fn ask(
        &self,
        message: &Value,
        headers: Headers,
        limit: usize,
    ) -> Result<Reply, Trouble> {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let (head, body) = self.post(message, headers).await?.into_parts();
        let kind = kind_of(&head.headers);
        let (answer, size) = if kind.eq_ignore_ascii_case(EVENTS) {
            from_events(body, &id, limit).await?
        } else if kind.eq_ignore_ascii_case(JSON) {
            let body = whole(body, limit).await?;
            let message: Value =
                serde_json::from_slice(&body).map_err(|_| lost("the answer is not JSON"))?;
            if message.get("id") != Some(&id) && message.get("error").is_none() {
                return Err(lost("the answer belongs to another question"));
            }
            (message, body.len())
        } else {
            return Err(lost("the answer is neither JSON nor events"));
        };
        Ok(Reply {
            headers: head.headers,
            result: settled(answer)?,
            size,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_carries_any_text_without_breaking_out() {
        for (value, expected) in [
            ("us-west1", "us-west1"),
            ("two words", "two words"),
            ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="),
            (" padded ", "=?base64?IHBhZGRlZCA=?="),
            ("a\r\nHost: evil", "=?base64?YQ0KSG9zdDogZXZpbA==?="),
            ("=?base64?eA==?=", "=?base64?PT9iYXNlNjQ/ZUE9PT89?="),
        ] {
            assert_eq!(header_text(value).unwrap(), expected, "{value:?}");
        }
    }
}
