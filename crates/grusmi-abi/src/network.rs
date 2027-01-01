use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use crate::{LLM_DRIVERS, NodeManifest};

pub const MAIL_DRIVER: &str = "mail";
pub const HTTP_DRIVER: &str = "http";
pub const MCP_DRIVER: &str = "mcp";

const LOCALHOST: &str = "localhost";
const PRIVATE: &str = "/private";
const HTTP_PORT: u16 = 80;
const HTTPS_PORT: u16 = 443;
const DEFAULT_PORTS: [u16; 2] = [HTTP_PORT, HTTPS_PORT];
const NAME_LIMIT: usize = 253;
const LABEL_LIMIT: usize = 63;
const LOCAL_SUFFIXES: [&str; 9] = [
    "corp",
    "home",
    "home.arpa",
    "internal",
    "intranet",
    "lan",
    "local",
    "localdomain",
    "private",
];

const RESERVED_V4: [(Ipv4Addr, u32); 15] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 88, 99, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];

const PRIVATE_V4: [(Ipv4Addr, u32); 4] = [
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
];
const METADATA_V4: [(Ipv4Addr, u32); 2] = [
    (Ipv4Addr::new(100, 100, 100, 200), 32),
    (Ipv4Addr::new(168, 63, 129, 16), 32),
];

const GLOBAL_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3);
const RESERVED_V6: [(Ipv6Addr, u32); 3] = [
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20),
];
const PRIVATE_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7);
const METADATA_V6: [(Ipv6Addr, u32); 2] = [
    (Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0xfd20, 0xce, 0, 0, 0, 0, 0, 0x254), 128),
];
const TRANSLATED: (Ipv6Addr, u32) = (Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96);
const SIX_TO_FOUR: (Ipv6Addr, u32) = (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Host {
    Name(String),
    Address(IpAddr),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkRule {
    pub host: Host,
    pub port: u16,
    pub private: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub rules: Vec<NetworkRule>,
    pub derived_from: Option<&'static str>,
}

fn inside_v4(address: Ipv4Addr, (base, prefix): (Ipv4Addr, u32)) -> bool {
    let shift = Ipv4Addr::BITS - prefix;
    address.to_bits() >> shift == base.to_bits() >> shift
}

fn inside_v6(address: Ipv6Addr, (base, prefix): (Ipv6Addr, u32)) -> bool {
    let shift = Ipv6Addr::BITS - prefix;
    address.to_bits() >> shift == base.to_bits() >> shift
}

fn embedded(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let [.., g, h] = address.segments();
    let [_, a, b, ..] = address.segments();
    let joined = |high: u16, low: u16| Ipv4Addr::from_bits(u32::from(high) << 16 | u32::from(low));
    address
        .to_ipv4_mapped()
        .or_else(|| inside_v6(address, TRANSLATED).then(|| joined(g, h)))
        .or_else(|| inside_v6(address, SIX_TO_FOUR).then(|| joined(a, b)))
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    !RESERVED_V4
        .iter()
        .chain(&METADATA_V4)
        .any(|range| inside_v4(address, *range))
}

fn is_private_v4(address: Ipv4Addr) -> bool {
    let inside = |ranges: &[(Ipv4Addr, u32)]| ranges.iter().any(|range| inside_v4(address, *range));
    inside(&PRIVATE_V4) && !inside(&METADATA_V4)
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    inside_v6(address, GLOBAL_V6) && !RESERVED_V6.iter().any(|range| inside_v6(address, *range))
}

fn is_private_v6(address: Ipv6Addr) -> bool {
    inside_v6(address, PRIVATE_V6) && !METADATA_V6.iter().any(|range| inside_v6(address, *range))
}

pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => {
            embedded(address).map_or_else(|| is_public_v6(address), is_public_v4)
        }
    }
}

fn is_private_network(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_private_v4(address),
        IpAddr::V6(address) => {
            embedded(address).map_or_else(|| is_private_v6(address), is_private_v4)
        }
    }
}

pub fn is_routable(address: IpAddr) -> bool {
    is_public(address) || is_private_network(address)
}

fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= LABEL_LIMIT
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
}

