use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use grusmi_bench::{metrics_file, parse_seeds, replay_file, run_seeds};

#[derive(Parser)]
#[command(name = "grusmi-bench", about = "Run and analyse Grusmi simulations")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Run {
        workload: PathBuf,
        #[arg(long, default_value = "1")]
        seeds: String,
        #[arg(long, default_value = "out")]
        out: PathBuf,
    },
    Replay {
        log: PathBuf,
    },
    Metrics {
        log: PathBuf,
    },
}

fn execute(cli: Cli) -> Result<String, String> {
    match cli.command {
        Command::Run {
            workload,
            seeds,
            out,
        } => {
            let source = fs::read_to_string(&workload)
                .map_err(|error| format!("{}: {error}", workload.display()))?;
            let summaries = run_seeds(&source, &parse_seeds(&seeds)?, &out)?;
            Ok(format!(
                "{} runs written to {}",
                summaries.len(),
                out.display()
            ))
        }
        Command::Replay { log } => Ok(format!("replay ok: {} inputs", replay_file(&log)?)),
        Command::Metrics { log } => metrics_file(&log),
    }
}

fn main() -> ExitCode {
    match execute(Cli::parse()) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
