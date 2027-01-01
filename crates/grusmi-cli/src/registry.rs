use std::io::Write;
use std::path::Path;

use grusmi_abi::control::{Call, NodeRemoved};
use grusmi_abi::network::{NetworkRule, network_rules};
use grusmi_abi::registry::{
    DriverEntry, DriverState, NodeEntry, RegistryView, Request, RequestKind, Status,
};
use grusmi_abi::{NodeManifest, PackageContents};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::cli::{DriverCommand, NodeCommand};
use crate::client::Client;
use crate::context::Context;
use crate::draft::{self, Draft};
use crate::error::{ErrorCode, Failure};
use crate::fitting::{ScreenLine, fitted};
use crate::install::{Approved, Pending, Retry, confirm, pending_failure, report};
use crate::local::LocalServer;
use crate::output::{print_text, print_value};
use crate::package::read_package;
use crate::reading::read_source;
use crate::render::{driver_approval_view, driver_text, node_approval_view, node_text, table};

const SHORT: usize = 12;

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value)
        .map_err(|error| Failure::daemon(format!("unexpected answer from grusmid: {error}")))
}

fn short(digest: &str) -> &str {
    &digest[..SHORT.min(digest.len())]
}

pub(crate) async fn connect(socket: &Path) -> Result<Client, Failure> {
    Ok(Client::connect(socket).await?)
}

pub(crate) async fn registry(client: &mut Client) -> Result<RegistryView, Failure> {
    decode(client.call(Call::Registry).await?)
}

fn request_for<'a>(
    view: &'a RegistryView,
    kind: RequestKind,
    name: &str,
) -> Result<&'a Request, Failure> {
    view.requests
        .iter()
        .find(|request| request.kind == kind && request.name == name)
        .ok_or_else(|| {
            Failure::new(
                ErrorCode::NotFound,
                format!("there is no pending request for {} `{name}`", kind.label()),
            )
        })
}

fn request_id<'a>(view: &'a RegistryView, kind: RequestKind, name: &str) -> Option<&'a str> {
    request_for(view, kind, name)
        .ok()
        .map(|request| request.id.as_str())
}

fn node_row(view: &RegistryView, entry: &NodeEntry) -> Value {
    json!({
        "name": entry.manifest.name,
        "driver": entry.manifest.driver,
        "class": entry.manifest.class,
        "max_confidentiality": entry.manifest.max_confidentiality,
        "state": entry.state,
        "digest": entry.digest,
        "approved_digest": entry.approved_digest,
        "origin": entry.origin,
        "degraded": entry.degraded,
        "process": entry.process.as_ref().map(|process| process.state),
        "request": request_id(view, RequestKind::Node, &entry.manifest.name),
    })
}

fn node_detail(entry: &NodeEntry) -> Value {
    let network = network_rules(&entry.manifest).ok();
    let mut detail = json!(entry);
    detail["network_from"] = json!(network.as_ref().and_then(|network| network.derived_from));
    detail["network_rules"] = json!(network.map(|network| {
        network
            .rules
            .iter()
            .map(NetworkRule::to_string)
            .collect::<Vec<_>>()
    }));
    detail
}

fn driver_row(view: &RegistryView, entry: &DriverEntry) -> Value {
    json!({
        "name": entry.name,
        "version": entry.manifest.version,
        "class": entry.manifest.class,
        "state": entry.state,
        "digest": entry.tree_digest,
        "approved_digest": entry.approved_digest,
        "binary": entry.binary,
        "nodes": users_of(view, &entry.name),
        "request": request_id(view, RequestKind::Driver, &entry.name),
    })
}

fn users_of<'v>(view: &'v RegistryView, driver: &str) -> Vec<&'v str> {
    view.nodes
        .iter()
        .filter(|node| node.manifest.driver == driver)
        .map(|node| node.manifest.name.as_str())
        .collect()
}

