use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use grusmi_abi::control::{Access, Call, Client as Caller, Installed, ProgramRow, ProgramState};
use grusmi_abi::registry::RequestKind;
use serde_json::{Map, Value, json};

use crate::approval::{
    install_warnings, program_approval_view, program_view, seen_in_the_list, seen_on_install,
    shown_in,
};
use crate::cli::ProgramCommand;
use crate::client::Client;
use crate::context::Context;
use crate::error::{ErrorCode, Failure};
use crate::folder::{Sources, read_program};
use crate::install::{Approved, Pending, Retry, confirm, quoted, report};
use crate::memory::notes;
use crate::output::{print_text, print_value};
use crate::render::{identity, permission_lines, places_of, program_text, programs_table};
use crate::{decode, request, schedule};

pub(crate) fn current_uid() -> Result<u32, Failure> {
    fs::metadata("/proc/self")
        .map(|metadata| metadata.uid())
        .map_err(|error| Failure::daemon(format!("cannot read the current uid: {error}")))
}

pub(crate) async fn run(
    command: ProgramCommand,
    mut context: Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    match command {
        ProgramCommand::Install {
            file,
            dry_run: true,
            ..
        } => dry_run(&file, &mut context, out).await,
        ProgramCommand::Install { file, digest, .. } => {
            install(&file, digest, &mut context, out).await
        }
        ProgramCommand::List => {
            let rows = rows(&context.socket).await?;
            if context.json {
                print_value(out, json!({ "programs": rows }))?;
            } else {
                print_text(out, &programs_table(&rows))?;
            }
            Ok(0)
        }
        ProgramCommand::Show { name } => {
            let rows = rows(&context.socket).await?;
            let program = rows
                .iter()
                .find(|row| row.name == name && row.state != ProgramState::Pending);
            let pending = rows
                .iter()
                .find(|row| row.name == name && row.state == ProgramState::Pending);
            if program.is_none() && pending.is_none() {
                return Err(Failure::new(
                    ErrorCode::NotFound,
                    format!("program `{name}` is not installed"),
                ));
            }
            if context.json {
                print_value(out, both_views(program, pending))?;
            } else {
                print_text(out, &program_text(program, pending, context.width()))?;
            }
            Ok(0)
        }
        ProgramCommand::Schedule(new) => schedule::add(new, context, out).await,
        ProgramCommand::Remove { name } => {
            let mut client = Client::connect(&context.socket).await?;
            request(&mut client, Call::ProgramRemove { name: name.clone() }).await?;
            if context.json {
                print_value(
                    out,
                    json!({ "removed": { "kind": "program", "name": name } }),
                )?;
            } else {
                let kept = notes(&mut client)
                    .await
                    .unwrap_or_default()
                    .iter()
                    .filter(|note| note.program == name)
                    .count();
                print_text(out, &removed_text(&name, kept))?;
            }
            Ok(0)
        }
        ProgramCommand::Allow {
            name,
            exe,
            uid,
            read,
        } => {
            let access = if read {
                Access::Describe
            } else {
                Access::Launch
            };
            let uid = match uid {
                Some(uid) => uid,
                None => current_uid()?,
            };
            let exe = exe.as_deref().map(executable_path).transpose()?;
            let mut client = Client::connect(&context.socket).await?;
            let hidden = exe.is_some() && client.daemon_uid().is_some_and(|daemon| daemon != uid);
            let warnings: Vec<String> = hidden
                .then(|| {
                    format!(
                        "this daemon cannot see which executable uid {uid} runs; allow the uid without --exe"
                    )
                })
                .into_iter()
                .collect();
            request(
                &mut client,
                Call::Allow {
                    program: name.clone(),
                    uid,
                    exe: exe.clone(),
                    access,
                },
            )
            .await?;
            let client = Caller { uid, exe };
            if context.json {
                print_value(
                    out,
                    json!({
                        "allowed": { "program": name, "client": client, "access": access },
                        "warnings": warnings,
                    }),
                )?;
            } else {
                let limit = if read { " to describe it" } else { "" };
                let mut lines = vec![format!("{name}: allowed {}{limit}", identity(&client))];
                lines.extend(warnings.iter().map(|warning| format!("warning: {warning}")));
                print_text(out, &lines.join("\n"))?;
            }
            Ok(0)
        }
    }
}

async fn rows(socket: &Path) -> Result<Vec<ProgramRow>, Failure> {
    let mut client = Client::connect(socket).await?;
    decode(request(&mut client, Call::Programs).await?)
}

pub(crate) fn executable_path(exe: &Path) -> Result<String, Failure> {
    let path = exe.canonicalize().map_err(|error| {
        Failure::usage(format!(
            "cannot open the executable `{}`: {error}",
            exe.display()
        ))
    })?;
    Ok(path.display().to_string())
}

