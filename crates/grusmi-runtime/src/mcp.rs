use grusmi_abi::NodeManifest;
use grusmi_abi::device::OpClass;
use grusmi_abi::mcp::fixed_headers;
use grusmi_abi::network::{Network, network_rules};

use crate::config::{required_setting, setting, takes_secrets};

const LONGEST_CALL: u64 = 60 * 60;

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

fn check_remote_classes(node: &NodeManifest) -> Result<(), String> {
    let stays = |class: OpClass| matches!(class, OpClass::Change | OpClass::Execute);
    match node.ops.iter().find(|op| stays(op.class)) {
        Some(op) => Err(format!(
            "operation `{}` is of class {}, and what a remote server changes is outside this machine: its class is observe, emit or commit",
            op.name,
            op.class.label()
        )),
        None => Ok(()),
    }
}

fn check_secrets(node: &NodeManifest) -> Result<(), String> {
    match node.secrets.len() {
        0 | 1 => Ok(()),
        _ => Err("it takes one secret at most".to_owned()),
    }
}

pub(crate) fn check_mcp_node(node: &NodeManifest) -> Result<(), String> {
    required_setting(node, "url")?;
    takes_secrets(node)?;
    let network = network_rules(node)?;
    check_url(node, &network)
        .and_then(|()| check_time(node))
        .and_then(|()| fixed_headers(setting(node, "headers").unwrap_or_default()).map(drop))
        .and_then(|()| check_remote_classes(node))
        .and_then(|()| check_secrets(node))
        .map_err(|reason| format!("node `{}`: {reason}", node.name))
}
