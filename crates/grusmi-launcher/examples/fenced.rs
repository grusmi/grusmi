use std::io::{self, BufRead};
use std::process::ExitCode;

use grusmi_launcher::{fence, inside};

fn serve() -> Result<(), String> {
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    let spec = serde_json::from_str(&line).map_err(|error| error.to_string())?;
    fence::raise(&spec).map_err(|failure| failure.to_string())?;
    inside::serve(io::stdout()).map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    let rehearsal = std::env::args_os()
        .next()
        .is_some_and(|name| name == fence::TRIAL);
    let done = if rehearsal { fence::trial() } else { serve() };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("{reason}");
            ExitCode::FAILURE
        }
    }
}
