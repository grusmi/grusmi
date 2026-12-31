use std::process::ExitCode;
use std::sync::Arc;

use grusmi_driver::{drive_core, package_file};

use crate::{Provider, RemoteModel};

#[allow(clippy::print_stdout)]
fn print_package<P: Provider>() -> Result<(), String> {
    print!("{}", package_file(&P::manifest(), P::NAME)?);
    Ok(())
}

pub async fn run<P: Provider>() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let ended = match arguments.as_slice() {
        [] => drive_core(|egress| Ok(Arc::new(RemoteModel::<P>::new(egress)))).await,
        [only] if only == "--manifest" => print_package::<P>(),
        _ => Err("the only argument is --manifest".to_owned()),
    };
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("{}: {reason}", P::NAME);
            ExitCode::FAILURE
        }
    }
}