fn driver_rows(view: &RegistryView) -> Vec<Value> {
    let builtin = view.builtin.iter().map(|pin| {
        json!({
            "name": pin.name,
            "state": "builtin",
            "digest": pin.digest,
            "approved_digest": pin.digest,
            "nodes": users_of(view, &pin.name),
            "request": null,
        })
    });
    let installed = view.drivers.iter().map(|entry| driver_row(view, entry));
    builtin.chain(installed).collect()
}

fn text_of(row: &Value, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_owned()
}

fn state_with_health(row: &Value) -> String {
    let process = DriverState::Degraded.label();
    if row["degraded"].is_string() || row["process"] == process {
        return format!("{} (degraded)", text_of(row, "state"));
    }
    text_of(row, "state")
}

fn nodes_table(rows: &[Value]) -> String {
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            vec![
                text_of(row, "name"),
                text_of(row, "driver"),
                text_of(row, "class"),
                text_of(row, "max_confidentiality"),
                state_with_health(row),
                short(&text_of(row, "digest")).to_owned(),
            ]
        })
        .collect();
    table(
        &["NAME", "DRIVER", "CLASS", "CEILING", "STATE", "DIGEST"],
        &body,
    )
}

fn nodes_of(row: &Value) -> String {
    let names: Vec<&str> = row["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if names.is_empty() {
        "-".to_owned()
    } else {
        names.join(",")
    }
}

fn drivers_table(rows: &[Value]) -> String {
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            vec![
                text_of(row, "name"),
                row.get("version")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "-".to_owned(), |version| version.to_string()),
                text_of(row, "class"),
                text_of(row, "state"),
                nodes_of(row),
                short(&text_of(row, "digest")).to_owned(),
            ]
        })
        .collect();
    table(
        &["NAME", "VERSION", "CLASS", "STATE", "NODES", "DIGEST"],
        &body,
    )
}

pub(crate) fn confirms(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

struct Approval<'a> {
    kind: RequestKind,
    name: &'a str,
    digest: Option<String>,
}

pub(crate) fn approval_view(
    view: &RegistryView,
    request: &Request,
    width: Option<usize>,
) -> Result<String, Failure> {
    let whole = whole_view(view, request)?;
    let lines: Vec<ScreenLine> = whole.lines().map(ScreenLine::own).collect();
    Ok(fitted(&lines, width).join("\n"))
}

fn whole_view(view: &RegistryView, request: &Request) -> Result<String, Failure> {
    let gone = || {
        Failure::new(
            ErrorCode::NotFound,
            format!("{} `{}` is gone", request.kind.label(), request.name),
        )
    };
    match request.kind {
        RequestKind::Node => view
            .nodes
            .iter()
            .find(|entry| entry.manifest.name == request.name)
            .map(|entry| node_approval_view(entry, request))
            .ok_or_else(gone),
        RequestKind::Driver => view
            .drivers
            .iter()
            .find(|entry| entry.name == request.name)
            .map(|entry| driver_approval_view(entry, request))
            .ok_or_else(gone),
        RequestKind::Program => Err(Failure::usage(format!(
            "program `{}` is approved with grusmi inbox answer",
            request.name
        ))),
    }
}

pub(crate) fn needs_digest(
    kind: RequestKind,
    interactive: bool,
    digest: Option<&str>,
) -> Result<(), Failure> {
    if interactive || digest.is_some() {
        return Ok(());
    }
    let kind = kind.label();
    Err(Failure::usage(format!(
        "approving a {kind} without a terminal needs --digest <hash>; read the digest of the pending request with `grusmi {kind} list --json`"
    )))
}

