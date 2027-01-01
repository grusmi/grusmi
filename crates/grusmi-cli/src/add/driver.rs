use std::collections::BTreeMap;
use std::io::Write;

use grusmi_abi::NodeManifest;
use grusmi_abi::registry::{DriverEntry, RegistryView, Status};
use grusmi_package::DriverBody;
use serde_json::json;

use super::changes::{Changes, between_versions, beyond_the_nodes, of_a_driver};
use super::files::Place;
use super::incoming::Incoming;
use super::lock::LockFile;
use super::node::offer;
use super::{Added, Consent};
use crate::context::Context;
use crate::error::Failure;
use crate::fitting::fitted;
use crate::install::Retry;
use crate::output::print_text;
use crate::registry::{connect, install_package, registry};

fn is_installed(entry: Option<&DriverEntry>, digest: &str) -> bool {
    entry.is_some_and(|entry| {
        entry.state == Status::Approved && entry.approved_digest.as_deref() == Some(digest)
    })
}

fn changes(
    incoming: &Incoming,
    body: &DriverBody,
    entry: Option<&DriverEntry>,
    nodes: &[&NodeManifest],
) -> Changes {
    let approved = entry.and_then(|entry| {
        let is_the_last = entry.approved_digest.as_ref() == Some(&entry.tree_digest);
        entry
            .approved
            .as_ref()
            .map(|approved| &approved.manifest)
            .or(is_the_last.then_some(&entry.manifest))
    });
    let Some(approved) = approved else {
        return Changes::default();
    };
    let mut more = of_a_driver(approved, &body.manifest);
    if let Some(suggestion) = incoming.suggestion.as_ref().filter(|_| !nodes.is_empty()) {
        more.extend(beyond_the_nodes(suggestion, nodes));
    }
    let is_the_same = is_installed(entry, &incoming.tree);
    Changes {
        since: Some(approved.version),
        more,
        notes: between_versions(approved.version, incoming.release.version)
            .filter(|_| !is_the_same)
            .into_iter()
            .collect(),
    }
}

fn nodes_of<'v>(view: &'v RegistryView, driver: &str) -> Vec<&'v NodeManifest> {
    view.nodes
        .iter()
        .map(|entry| &entry.manifest)
        .filter(|node| node.driver == driver)
        .collect()
}

pub(crate) async fn add(
    incoming: &Incoming,
    body: &DriverBody,
    place: &Place,
    consent: &Consent,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<Added, Failure> {
    let name = &incoming.release.name;
    let view = registry(&mut connect(&context.socket).await?).await?;
    let entry = view.drivers.iter().find(|entry| entry.name == *name);
    let nodes = nodes_of(&view, name);
    let changes = changes(incoming, body, entry, &nodes);
    let digest = match consent {
        Consent::Given(digest) => Some(digest.clone()),
        Consent::Asked | Consent::Pinned => None,
    };
    let asks = context.interactive() && digest.is_none();
    let was_there = is_installed(entry, &incoming.tree);
    if asks && !was_there {
        let header = incoming.header(&changes);
        print_text(out, &fitted(&header, context.width()).join("\n"))?;
    }
    let mut text = vec![format!("driver {name} was already approved")];
    if !was_there {
        let retry = Retry {
            command: "add",
            target: &incoming.from,
            options: &[],
        };
        let package = body.contents.clone();
        let installed = install_package(context, package, &retry, digest, out)
            .await
            .map_err(|failure| failure.with_data("package", incoming.facts(&changes)))?;
        text = installed.text;
    }
    if *consent != Consent::Pinned {
        LockFile::record(place, incoming.locked(BTreeMap::new()))?;
    }
    let mut value = incoming.facts(&changes);
    value["state"] = json!("approved");
    if nodes.is_empty() {
        match &incoming.suggestion {
            Some(suggestion) if asks && *consent == Consent::Asked => {
                print_text(out, &text.join("\n"))?;
                text = offer(suggestion, &body.manifest, &view, place, context, out).await?;
            }
            suggestion => {
                text.push(
                    "it does nothing without a node: add one with grusmi node add <file>"
                        .to_owned(),
                );
                value["suggested_node"] = json!(suggestion);
            }
        }
    }
    Ok(Added { text, value })
}
