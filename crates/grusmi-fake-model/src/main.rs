use std::error::Error;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use grusmi_fake_model::serve;
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(
    name = "grusmi-fake-model",
    version,
    about = "Answer as a model would, with replies written in a file, to try a daemon without a real model"
)]
struct Options {
    #[arg(help = "JSON file with the turns of the model for each text a prompt may contain")]
    replies: PathBuf,

    #[arg(long, default_value_t = 18080, help = "Port of 127.0.0.1 to listen on")]
    port: u16,
}

async fn run(options: Options) -> Result<(), Box<dyn Error>> {
    let named = |error: &dyn std::fmt::Display| format!("{}: {error}", options.replies.display());
    let written = std::fs::read_to_string(&options.replies).map_err(|error| named(&error))?;
    let replies = serde_json::from_str(&written).map_err(|error| named(&error))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, options.port)).await?;
    println!("fake model on http://{}/v1", listener.local_addr()?);
    Ok(serve(listener, replies).await?)
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Options::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("grusmi-fake-model: {error}");
            ExitCode::FAILURE
        }
    }
}