fn is_number(label: &str) -> bool {
    label.starts_with("0x") || label.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_name(name: &str) -> bool {
    name.len() <= NAME_LIMIT
        && !name.starts_with("0x")
        && name.split('.').all(is_label)
        && !name.rsplit('.').next().is_some_and(is_number)
}

impl Host {
    pub fn parse(text: &str) -> Result<Host, String> {
        if let Some(inner) = text.strip_prefix('[') {
            return inner
                .strip_suffix(']')
                .and_then(|inner| inner.parse::<Ipv6Addr>().ok())
                .map(|address| Host::Address(IpAddr::V6(address).to_canonical()))
                .ok_or_else(|| format!("{text:?} is not an IPv6 address in brackets"));
        }
        if let Ok(address) = text.parse::<Ipv4Addr>() {
            return Ok(Host::Address(address.into()));
        }
        let lower = text.to_ascii_lowercase();
        let name = lower.strip_suffix('.').unwrap_or(&lower);
        if is_name(name) {
            Ok(Host::Name(name.to_owned()))
        } else if !text.is_ascii() {
            Err(format!(
                "{text:?} is not a host name: write it in punycode (xn--...)"
            ))
        } else {
            Err(format!("{text:?} is not a host name"))
        }
    }

    pub fn is_localhost(&self) -> bool {
        matches!(self, Host::Name(name) if name == LOCALHOST)
    }

    fn is_private(&self) -> bool {
        match self {
            Host::Name(_) => self.is_localhost(),
            Host::Address(address) => !is_public(*address),
        }
    }
}

fn is_local_name(host: &Host) -> bool {
    let Host::Name(name) = host else {
        return false;
    };
    !name.contains('.')
        || LOCAL_SUFFIXES.iter().any(|suffix| {
            name.strip_suffix(suffix)
                .is_some_and(|rest| rest.ends_with('.'))
        })
}

impl Network {
    pub fn with_private_names_marked(&self) -> Option<Vec<String>> {
        let unmarked = |rule: &NetworkRule| !rule.private && is_local_name(&rule.host);
        self.rules.iter().any(unmarked).then(|| {
            self.rules
                .iter()
                .map(|rule| {
                    let private = rule.private || unmarked(rule);
                    NetworkRule {
                        private,
                        ..rule.clone()
                    }
                    .to_string()
                })
                .collect()
        })
    }
}

impl fmt::Display for Host {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Host::Name(name) => formatter.write_str(name),
            Host::Address(IpAddr::V4(address)) => write!(formatter, "{address}"),
            Host::Address(IpAddr::V6(address)) => write!(formatter, "[{address}]"),
        }
    }
}

fn parse_port(text: &str) -> Result<u16, String> {
    Some(text)
        .filter(|text| !text.starts_with('0') && text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| format!("{text:?} is not a port"))
}

pub fn split_authority(text: &str) -> Result<(Host, Option<u16>), String> {
    let end = if text.starts_with('[') {
        text.find(']').map(|end| end + 1)
    } else {
        text.find(':')
    };
    let (host, rest) = text.split_at(end.unwrap_or(text.len()));
    let host = Host::parse(host)?;
    if rest.is_empty() {
        return Ok((host, None));
    }
    let port = rest
        .strip_prefix(':')
        .ok_or_else(|| format!("{text:?} is not a host and a port"))?;
    Ok((host, Some(parse_port(port)?)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedHost {
    pub host: Host,
    port: Option<u16>,
}

impl ListedHost {
    pub fn parse(entry: &str) -> Result<ListedHost, String> {
        let entry = entry.trim();
        let (host, port) =
            split_authority(entry).map_err(|reason| format!("allowed host {entry:?}: {reason}"))?;
        Ok(ListedHost { host, port })
    }

    pub fn admits(&self, host: &Host, port: u16) -> bool {
        let admits_port = match self.port {
            Some(listed) => listed == port,
            None => DEFAULT_PORTS.contains(&port),
        };
        self.host == *host && admits_port
    }
}

pub fn host_of(url: &str) -> Option<(Host, u16)> {
    let rule = url_destination(url).ok()?;
    Some((rule.host, rule.port))
}

impl NetworkRule {
    fn to(host: Host, port: u16) -> NetworkRule {
        let private = host.is_private();
        NetworkRule {
            host,
            port,
            private,
        }
    }

    pub fn admits(&self, host: &Host, port: u16) -> bool {
        self.host == *host && self.port == port
    }

    pub fn is_of_an_own_network(&self) -> bool {
        self.host.is_private() || is_local_name(&self.host)
    }
}

impl FromStr for NetworkRule {
    type Err = String;

    fn from_str(text: &str) -> Result<NetworkRule, String> {
        let marked = text.strip_suffix(PRIVATE);
        let (host, port) = split_authority(marked.unwrap_or(text))?;
        let rule = NetworkRule::to(host, port.unwrap_or(HTTPS_PORT));
        match rule.host {
            Host::Address(address) if marked.is_some() && !rule.private => {
                Err(format!("{address} is a public address"))
            }
            _ => Ok(NetworkRule {
                private: rule.private || marked.is_some(),
                ..rule
            }),
        }
    }
}

impl fmt::Display for NetworkRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mark = if self.private && !self.host.is_private() {
            PRIVATE
        } else {
            ""
        };
        write!(formatter, "{}:{}{mark}", self.host, self.port)
    }
}

fn url_destination(url: &str) -> Result<NetworkRule, String> {
    let ambiguous = |letter: char| letter == '\\' || letter.is_whitespace() || letter.is_control();
    if url.contains(ambiguous) {
        return Err("it has a character that does not belong in a URL".to_owned());
    }
    let (scheme, rest) = url
        .split_once("://")
        .ok_or("it does not start with http:// or https://")?;
    let default = match scheme.to_ascii_lowercase().as_str() {
        "http" => HTTP_PORT,
        "https" => HTTPS_PORT,
        _ => return Err("it does not start with http:// or https://".to_owned()),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, authority)| authority);
    let (host, port) = split_authority(authority).map_err(|reason| {
        if url.contains('@') {
            "its host and port are not clear".to_owned()
        } else {
            reason
        }
    })?;
    Ok(NetworkRule::to(host, port.unwrap_or(default)))
}