async fn approve(
    context: Context<'_>,
    approval: Approval<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let kind = approval.kind.label();
    let interactive = context.interactive();
    needs_digest(approval.kind, interactive, approval.digest.as_deref())?;
    let mut client = connect(&context.socket).await?;
    let view = registry(&mut client).await?;
    let request = request_for(&view, approval.kind, approval.name)?.clone();
    let digest = if interactive {
        print_text(out, &approval_view(&view, &request, context.width())?)?;
        if let Some(given) = &approval.digest
            && *given != request.digest
        {
            return Err(Failure::usage(format!(
                "--digest {given} is not the digest shown above ({})",
                request.digest
            )));
        }
        write!(
            out,
            "\nApprove {kind} `{}` at digest {}? [y/N] ",
            approval.name,
            short(&request.digest)
        )
        .and_then(|()| out.flush())
        .map_err(|error| Failure::daemon(format!("cannot write the output: {error}")))?;
        let mut answer = String::new();
        context
            .input
            .read_line(&mut answer)
            .map_err(|error| Failure::daemon(format!("cannot read the answer: {error}")))?;
        if !confirms(&answer) {
            let pending = Pending {
                kind: approval.kind,
                name: approval.name.to_owned(),
                digest: request.digest.clone(),
                request: request.id.clone(),
                view: String::new(),
                review: None,
                previous_review: None,
                shown: None,
                unoffered: Vec::new(),
                pauses: Vec::new(),
            };
            let retry = Retry {
                command: &format!("{kind} approve"),
                target: approval.name,
                options: &[],
            };
            return Err(pending_failure(&pending, &retry));
        }
        request.digest.clone()
    } else {
        approval.digest.clone().unwrap_or_default()
    };
    client
        .call(Call::RequestApprove {
            id: request.id.clone(),
            digest: digest.clone(),
        })
        .await?;
    if context.json {
        print_value(
            out,
            json!({ "approved": true, "kind": kind, "name": approval.name, "digest": digest }),
        )?;
    } else {
        print_text(out, &format!("{kind} {} approved", approval.name))?;
    }
    Ok(0)
}

pub(crate) fn approved_text(kind: RequestKind, name: &str, digest: &str) -> Approved {
    Approved {
        kind,
        name: name.to_owned(),
        digest: digest.to_owned(),
        extra: Map::new(),
        text: vec![
            format!("{} {name} approved", kind.label()),
            format!("digest {digest}"),
        ],
    }
}

pub(crate) fn read_manifest(file: &Path) -> Result<NodeManifest, Failure> {
    let text = read_source(file)?;
    toml::from_str(&text).map_err(|error| Failure::usage(format!("{}: {error}", file.display())))
}

async fn node_add(
    context: &mut Context<'_>,
    file: &Path,
    digest: Option<String>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let manifest = read_manifest(file)?;
    let added = add_manifest(context, manifest, file, digest, out).await?;
    report(&added, context.json, out)
}

pub(crate) async fn add_manifest(
    context: &mut Context<'_>,
    manifest: NodeManifest,
    file: &Path,
    digest: Option<String>,
    out: &mut impl Write,
) -> Result<Approved, Failure> {
    let mut client = connect(&context.socket).await?;
    let entry: NodeEntry = decode(
        client
            .call(Call::NodeAdd {
                manifest: Box::new(manifest),
                approve: digest,
            })
            .await?,
    )?;
    let name = entry.manifest.name.clone();
    match entry.state {
        Status::Approved => {}
        Status::Pending => {
            let view = registry(&mut client).await?;
            let request = request_for(&view, RequestKind::Node, &name)?.clone();
            if request.digest != entry.digest {
                return Err(Failure::daemon(format!(
                    "node `{name}` changed while it was being added; run the command again"
                )));
            }
            let view_text = if context.interactive() {
                approval_view(&view, &request, context.width())?
            } else {
                String::new()
            };
            let pending = Pending {
                kind: RequestKind::Node,
                name: name.clone(),
                digest: request.digest.clone(),
                request: request.id.clone(),
                view: view_text,
                review: None,
                previous_review: None,
                shown: None,
                unoffered: Vec::new(),
                pauses: Vec::new(),
            };
            let target = file.display().to_string();
            let retry = Retry {
                command: "node add",
                target: &target,
                options: &[],
            };
            confirm(&mut client, pending, &retry, context, out).await?;
        }
        other => {
            return Err(Failure::daemon(format!(
                "node `{name}` at digest {} is {}",
                entry.digest,
                other.label()
            )));
        }
    }
    Ok(approved_text(RequestKind::Node, &name, &entry.digest))
}

