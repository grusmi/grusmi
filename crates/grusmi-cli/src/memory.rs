use std::io::Write;
use std::path::Path;

use grusmi_abi::control::{Call, NoteRow};
use serde_json::json;

use crate::cli::MemoryCommand;
use crate::client::Client;
use crate::error::Failure;
use crate::output::{print_result, print_text, print_value};
use crate::render::{note_text, notes_table};
use crate::{decode, request};

pub(crate) async fn notes(client: &mut Client) -> Result<Vec<NoteRow>, Failure> {
    decode(request(client, Call::Notes).await?)
}

pub(crate) async fn run(
    command: MemoryCommand,
    socket: &Path,
    json: bool,
    terminal: bool,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let mut client = Client::connect(socket).await?;
    match command {
        MemoryCommand::List { program } => {
            let mut rows = notes(&mut client).await?;
            rows.retain(|row| {
                program
                    .as_ref()
                    .is_none_or(|program| row.program == *program)
            });
            if json {
                print_value(out, json!({ "notes": rows }))?;
            } else {
                print_text(out, &notes_table(&rows))?;
            }
        }
        MemoryCommand::Show { id } => {
            let row: NoteRow = decode(request(&mut client, Call::Note { id }).await?)?;
            if json {
                print_value(out, json!({ "note": row }))?;
            } else {
                print_result(out, &note_text(&row), terminal)?;
            }
        }
    }
    Ok(0)
}
