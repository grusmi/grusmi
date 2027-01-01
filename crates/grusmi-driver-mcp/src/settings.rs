use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use grusmi_abi::bridge::{NodeOp, OPS_SETTING};
use grusmi_abi::mcp::fixed_headers;
use grusmi_abi::server_box::BOX_SETTING;
use grusmi_abi::session::SESSION_SETTING;
use http::header::AUTHORIZATION;
use http::{HeaderName, HeaderValue, Uri};

use crate::wire::Headers;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(110);

pub(crate) struct Settings {
    pub(crate) url: Option<Uri>,
    pub(crate) headers: Headers,
    pub(crate) roots: Option<PathBuf>,
    pub(crate) session: Option<String>,
    pub(crate) timeout: Duration,
    pub(crate) ops: Vec<NodeOp>,
}

fn credential(secrets: &BTreeMap<String, Vec<u8>>) -> Result<Option<HeaderValue>, String> {
    let mut values = secrets.values();
    let (first, None) = (values.next(), values.next()) else {
        return Err("the driver takes one secret at most".to_owned());
    };
    let Some(secret) = first else {
        return Ok(None);
    };
    let bytes = [b"Bearer ", secret.trim_ascii()].concat();
    let mut value = HeaderValue::from_bytes(&bytes)
        .map_err(|_| "the secret cannot travel in a header".to_owned())?;
    value.set_sensitive(true);
    Ok(Some(value))
}

fn timeout(settings: &BTreeMap<String, String>) -> Result<Duration, String> {
    let Some(text) = settings.get("timeout_secs") else {
        return Ok(DEFAULT_TIMEOUT);
    };
    let seconds = text.trim().parse().ok().filter(|seconds| *seconds > 0);
    seconds
        .map(Duration::from_secs)
        .ok_or_else(|| "the setting `timeout_secs` is not a number of seconds".to_owned())
}

fn ops(settings: &BTreeMap<String, String>) -> Result<Vec<NodeOp>, String> {
    settings.get(OPS_SETTING).map_or(Ok(Vec::new()), |text| {
        serde_json::from_str(text)
            .map_err(|error| format!("the operations of the node cannot be read: {error}"))
    })
}

impl Settings {
    pub(crate) fn read(
        settings: &BTreeMap<String, String>,
        secrets: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Settings, String> {
        let url = match settings.get("url") {
            Some(url) => Some(
                url.parse()
                    .map_err(|error| format!("the setting `url` cannot be read: {error}"))?,
            ),
            None if settings.contains_key(BOX_SETTING) => None,
            None => return Err("the setting `url` is missing".to_owned()),
        };
        let mut headers = Headers::new();
        for (name, value) in fixed_headers(settings.get("headers").map_or("", String::as_str))? {
            let name = HeaderName::try_from(name).map_err(|error| error.to_string())?;
            let value = HeaderValue::try_from(value).map_err(|error| error.to_string())?;
            headers.push((name, value));
        }
        headers.extend(credential(secrets)?.map(|value| (AUTHORIZATION, value)));
        Ok(Settings {
            url,
            headers,
            roots: settings.get("ca_file").map(PathBuf::from),
            session: settings.get(SESSION_SETTING).cloned(),
            timeout: timeout(settings)?,
            ops: ops(settings)?,
        })
    }
}
