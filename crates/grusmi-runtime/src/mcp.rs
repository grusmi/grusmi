use grusmi_abi::bridge::OPS_SETTING;
use grusmi_abi::mcp::fixed_headers;
use grusmi_abi::network::{MCP_DRIVER, Network, network_rules};
use grusmi_abi::server_box::{BOX_SETTING, ServerBox};
use grusmi_abi::session::{SESSION_SETTING, SecureAddress};
use grusmi_abi::{NodeManifest, valid_name};

use crate::config::{setting, takes_secrets};

const LONGEST_CALL: u64 = 60 * 60;
const ONLY_REMOTE: [&str; 3] = ["url", "headers", "ca_file"];

fn check_url(node: &NodeManifest, network: &Network) -> Result<(), String> {
    let url = setting(node, "url").unwrap_or_default();
    if url != url.trim() || url.contains(['@', '#']) {
        return Err("the setting `url` cannot have a user, a fragment or spaces".to_owned());
    }
    let is_private = network.rules.iter().all(|rule| rule.private);
    let is_encrypted = url
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"));
    if is_encrypted || is_private {
        return Ok(());
    }
    Err("the setting `url` must start with https://: http is only for an address of your own network".to_owned())
}

fn check_time(node: &NodeManifest) -> Result<(), String> {
    match setting(node, "timeout_secs").map(str::parse::<u64>) {
        None | Some(Ok(1..=LONGEST_CALL)) => Ok(()),
        Some(_) => Err(format!(
            "`timeout_secs` must be a number of seconds from 1 to {LONGEST_CALL}"
        )),
    }
}

fn check_reserved(node: &NodeManifest) -> Result<(), String> {
    let mut reserved = [OPS_SETTING, BOX_SETTING, SESSION_SETTING].into_iter();
    match reserved.find(|name| setting(node, name).is_some()) {
        Some(name) => Err(format!("the setting `{name}` belongs to the kernel")),
        None => Ok(()),
    }
}

fn check_secrets(node: &NodeManifest) -> Result<(), String> {
    match node.secrets.len() {
        0 | 1 => Ok(()),
        _ => Err("it takes one secret at most".to_owned()),
    }
}

fn check_session(node: &NodeManifest) -> Result<(), String> {
    let Some(session) = &node.session else {
        return Ok(());
    };
    if !valid_name(session) {
        return Err(format!("`{session}` is not the name of a session"));
    }
    if !node.secrets.is_empty() {
        return Err("it takes a secret or a session, and not both".to_owned());
    }
    setting(node, "url")
        .unwrap_or_default()
        .parse::<SecureAddress>()
        .map(drop)
        .map_err(|reason| format!("a session only goes to an https address, and {reason}"))
}

fn check_remote(node: &NodeManifest, network: &Network) -> Result<(), String> {
    let has_url = setting(node, "url").is_some_and(|url| !url.trim().is_empty());
    if !has_url {
        return Err(
            "it needs the setting `url` of a remote server, or a section [box] with a local one"
                .to_owned(),
        );
    }
    check_url(node, network)?;
    fixed_headers(setting(node, "headers").unwrap_or_default())?;
    check_secrets(node)?;
    check_session(node)
}

fn check_local(node: &NodeManifest, server_box: &ServerBox) -> Result<(), String> {
    if let Some(name) = ONLY_REMOTE
        .into_iter()
        .find(|name| setting(node, name).is_some())
    {
        return Err(format!(
            "it has a section [box] and also the setting `{name}`, which is only for a remote server"
        ));
    }
    if !node.network.is_empty() {
        return Err("a server in a box has no network: remove `network`".to_owned());
    }
    if !node.secrets.is_empty() {
        return Err("a server in a box receives no secret: remove `secrets`".to_owned());
    }
    if node.session.is_some() {
        return Err("a server in a box signs in nowhere: remove `session`".to_owned());
    }
    if !node.paths.is_empty() {
        return Err(
            "`paths` is for the files of the driver: give folders to its server with [[box.folders]]"
                .to_owned(),
        );
    }
    server_box
        .check()
        .map_err(|reason| format!("[box]: {reason}"))
}

pub(crate) fn check_mcp_node(node: &NodeManifest) -> Result<(), String> {
    takes_secrets(node)?;
    let network = network_rules(node)?;
    let place = match &node.server_box {
        Some(server_box) => check_local(node, server_box),
        None => check_remote(node, &network),
    };
    place
        .and_then(|()| check_time(node))
        .and_then(|()| check_reserved(node))
        .map_err(|reason| format!("node `{}`: {reason}", node.name))
}

pub(crate) fn check_only_mcp(node: &NodeManifest) -> Result<(), String> {
    let what = match (&node.server_box, &node.session) {
        _ if node.driver == MCP_DRIVER => return Ok(()),
        (Some(_), _) => "has a section [box]",
        (None, Some(_)) => "signs in with a session",
        (None, None) => return Ok(()),
    };
    Err(format!(
        "node `{}`: only the driver {MCP_DRIVER} {what}, and this one is `{}`",
        node.name, node.driver
    ))
}
