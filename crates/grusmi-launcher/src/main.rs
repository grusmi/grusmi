use std::ffi::OsStr;
use std::process::ExitCode;

use grusmi_abi::LaunchReply;
use grusmi_launcher::{control, fence, inside, launch};

fn main() -> ExitCode {
    let role = std::env::args_os().next();
    let done = match role.as_deref().and_then(OsStr::to_str) {
        Some(inside::NAME) => inside::serve(std::io::stdin()),
        Some(fence::TRIAL) => {
            return match fence::trial() {
                Ok(()) => ExitCode::SUCCESS,
                Err(reason) => {
                    eprintln!("{reason}");
                    ExitCode::FAILURE
                }
            };
        }
        _ => control().and_then(|control| {
            let failure = launch(&control);
            eprintln!("grusmi-launcher: {failure}");
            control.answer(&LaunchReply::Failed(failure))?;
            Err(std::io::Error::other("the driver did not start"))
        }),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("grusmi-launcher: {error}");
            ExitCode::FAILURE
        }
    }
}