#[derive(Deserialize)]
struct Staged {
    name: String,
    digest: String,
}

async fn driver_install(
    context: &mut Context<'_>,
    dir: &Path,
    digest: Option<String>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let target = dir.display().to_string();
    let retry = Retry {
        command: "driver install",
        target: &target,
        options: &[],
    };
    let installed = install_package(context, read_package(dir)?, &retry, digest, out).await?;
    report(&installed, context.json, out)
}

pub(crate) async fn install_package(
    context: &mut Context<'_>,
    package: PackageContents,
    retry: &Retry<'_>,
    digest: Option<String>,
    out: &mut impl Write,
) -> Result<Approved, Failure> {
    let mut client = connect(&context.socket).await?;
    let approving = digest.is_some();
    let answer = client
        .call(Call::DriverInstall {
            package,
            approve: digest,
        })
        .await?;
    if approving {
        let approved: Staged = decode(answer)?;
        return Ok(approved_text(
            RequestKind::Driver,
            &approved.name,
            &approved.digest,
        ));
    }
    let request: Request = decode(answer)?;
    let view_text = if context.interactive() {
        approval_view(&registry(&mut client).await?, &request, context.width())?
    } else {
        String::new()
    };
    let pending = Pending {
        kind: RequestKind::Driver,
        name: request.name.clone(),
        digest: request.digest.clone(),
        request: request.id.clone(),
        view: view_text,
        review: None,
        previous_review: None,
        shown: None,
        unoffered: Vec::new(),
        pauses: Vec::new(),
    };
    confirm(&mut client, pending, retry, context, out).await?;
    Ok(approved_text(
        RequestKind::Driver,
        &request.name,
        &request.digest,
    ))
}

fn removed(kind: &str, name: &str, json: bool, out: &mut impl Write) -> Result<u8, Failure> {
    if json {
        print_value(out, json!({ "removed": { "kind": kind, "name": name } }))?;
    } else {
        print_text(out, &format!("{kind} {name} removed"))?;
    }
    Ok(0)
}

fn not_found(kind: &str, name: &str) -> Failure {
    Failure::new(ErrorCode::NotFound, format!("there is no {kind} `{name}`"))
}

pub(crate) async fn driver(
    command: DriverCommand,
    mut context: Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let json = context.json;
    match command {
        DriverCommand::Install { dir, digest } => {
            driver_install(&mut context, &dir, digest, out).await
        }
        DriverCommand::List => {
            let rows = driver_rows(&registry(&mut connect(&context.socket).await?).await?);
            if json {
                print_value(out, json!({ "drivers": rows }))?;
            } else {
                print_text(out, &drivers_table(&rows))?;
            }
            Ok(0)
        }
        DriverCommand::Show { name } => {
            let view = registry(&mut connect(&context.socket).await?).await?;
            if let Some(pin) = view.builtin.iter().find(|pin| pin.name == name) {
                if json {
                    print_value(
                        out,
                        json!({ "driver": { "name": pin.name, "state": "builtin", "digest": pin.digest } }),
                    )?;
                } else {
                    print_text(
                        out,
                        &format!("driver {} (builtin)\n  digest:    {}", pin.name, pin.digest),
                    )?;
                }
                return Ok(0);
            }
            let entry = view
                .drivers
                .iter()
                .find(|entry| entry.name == name)
                .ok_or_else(|| not_found("driver", &name))?;
            if json {
                print_value(out, json!({ "driver": entry }))?;
            } else {
                let request = request_for(&view, RequestKind::Driver, &name).ok();
                print_text(out, &driver_text(entry, request))?;
            }
            Ok(0)
        }
        DriverCommand::Remove { name } => {
            connect(&context.socket)
                .await?
                .call(Call::DriverRemove { name: name.clone() })
                .await?;
            removed("driver", &name, json, out)
        }
        DriverCommand::Approve { name, digest } => {
            let approval = Approval {
                kind: RequestKind::Driver,
                name: &name,
                digest,
            };
            approve(context, approval, out).await
        }
        DriverCommand::Revoke { digest } => {
            connect(&context.socket)
                .await?
                .call(Call::Revoke {
                    digest: digest.clone(),
                })
                .await?;
            if json {
                print_value(out, json!({ "revoked": digest }))?;
            } else {
                print_text(out, &format!("digest {} revoked", short(&digest)))?;
            }
            Ok(0)
        }
    }
}

