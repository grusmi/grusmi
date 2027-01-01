use std::io::Write;
use std::path::PathBuf;

use grusmi_abi::NodeManifest;
use grusmi_abi::device::{Manifest, name_in};
use grusmi_abi::network::NetworkRule;
use grusmi_abi::registry::RegistryView;

use grusmi_package::addressees;

use super::files::Place;
use crate::context::Context;
use crate::error::{ErrorCode, Failure};
use crate::fitting::{ScreenLine, fitted};
use crate::install::quoted;
use crate::output::print_text;
use crate::registry::add_manifest;

fn free_name(suggested: &str, view: &RegistryView) -> String {
    let is_free = |name: &String| view.nodes.iter().all(|node| node.manifest.name != *name);
    std::iter::once(suggested.to_owned())
        .chain((2..).map(|number| format!("{suggested}_{number}")))
        .find(is_free)
        .unwrap_or_default()
}

fn destination(written: &str) -> String {
    match written.parse::<NetworkRule>() {
        Ok(rule) if rule.private => format!("{}:{}, in a private network", rule.host, rule.port),
        Ok(rule) => format!("{}:{}", rule.host, rule.port),
        Err(_) => written.to_owned(),
    }
}

fn accepted(
    asked: Vec<String>,
    question: impl Fn(&str) -> String,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<Vec<String>, Failure> {
    let mut accepted = Vec::new();
    for one in asked {
        if context.asks(&format!("  {}", question(&one)), out)? {
            accepted.push(one);
        }
    }
    Ok(accepted)
}

pub(crate) async fn offer(
    suggestion: &NodeManifest,
    manifest: &Manifest,
    view: &RegistryView,
    place: &Place,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<Vec<String>, Failure> {
    let name = free_name(&suggestion.name, view);
    let file = format!("{name}.toml");
    let command = format!("grusmi node add {}", quoted(&file));
    if place.read(&file)?.is_some() {
        return Ok(vec![format!(
            "{file} already exists and was not changed; read it and add the node with: {command}"
        )]);
    }
    let asked = [
        &suggestion.network,
        &suggestion.secrets,
        &suggestion.paths,
        &suggestion.commit,
    ];
    let addressees = addressees(manifest);
    let end = if addressees.is_empty() && asked.iter().all(|list| list.is_empty()) {
        "It asks for nothing."
    } else {
        "Allow each thing:"
    };
    let title = ScreenLine::own(format!(
        "It does nothing without a node. Its author suggests one, `{name}`, for public data only. {end}"
    ));
    print_text(out, "")?;
    print_text(out, &fitted(&[title], context.width()).join("\n"))?;
    let mut node = NodeManifest {
        name: name.clone(),
        commit: suggestion
            .commit
            .iter()
            .map(|op| name_in(&name, op))
            .collect(),
        ..suggestion.clone()
    };
    let to_connect = |to: &str| format!("connect to {}?", destination(to));
    node.network = accepted(node.network, to_connect, context, out)?;
    let to_read = |secret: &str| format!("read the secret `{secret}`?");
    node.secrets = accepted(node.secrets, to_read, context, out)?;
    let to_open = |path: &str| format!("use the files of {path}?");
    node.paths = accepted(node.paths, to_open, context, out)?;
    let to_commit = |op: &str| format!("use {op}, which cannot be undone?");
    node.commit = accepted(node.commit, to_commit, context, out)?;
    for (setting, ops) in &addressees {
        let ops: Vec<String> = ops.iter().map(|op| name_in(&name, op)).collect();
        let question = format!(
            "  to whom may {} send? {setting}, with commas between them: ",
            ops.join(" and ")
        );
        let answer = context.reads(&question, out)?;
        if !answer.is_empty() {
            node.settings.insert((*setting).to_owned(), answer);
        }
    }
    let written = toml::to_string(&node)
        .map_err(|error| Failure::usage(format!("cannot write {file}: {error}")))?;
    place.write(&file, written.as_bytes())?;
    print_text(out, &format!("wrote {file}\n"))?;
    let added = add_manifest(context, node, &PathBuf::from(&file), None, out)
        .await
        .map_err(|failure| match failure.code {
            ErrorCode::PendingApproval => failure,
            _ => failure.with_hint(format!(
                "the driver is installed; when this is solved, add its node with: {command}"
            )),
        })?;
    Ok(added.text)
}
