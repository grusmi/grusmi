use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use grusmi_abi::bridge::Survey;
use http::{HeaderName, HeaderValue};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout};

use crate::link::{Link, Source};
use crate::tools::Listing;
use crate::wire::{HEADER_MISMATCH, Headers, MESSAGE_LIMIT, Trouble, header_text};

const REVISION: &str = "2026-07-28";
const EARLIER: [&str; 2] = ["2025-11-25", "2025-06-18"];
const MISSING_CAPABILITY: i64 = -32_021;
const RECHECK: Duration = Duration::from_secs(10 * 60);
const TIME_TO_BE_DISCOVERED: Duration = Duration::from_secs(15);
const MOST_PAGES: usize = 100;
const LIST_LIMIT: usize = 8 * 1024 * 1024;
const NOT_FOUND: u16 = 404;

const PROTOCOL_VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");
const METHOD: HeaderName = HeaderName::from_static("mcp-method");
const NAME: HeaderName = HeaderName::from_static("mcp-name");
const SESSION: HeaderName = HeaderName::from_static("mcp-session-id");

#[derive(Clone, Debug)]
pub(crate) enum Era {
    Current,
    Earlier {
        revision: &'static str,
        session: Option<HeaderValue>,
    },
}

impl Era {
    fn revision(&self) -> &'static str {
        match self {
            Era::Current => REVISION,
            Era::Earlier { revision, .. } => revision,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Known {
    link: Link,
    pub(crate) era: Era,
    pub(crate) listing: Arc<Listing>,
}

#[derive(Default)]
struct State {
    link: Option<Link>,
    era: Option<Era>,
    listing: Option<(Instant, Arc<Listing>)>,
}

pub(crate) struct Session {
    source: Source,
    state: Mutex<State>,
    last: AtomicU64,
}

fn client() -> Value {
    json!({ "name": "grusmi", "version": env!("CARGO_PKG_VERSION") })
}

fn may_be_earlier(trouble: &Trouble) -> bool {
    match trouble {
        Trouble::Refused { status, code, .. } => {
            ![401, 403, 429].contains(status)
                && !(300..400).contains(status)
                && !code.is_some_and(|code| [HEADER_MISMATCH, MISSING_CAPABILITY].contains(&code))
        }
        Trouble::Unsent(_) | Trouble::Lost(_) | Trouble::Ended => false,
    }
}

impl Session {
    pub(crate) fn new(source: Source) -> Session {
        Session {
            source,
            state: Mutex::default(),
            last: AtomicU64::new(0),
        }
    }

    fn next(&self) -> u64 {
        self.last.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn message(&self, era: &Era, method: &str, mut params: Value) -> Value {
        if let (Era::Current, Value::Object(params)) = (era, &mut params) {
            let meta = json!({
                "io.modelcontextprotocol/protocolVersion": REVISION,
                "io.modelcontextprotocol/clientInfo": client(),
                "io.modelcontextprotocol/clientCapabilities": {},
            });
            params.insert("_meta".to_owned(), meta);
        }
        json!({ "jsonrpc": "2.0", "id": self.next(), "method": method, "params": params })
    }

    fn headers(era: &Era, method: &str) -> Headers {
        let mut headers = vec![(PROTOCOL_VERSION, HeaderValue::from_static(era.revision()))];
        match era {
            Era::Current => headers.extend(
                HeaderValue::from_str(method)
                    .ok()
                    .map(|method| (METHOD, method)),
            ),
            Era::Earlier { session, .. } => {
                headers.extend(session.clone().map(|session| (SESSION, session)));
            }
        }
        headers
    }

    async fn discover(&self, link: &Link) -> Result<Option<Era>, Trouble> {
        let method = "server/discover";
        let message = self.message(&Era::Current, method, json!({}));
        let headers = Session::headers(&Era::Current, method);
        let asked = link.ask(&message, headers, MESSAGE_LIMIT);
        let answer = if link.is_local() {
            let Ok(answer) = timeout(TIME_TO_BE_DISCOVERED, asked).await else {
                return Ok(None);
            };
            answer
        } else {
            asked.await
        };
        match answer {
            Ok(reply) => {
                let versions = reply
                    .result
                    .get("supportedVersions")
                    .and_then(Value::as_array);
                let speaks = versions
                    .into_iter()
                    .flatten()
                    .any(|version| version == REVISION);
                Ok(speaks.then_some(Era::Current))
            }
            Err(trouble) if may_be_earlier(&trouble) => Ok(None),
            Err(Trouble::Lost(_)) if link.is_local() && link.is_open() => Ok(None),
            Err(trouble) => Err(trouble),
        }
    }

    async fn initialize(&self, link: &Link) -> Result<Era, Trouble> {
        let message = json!({
            "jsonrpc": "2.0",
            "id": self.next(),
            "method": "initialize",
            "params": {
                "protocolVersion": EARLIER[0],
                "capabilities": {},
                "clientInfo": client(),
            },
        });
        let reply = link.ask(&message, Headers::new(), MESSAGE_LIMIT).await?;
        let agreed = reply.result.get("protocolVersion").and_then(Value::as_str);
        let revision = EARLIER
            .into_iter()
            .find(|revision| agreed == Some(revision))
            .ok_or_else(|| Trouble::Refused {
                status: 200,
                code: None,
                reason: format!(
                    "the server speaks none of the revisions of MCP that this driver knows: {REVISION}, {}",
                    EARLIER.join(", ")
                ),
            })?;
        let era = Era::Earlier {
            revision,
            session: reply.headers.get(SESSION).cloned(),
        };
        let method = "notifications/initialized";
        let ready = json!({ "jsonrpc": "2.0", "method": method });
        link.notify(&ready, Session::headers(&era, method)).await?;
        Ok(era)
    }

    async fn agree(&self, link: &Link) -> Result<Era, Trouble> {
        match self.discover(link).await? {
            Some(era) => Ok(era),
            None => self.initialize(link).await,
        }
    }

    async fn list(&self, link: &Link, era: &Era) -> Result<Listing, Trouble> {
        let method = "tools/list";
        let mut listing = Listing::default();
        let mut cursor: Option<Value> = None;
        let mut left = LIST_LIMIT;
        for _ in 0..MOST_PAGES {
            let params = cursor.map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
            let message = self.message(era, method, params);
            let headers = Session::headers(era, method);
            let limit = left.min(MESSAGE_LIMIT);
            let reply = link.ask(&message, headers, limit).await?;
            left = left.saturating_sub(reply.size);
            listing.add(&reply.result).map_err(Trouble::Lost)?;
            cursor = reply.result.get("nextCursor").cloned();
            if cursor.as_ref().is_none_or(Value::is_null) {
                return Ok(listing);
            }
        }
        Err(Trouble::Lost(format!(
            "the list of tools has more than {MOST_PAGES} pages"
        )))
    }

    async fn listed(&self, link: &Link, state: &mut State) -> Result<(Era, Listing), Trouble> {
        if let Some(era) = state.era.clone() {
            match self.list(link, &era).await {
                Err(Trouble::Refused {
                    status: NOT_FOUND, ..
                }) => state.era = None,
                listed => return listed.map(|listing| (era, listing)),
            }
        }
        let era = self.agree(link).await?;
        state.era = Some(era.clone());
        let listing = self.list(link, &era).await?;
        Ok((era, listing))
    }

    pub(crate) async fn known(&self) -> Result<Known, Trouble> {
        let mut state = self.state.lock().await;
        let link = match state.link.clone().filter(Link::is_open) {
            Some(link) => link,
            None => {
                *state = State::default();
                let link = self.source.connect().await?;
                state.link.insert(link).clone()
            }
        };
        if let (Some(era), Some((at, listing))) = (&state.era, &state.listing)
            && at.elapsed() < RECHECK
        {
            return Ok(Known {
                link,
                era: era.clone(),
                listing: Arc::clone(listing),
            });
        }
        state.listing = None;
        let (era, listing) = self.listed(&link, &mut state).await?;
        let listing = Arc::new(listing);
        state.listing = Some((Instant::now(), Arc::clone(&listing)));
        Ok(Known { link, era, listing })
    }

    pub(crate) async fn doubt_the_list(&self) {
        self.state.lock().await.listing = None;
    }

    pub(crate) async fn forget(&self) {
        *self.state.lock().await = State::default();
    }

    pub(crate) async fn survey(&self) -> Result<Survey, Trouble> {
        self.doubt_the_list().await;
        let known = self.known().await?;
        Ok(known.listing.survey(known.era.revision()))
    }

    pub(crate) async fn call(
        &self,
        known: &Known,
        tool: &str,
        arguments: &Value,
        mirrored: Vec<(String, String)>,
    ) -> Result<Value, Trouble> {
        let (link, era) = (&known.link, &known.era);
        let method = "tools/call";
        let params = json!({ "name": tool, "arguments": arguments });
        let message = self.message(era, method, params);
        let mut headers = Session::headers(era, method);
        if matches!(era, Era::Current) {
            headers.push((NAME, header_text(tool).map_err(Trouble::Unsent)?));
            for (name, value) in mirrored {
                let name = HeaderName::try_from(format!("mcp-param-{name}"))
                    .map_err(|_| Trouble::Unsent("a header cannot be written".to_owned()))?;
                headers.push((name, header_text(&value).map_err(Trouble::Unsent)?));
            }
        }
        let reply = link.ask(&message, headers, MESSAGE_LIMIT).await?;
        Ok(reply.result)
    }
}
