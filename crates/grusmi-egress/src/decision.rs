use std::net::{IpAddr, SocketAddr};

use grusmi_abi::network::{Host, NetworkRule, is_public, is_routable};

pub const REFUSAL_HEADER: &str = "grusmi-refusal";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotListed,
    Unresolved,
    Private,
    Unreachable,
    TooMany,
    Malformed,
    NoServer,
}

impl Refusal {
    pub const ALL: [Refusal; 7] = [
        Refusal::NotListed,
        Refusal::Unresolved,
        Refusal::Private,
        Refusal::Unreachable,
        Refusal::TooMany,
        Refusal::Malformed,
        Refusal::NoServer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Refusal::NotListed => "not listed",
            Refusal::Unresolved => "unresolved name",
            Refusal::Private => "private address",
            Refusal::Unreachable => "unreachable",
            Refusal::TooMany => "too many tunnels",
            Refusal::Malformed => "malformed request",
            Refusal::NoServer => "no local server",
        }
    }

    pub fn from_label(label: &str) -> Option<Refusal> {
        Refusal::ALL
            .into_iter()
            .find(|refusal| refusal.label() == label)
    }

    pub fn status(self) -> u16 {
        match self {
            Refusal::NotListed | Refusal::Private => 403,
            Refusal::Unresolved | Refusal::Unreachable => 502,
            Refusal::TooMany => 429,
            Refusal::Malformed => 400,
            Refusal::NoServer => 503,
        }
    }
}

pub fn decide<'r>(
    rules: &'r [NetworkRule],
    host: &Host,
    port: u16,
) -> Result<&'r NetworkRule, Refusal> {
    rules
        .iter()
        .filter(|rule| rule.admits(host, port))
        .max_by_key(|rule| rule.private)
        .ok_or(Refusal::NotListed)
}

fn allows(rule: &NetworkRule, address: IpAddr) -> bool {
    match &rule.host {
        Host::Address(declared) => *declared == address,
        host if host.is_localhost() => address.is_loopback(),
        Host::Name(_) if rule.private => is_routable(address),
        Host::Name(_) => is_public(address),
    }
}

pub fn reachable(rule: &NetworkRule, resolved: &[SocketAddr]) -> Result<Vec<SocketAddr>, Refusal> {
    if resolved.is_empty() {
        return Err(Refusal::Unresolved);
    }
    let allowed: Vec<SocketAddr> = resolved
        .iter()
        .copied()
        .filter(|address| allows(rule, address.ip()))
        .collect();
    if allowed.is_empty() {
        return Err(Refusal::Private);
    }
    Ok(allowed)
}
