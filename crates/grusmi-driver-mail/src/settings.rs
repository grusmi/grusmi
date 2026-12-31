use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use grusmi_abi::destinations::email;
use grusmi_abi::network::{Host, split_authority};
use lettre::Address;
use lettre::transport::smtp::authentication::Credentials;

const DEFAULT_TIMEOUT: u64 = 30;
const LONGEST_TIMEOUT: u64 = 50;

pub(crate) struct Settings {
    pub(crate) host: Host,
    pub(crate) port: u16,
    pub(crate) from: Address,
    pub(crate) to: Vec<Address>,
    pub(crate) credentials: Option<Credentials>,
    pub(crate) confidential: bool,
    pub(crate) timeout: Duration,
    pub(crate) roots: Option<PathBuf>,
}

pub(crate) fn address(text: &str) -> Option<Address> {
    let address = email(text)?;
    let (user, domain) = address.split_once('@')?;
    Address::new(user, domain).ok()
}

fn required<'s>(settings: &'s BTreeMap<String, String>, name: &str) -> Result<&'s str, String> {
    settings
        .get(name)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("the setting `{name}` is missing"))
}

fn addresses(settings: &BTreeMap<String, String>, name: &str) -> Result<Vec<Address>, String> {
    required(settings, name)?
        .split(',')
        .map(|entry| {
            let entry = entry.trim();
            address(entry)
                .ok_or_else(|| format!("the setting `{name}`: {entry:?} is not an email address"))
        })
        .collect()
}

fn server(settings: &BTreeMap<String, String>) -> Result<(Host, u16), String> {
    let (host, port) = split_authority(required(settings, "server")?)
        .map_err(|reason| format!("the setting `server`: {reason}"))?;
    let port = port.ok_or("the setting `server` needs a port, as in smtp.example.com:465")?;
    Ok((host, port))
}

fn sender(settings: &BTreeMap<String, String>) -> Result<Address, String> {
    address(required(settings, "from")?)
        .ok_or_else(|| "the setting `from` is not an email address".to_owned())
}

fn user(settings: &BTreeMap<String, String>, from: &Address) -> Result<String, String> {
    if !settings.contains_key("user") {
        return Ok(from.to_string());
    }
    let user = required(settings, "user")?;
    if user.contains(char::is_control) {
        return Err("the setting `user` has a control character".to_owned());
    }
    Ok(user.to_owned())
}

fn credentials(
    secrets: &BTreeMap<String, Vec<u8>>,
    user: String,
) -> Result<Option<Credentials>, String> {
    let mut values = secrets.values();
    let (first, None) = (values.next(), values.next()) else {
        return Err("the driver takes one secret at most".to_owned());
    };
    first
        .map(|secret| {
            std::str::from_utf8(secret)
                .ok()
                .filter(|secret| !secret.contains(char::is_control))
                .map(|secret| Credentials::new(user, secret.to_owned()))
                .ok_or_else(|| "the secret cannot travel in a login".to_owned())
        })
        .transpose()
}

fn confidential(settings: &BTreeMap<String, String>) -> Result<bool, String> {
    match settings.get("confidential").map(String::as_str) {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err("the setting `confidential` must be \"true\" or \"false\"".to_owned()),
    }
}

fn timeout(settings: &BTreeMap<String, String>) -> Result<Duration, String> {
    let seconds = match settings.get("timeout_secs") {
        None => Some(DEFAULT_TIMEOUT),
        Some(text) => text.trim().parse().ok(),
    };
    seconds
        .filter(|seconds| (1..=LONGEST_TIMEOUT).contains(seconds))
        .map(Duration::from_secs)
        .ok_or_else(|| {
            format!("the setting `timeout_secs` is not a number of seconds up to {LONGEST_TIMEOUT}")
        })
}

impl Settings {
    pub(crate) fn read(
        settings: &BTreeMap<String, String>,
        secrets: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Settings, String> {
        let (host, port) = server(settings)?;
        let from = sender(settings)?;
        let user = user(settings, &from)?;
        Ok(Settings {
            host,
            port,
            to: addresses(settings, "to")?,
            credentials: credentials(secrets, user)?,
            confidential: confidential(settings)?,
            timeout: timeout(settings)?,
            roots: settings.get("ca_file").map(PathBuf::from),
            from,
        })
    }
}