fn from_url(node: &NodeManifest, setting: &str) -> Result<Vec<NetworkRule>, String> {
    let Some(url) = node.settings.get(setting) else {
        return Ok(Vec::new());
    };
    url_destination(url.trim())
        .map(|rule| vec![rule])
        .map_err(|reason| format!("{setting} cannot be read: {reason}"))
}

fn from_hosts(node: &NodeManifest) -> Result<Vec<NetworkRule>, String> {
    let mut rules = Vec::new();
    let entries = node.settings.get("hosts").map(String::as_str);
    for entry in entries.into_iter().flat_map(|hosts| hosts.split(',')) {
        let entry = entry.trim();
        let (host, port) =
            split_authority(entry).map_err(|reason| format!("hosts entry {entry:?}: {reason}"))?;
        let ports = port.map_or(vec![HTTP_PORT, HTTPS_PORT], |port| vec![port]);
        for port in ports {
            let rule = NetworkRule::to(host.clone(), port);
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
    }
    Ok(rules)
}

fn from_server(node: &NodeManifest) -> Result<Vec<NetworkRule>, String> {
    let Some(server) = node.settings.get("server") else {
        return Ok(Vec::new());
    };
    split_authority(server.trim())
        .and_then(|(host, port)| {
            let port = port.ok_or("it has no port, as in smtp.example.com:465")?;
            Ok(vec![NetworkRule::to(host, port)])
        })
        .map_err(|reason| format!("server cannot be read: {reason}"))
}

fn declared(node: &NodeManifest) -> Result<Vec<NetworkRule>, String> {
    node.network
        .iter()
        .map(|entry| {
            entry
                .parse()
                .map_err(|reason| format!("network entry {entry:?}: {reason}"))
        })
        .collect()
}

fn resolve(node: &NodeManifest) -> Result<Network, String> {
    let declared = declared(node)?;
    let (needed, setting) = match node.driver.as_str() {
        HTTP_DRIVER => (from_hosts(node)?, "hosts"),
        MAIL_DRIVER => (from_server(node)?, "server"),
        driver if LLM_DRIVERS.contains(&driver) => (from_url(node, "base_url")?, "base_url"),
        MCP_DRIVER => (from_url(node, "url")?, "url"),
        _ => (Vec::new(), ""),
    };
    if declared.is_empty() {
        return Ok(Network {
            derived_from: (!needed.is_empty()).then_some(setting),
            rules: needed,
        });
    }
    let covered = |rule: &NetworkRule| {
        declared
            .iter()
            .any(|declared| declared.admits(&rule.host, rule.port))
    };
    let spare = |rule: &&NetworkRule| {
        [MAIL_DRIVER, MCP_DRIVER].contains(&node.driver.as_str())
            && !needed
                .iter()
                .any(|needed| needed.host == rule.host && needed.port == rule.port)
    };
    if let (Some(rule), Some(server)) = (declared.iter().find(spare), needed.first())
        && covered(server)
    {
        return Err(format!(
            "network has {rule}, and a {} node only reaches its server, {}:{}",
            node.driver, server.host, server.port
        ));
    }
    match needed.iter().find(|rule| !covered(rule)) {
        None => Ok(Network {
            rules: declared,
            derived_from: None,
        }),
        Some(rule) => Err(format!(
            "network does not cover {}:{}, which {setting} needs",
            rule.host, rule.port
        )),
    }
}

pub fn network_rules(node: &NodeManifest) -> Result<Network, String> {
    resolve(node).map_err(|reason| format!("node {:?}: {reason}", node.name))
}