pub(crate) async fn node(
    command: NodeCommand,
    mut context: Context<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Failure> {
    let json = context.json;
    match command {
        NodeCommand::Add { file, digest } => node_add(&mut context, &file, digest, out).await,
        NodeCommand::Draft {
            name,
            mcp,
            mcp_box,
            run,
            folders,
            memory_mb,
            tools,
            secret,
            headers,
            network,
            compare,
            cases,
            digest,
        } => {
            let local = mcp_box.map(|image| LocalServer {
                image,
                run,
                folders,
                memory_mb,
            });
            let draft = Draft {
                name,
                mcp,
                local,
                tools,
                secret,
                headers,
                network,
                compare,
                cases,
                digest,
            };
            draft::run(draft, context, out, err).await
        }
        NodeCommand::List => {
            let view = registry(&mut connect(&context.socket).await?).await?;
            let rows: Vec<Value> = view
                .nodes
                .iter()
                .map(|entry| node_row(&view, entry))
                .collect();
            if json {
                print_value(out, json!({ "nodes": rows }))?;
            } else {
                print_text(out, &nodes_table(&rows))?;
            }
            Ok(0)
        }
        NodeCommand::Show { name } => {
            let view = registry(&mut connect(&context.socket).await?).await?;
            let entry = view
                .nodes
                .iter()
                .find(|entry| entry.manifest.name == name)
                .ok_or_else(|| not_found("node", &name))?;
            if json {
                print_value(out, json!({ "node": node_detail(entry) }))?;
            } else {
                let request = request_for(&view, RequestKind::Node, &name).ok();
                print_text(out, &node_text(entry, request))?;
            }
            Ok(0)
        }
        NodeCommand::Remove { name } => {
            let reply = connect(&context.socket)
                .await?
                .call(Call::NodeRemove { name: name.clone() })
                .await?;
            let NodeRemoved { warnings } = decode(reply)?;
            if json {
                let removed = json!({ "kind": "node", "name": name, "warnings": warnings });
                print_value(out, json!({ "removed": removed }))?;
                return Ok(0);
            }
            for warning in &warnings {
                print_text(out, &format!("warning: {warning}"))?;
            }
            removed("node", &name, json, out)
        }
        NodeCommand::Approve { name, digest } => {
            let approval = Approval {
                kind: RequestKind::Node,
                name: &name,
                digest,
            };
            approve(context, approval, out).await
        }
        NodeCommand::Deny { name } => {
            let mut client = connect(&context.socket).await?;
            let view = registry(&mut client).await?;
            let request = request_for(&view, RequestKind::Node, &name)?.clone();
            client
                .call(Call::RequestDeny {
                    id: request.id.clone(),
                })
                .await?;
            if json {
                print_value(
                    out,
                    json!({ "denied": true, "name": name, "digest": request.digest }),
                )?;
            } else {
                print_text(out, &format!("node {name} denied"))?;
            }
            Ok(0)
        }
    }
}
