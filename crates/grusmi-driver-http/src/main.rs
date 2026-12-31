#![deny(clippy::print_stdout)]

use std::process::ExitCode;
use std::sync::Arc;

use grusmi_devices::http_manifest;
use grusmi_driver::{drive_device, package_file};
use grusmi_driver_http::Http;

const BINARY: &str = "http";

#[allow(clippy::print_stdout)]
fn print_package() -> Result<(), String> {
    print!("{}", package_file(&http_manifest(), BINARY)?);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let ended = match arguments.as_slice() {
        [] => drive_device(|egress| Ok(Arc::new(Http::new(egress)))).await,
        [only] if only == "--manifest" => print_package(),
        _ => Err("the only argument is --manifest".to_owned()),
    };
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("{BINARY}: {reason}");
            ExitCode::FAILURE
        }
    }
}
