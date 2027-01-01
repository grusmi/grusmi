use std::fmt;
use std::str::FromStr;

use crate::network::{Host, NetworkRule, split_authority};

const SCHEME: &str = "https://";
const PORT: u16 = 443;
const LONGEST: usize = 2_048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecureAddress {
    pub host: Host,
    pub port: u16,
    path: String,
    has_query: bool,
}

impl FromStr for SecureAddress {
    type Err = String;

    fn from_str(text: &str) -> Result<SecureAddress, String> {
        let is_plain = text.len() <= LONGEST
            && text
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b'\\');
        if !is_plain {
            return Err("it is not an address in plain letters".to_owned());
        }
        let rest = text
            .get(..SCHEME.len())
            .filter(|scheme| scheme.eq_ignore_ascii_case(SCHEME))
            .map(|_| &text[SCHEME.len()..])
            .ok_or("it does not start with https://")?;
        if rest.contains('#') {
            return Err("it has a fragment".to_owned());
        }
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, rest) = rest.split_at(end);
        if authority.contains('@') {
            return Err("it has a user".to_owned());
        }
        let (host, port) = split_authority(authority)?;
        let (path, query) = match rest.split_once('?') {
            Some((path, _)) => (path, true),
            None => (rest, false),
        };
        Ok(SecureAddress {
            host,
            port: port.unwrap_or(PORT),
            path: path.to_owned(),
            has_query: query,
        })
    }
}

impl SecureAddress {
    pub fn origin(&self) -> String {
        format!("{SCHEME}{}", self.place())
    }

    pub fn place(&self) -> String {
        if self.port == PORT {
            self.host.to_string()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn path(&self) -> &str {
        self.path.trim_end_matches('/')
    }

    pub fn has_query(&self) -> bool {
        self.has_query
    }

    pub fn is_at(&self, rule: &NetworkRule) -> bool {
        rule.admits(&self.host, self.port)
    }

    pub fn rule(&self) -> NetworkRule {
        NetworkRule {
            host: self.host.clone(),
            port: self.port,
            private: false,
        }
    }

    pub fn covers(&self, other: &SecureAddress) -> bool {
        let is_inside = other
            .path()
            .strip_prefix(self.path())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        (&self.host, self.port) == (&other.host, other.port) && !self.has_query && is_inside
    }
}

impl fmt::Display for SecureAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}{}", self.origin(), self.path)
    }
}