pub(crate) async fn stage(
    client: &mut Client,
    file: &Path,
    digest: Option<String>,
    (command, options): (&str, &[String]),
    context: &mut Context<'_>,
    prompt: &mut impl Write,
) -> Result<Installed, Failure> {
    let Sources { text, parts } = read_program(file)?;
    let installed: Installed = decode(
        request(
            client,
            Call::ProgramInstall {
                source: text,
                parts,
                approve: digest,
            },
        )
        .await?,
    )?;
    if installed.state == ProgramState::Pending {
        let pending = Pending {
            kind: RequestKind::Program,
            name: installed.name.clone(),
            digest: installed.digest.clone(),
            request: installed.request.clone().unwrap_or_default(),
            view: program_approval_view(&installed, context.width()),
            review: installed.review.as_ref().map(|review| json!(review)),
            previous_review: installed
                .previous_review
                .as_ref()
                .map(|review| json!(review)),
            shown: Some(json!(seen_on_install(&installed))),
            unoffered: installed.unoffered.clone(),
            pauses: installed.pauses.clone(),
        };
        let target = file.display().to_string();
        let retry = Retry {
            command,
            target: &target,
            options,
        };
        confirm(client, pending, &retry, context, prompt).await?;
    }
    Ok(installed)
}

fn waiting_update(digest: &str) -> String {
    format!("a pending update at digest {digest} still waits for approval")
}

pub(crate) fn checked_view(checked: &Installed) -> Value {
    let checked_value = json!({
                    "dry_run": true,
                    "kind": RequestKind::Program.label(),
                    "name": checked.name,
                    "state": checked.state.label(),
                    "digest": checked.digest,
                    "can": checked.can,
                    "permissions": checked.permissions,
                    "previous_can": checked.previous_can,
                    "review": checked.review,
                    "previous_review": checked.previous_review,
                    "unoffered": checked.unoffered,
                    "pauses": checked.pauses,
                    "pending_update": checked.pending_digest,
    });
    shown_in(checked_value, &seen_on_install(checked))
}

pub(crate) fn both_views(program: Option<&ProgramRow>, pending: Option<&ProgramRow>) -> Value {
    let approved = program.filter(|row| row.state == ProgramState::Approved);
    let told = |row: &ProgramRow, before| shown_in(json!(row), &seen_in_the_list(row, before));
    json!({
        "program": program.map(|row| told(row, None)),
        "pending": pending.map(|row| told(row, approved)),
    })
}

async fn dry_run(
    file: &Path,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let Sources { text, parts } = read_program(file)?;
    let mut client = Client::connect(&context.socket).await?;
    let checked: Installed = decode(
        request(
            &mut client,
            Call::ProgramCheck {
                source: text,
                parts,
            },
        )
        .await?,
    )?;
    if context.json {
        print_value(out, checked_view(&checked))?;
        return Ok(0);
    }
    let next = match checked.state {
        ProgramState::Approved => "already installed at this digest".to_owned(),
        _ => format!(
            "next: grusmi program install {}",
            quoted(&file.display().to_string())
        ),
    };
    let mut lines = vec![program_view(&checked, "dry run", context.width())];
    lines.extend(checked.pending_digest.as_deref().map(waiting_update));
    lines.extend(["nothing was installed".to_owned(), next]);
    print_text(out, &lines.join("\n"))?;
    Ok(0)
}

async fn install(
    file: &Path,
    digest: Option<String>,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let mut client = Client::connect(&context.socket).await?;
    let installed = stage(
        &mut client,
        file,
        digest,
        ("program install", &[]),
        context,
        out,
    )
    .await?;
    let headline = match installed.pending_digest {
        Some(_) => format!("program {} is already approved", installed.name),
        None => format!("program {} installed", installed.name),
    };
    let mut text = vec![headline, format!("digest {}", installed.digest)];
    text.extend(
        permission_lines(
            &installed.can,
            &installed.permissions,
            &places_of(installed.review.as_ref()),
        )
        .iter()
        .map(|line| format!("can {line}")),
    );
    text.extend(install_warnings(&installed));
    let mut extra = Map::from_iter([
        ("can".to_owned(), json!(installed.can)),
        ("permissions".to_owned(), json!(installed.permissions)),
        ("review".to_owned(), json!(installed.review)),
        ("unoffered".to_owned(), json!(installed.unoffered)),
        ("pauses".to_owned(), json!(installed.pauses)),
    ]);
    if let Some(update) = &installed.pending_digest {
        text.push(waiting_update(update));
        extra.insert("pending_update".to_owned(), json!(update));
    }
    text.push(format!(
        "next: grusmi program allow {} --exe <path>, or --uid <uid> for a client of another user",
        installed.name
    ));
    let approved = Approved {
        kind: RequestKind::Program,
        name: installed.name,
        digest: installed.digest,
        extra,
        text,
    };
    report(&approved, context.json, out)
}

fn removed_text(name: &str, kept: usize) -> String {
    let kept = match kept {
        0 => return format!("program {name} removed"),
        1 => "its 1 note is kept; see it with".to_owned(),
        kept => format!("its {kept} notes are kept; see them with"),
    };
    format!("program {name} removed\n{kept}: grusmi memory list --program {name}")
}
