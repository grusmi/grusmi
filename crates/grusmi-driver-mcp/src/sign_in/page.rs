use std::time::Duration;

use bytes::Bytes;
use grusmi_abi::session::SecureAddress;
use grusmi_egress::HttpsClient;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use http_body_util::Full;
use serde_json::{Map, Value};
use tokio::time::timeout;

use crate::wire::{AGENT, JSON, Trouble, unsent, whole};

const PAGE_LIMIT: usize = 64 * 1024;
const PATIENCE: Duration = Duration::from_secs(15);
const FORM: &str = "application/x-www-form-urlencoded";

pub(crate) struct Pages {
    client: HttpsClient,
}

pub(crate) struct Page {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Result<Bytes, String>,
}

impl Page {
    pub(crate) fn object(&self) -> Option<Map<String, Value>> {
        let body = self.body.as_ref().ok()?;
        serde_json::from_slice(body).ok()
    }
}

impl Pages {
    pub(crate) fn new(client: HttpsClient) -> Pages {
        Pages { client }
    }

    async fn fetch(&self, request: Request<Full<Bytes>>) -> Result<Page, Trouble> {
        let url = request.uri().clone();
        let fetched = async {
            let response = self.client.request(request).await.map_err(|failure| {
                if failure.is::<hyper::Error>() {
                    Trouble::Lost("the connection broke before the answer".to_owned())
                } else {
                    unsent(&failure, &url)
                }
            })?;
            let (head, body) = response.into_parts();
            let body = whole(body, PAGE_LIMIT).await;
            Ok(Page {
                status: head.status,
                headers: head.headers,
                body: body.map_err(|trouble| trouble.reason().to_owned()),
            })
        };
        timeout(PATIENCE, fetched).await.unwrap_or_else(|_| {
            let host = url.host().unwrap_or_default();
            Err(Trouble::Lost(format!(
                "{host} did not answer in {} s",
                PATIENCE.as_secs()
            )))
        })
    }

    async fn send(
        &self,
        method: Method,
        address: &str,
        kind: Option<&'static str>,
        body: String,
        credential: Option<HeaderValue>,
    ) -> Result<Page, Trouble> {
        let unusable = |reason: String| Trouble::Unsent(format!("{address:?} {reason}"));
        address
            .parse::<SecureAddress>()
            .map_err(|reason| unusable(format!("cannot be used: {reason}")))?;
        let mut request = Request::builder()
            .method(method)
            .uri(address)
            .header(ACCEPT, JSON)
            .header(USER_AGENT, AGENT)
            .body(Full::new(Bytes::from(body)))
            .map_err(|_| unusable("cannot be used".to_owned()))?;
        let headers = request.headers_mut();
        headers.extend(kind.map(|kind| (CONTENT_TYPE, HeaderValue::from_static(kind))));
        headers.extend(credential.map(|credential| (AUTHORIZATION, credential)));
        self.fetch(request).await
    }

    pub(crate) async fn get(&self, address: &str) -> Result<Page, Trouble> {
        self.send(Method::GET, address, None, String::new(), None)
            .await
    }

    pub(crate) async fn knock(&self, address: &str) -> Result<Page, Trouble> {
        let question = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {},
        });
        self.send(
            Method::POST,
            address,
            Some(JSON),
            question.to_string(),
            None,
        )
        .await
    }

    pub(crate) async fn post_form(
        &self,
        address: &str,
        form: String,
        credential: Option<HeaderValue>,
    ) -> Result<Page, Trouble> {
        self.send(Method::POST, address, Some(FORM), form, credential)
            .await
    }
}
