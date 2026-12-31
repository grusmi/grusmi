use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use grusmi_abi::control::{Call, Launched};
use serde_json::json;

use crate::approval::pausing_text;
use crate::client::Client;
use crate::context::Context;
use crate::error::Failure;
use crate::folder::read_program;
use crate::install::short;
use crate::job::{Show, code_of, follow};
use crate::output::{print_result, print_text, print_value};
use crate::program::stage;
use crate::prompt::Dialog;
use crate::render::{exit_code, result_of, summary_text};
use crate::source::names_a_file;
use crate::{decode, request};

pub(crate) struct RunRequest {
    pub program: String,
    pub inputs: Vec<String>,
    pub confidential: Vec<String>,
    pub digest: Option<String>,
    pub request_id: Option<String>,
    pub detach: bool,
}

impl RunRequest {
    fn options(&self) -> Vec<String> {
        let pair = |flag: &str, value: &String| [flag.to_owned(), value.clone()];
        let mut words: Vec<String> = self
            .inputs
            .iter()
            .flat_map(|input| pair("--input", input))
            .chain(
                self.confidential
                    .iter()
                    .flat_map(|name| pair("--confidential", name)),
            )
            .chain(
                self.request_id
                    .iter()
                    .flat_map(|id| pair("--request-id", id)),
            )
            .collect();
        if self.detach {
            words.push("--detach".to_owned());
        }
        words
    }
}

pub(crate) fn parse_inputs(inputs: &[String]) -> Result<BTreeMap<String, String>, Failure> {
    parse_pairs("--input", inputs)
}

pub(crate) fn parse_pairs(
    option: &str,
    inputs: &[String],
) -> Result<BTreeMap<String, String>, Failure> {
    let mut arguments = BTreeMap::new();
    for input in inputs {
        let Some((key, value)) = input.split_once('=').filter(|(key, _)| !key.is_empty()) else {
            return Err(Failure::usage(format!(
                "`{option} {input}` needs the form key=value"
            )));
        };
        if arguments.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(Failure::usage(format!("input `{key}` is given twice")));
        }
    }
    Ok(arguments)
}

pub(crate) fn check(program: &str, inputs: &[String]) -> Result<(), Failure> {
    parse_inputs(inputs)?;
    if names_a_file(program) {
        read_program(Path::new(program))?;
    }
    Ok(())
}

pub(crate) async fn run(
    run: RunRequest,
    mut context: Context<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Failure> {
    let arguments = parse_inputs(&run.inputs)?;
    let options = run.options();
    context.terminal = context.answers.is_some();
    let mut client = Client::connect(&context.socket).await?;
    let (name, digest) = if names_a_file(&run.program) {
        let unseen = run.digest.is_some();
        let installed = stage(
            &mut client,
            Path::new(&run.program),
            run.digest,
            ("run", &options),
            &mut context,
            err,
        )
        .await?;
        if unseen && !installed.pauses.is_empty() {
            print_text(err, &pausing_text(&installed.pauses, context.width()))?;
        }
        (installed.name, Some(installed.digest))
    } else {
        (run.program, run.digest)
    };
    let launched: Launched = decode(
        request(
            &mut client,
            Call::RunProgram {
                name,
                digest,
                arguments,
                confidential: run.confidential,
                request_id: run.request_id,
            },
        )
        .await?,
    )?;
    if context.json {
        print_value(
            out,
            json!({
                "event": "launched",
                "job": launched.job,
                "program": launched.program,
                "digest": launched.digest,
            }),
        )?;
    }
    if run.detach {
        if !context.json {
            print_text(
                out,
                &format!(
                    "job {} started ({} at {})",
                    launched.job.0,
                    launched.program,
                    short(&launched.digest)
                ),
            )?;
            print_text(out, &format!("next: grusmi watch {}", launched.job.0))?;
        }
        return Ok(0);
    }
    if context.json {
        let summary = follow(&mut client, launched.job, "", Show::Json, None, out).await?;
        print_value(
            out,
            json!({ "summary": summary, "code": code_of(&summary) }),
        )?;
        return Ok(exit_code(&summary));
    }
    let show = Show::of(context.display.stderr, context.display);
    let dialog = match context.answers.take() {
        Some(answers) => Some(Dialog::new(
            answers,
            Client::connect(&context.socket).await?,
            &launched.program,
        )),
        None => None,
    };
    let summary = follow(
        &mut client,
        launched.job,
        &launched.program,
        show,
        dialog,
        err,
    )
    .await?;
    if let Some(output) = result_of(&summary) {
        print_result(out, output, context.display.terminal)?;
    }
    print_text(err, &summary_text(&summary))?;
    Ok(exit_code(&summary))
}
