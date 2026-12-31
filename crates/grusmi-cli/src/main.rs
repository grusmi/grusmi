use std::io::{self, BufRead, IsTerminal, Write};
use std::process::ExitCode;

use clap::Parser;
use clap::error::ErrorKind;
use grusmi_cli::{
    Answers, Cli, Context, Display, Environment, ErrorCode, Failure, TerminalAnswers, check_local,
    execute, print_json, reach, size_of, socket_for,
};

fn report(failure: &Failure, json: bool) -> ExitCode {
    if json {
        let _ = print_json(&mut io::stdout(), failure.to_json());
    } else {
        let _ = writeln!(io::stderr(), "{}", failure.to_text());
    }
    ExitCode::from(failure.code.exit())
}

fn usage_failure(error: &clap::Error) -> Failure {
    let rendered = error.render().to_string();
    let message = rendered
        .trim()
        .strip_prefix("error: ")
        .unwrap_or(rendered.trim())
        .to_owned();
    Failure::new(ErrorCode::Usage, message)
}

fn display(json: bool) -> Display {
    let terminals = [io::stdout().is_terminal(), io::stderr().is_terminal()];
    let size = if terminals[0] {
        size_of(io::stdout())
    } else {
        size_of(io::stderr())
    };
    let term = std::env::var("TERM").ok();
    let no_color = std::env::var("NO_COLOR").ok();
    Display::new(terminals, json, term.as_deref(), no_color.as_deref(), size)
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            let _ = error.print();
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            let json = std::env::args_os().skip(1).any(|arg| arg == "--json");
            return report(&usage_failure(&error), json);
        }
    };
    let json = cli.json;
    let terminal = !json && io::stdin().is_terminal() && io::stdout().is_terminal();
    if let Err(failure) = check_local(&cli.command, json, terminal) {
        return report(&failure, json);
    }
    let mut environment = Environment::from_env();
    environment.socket = cli.socket.clone().or(environment.socket);
    let socket = match socket_for(&cli.command, cli.socket, &environment, reach) {
        Ok(socket) => socket,
        Err(failure) => return report(&failure, json),
    };
    let asks = !json && io::stdin().is_terminal() && io::stderr().is_terminal();
    let mut input: Box<dyn BufRead + Send> = if terminal || asks {
        Box::new(io::BufReader::new(io::stdin()))
    } else {
        Box::new(io::empty())
    };
    let mut answers = TerminalAnswers::new(io::stdin());
    let context = Context {
        environment,
        socket,
        json,
        terminal,
        display: display(json),
        input: &mut input,
        answers: asks.then_some(&mut answers as &mut dyn Answers),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let failure = Failure::daemon(format!("cannot start the async runtime: {error}"));
            return report(&failure, json);
        }
    };
    let mut out = io::stdout();
    let mut err = io::stderr();
    match runtime.block_on(execute(cli.command, context, &mut out, &mut err)) {
        Ok(code) => ExitCode::from(code),
        Err(failure) => report(&failure, json),
    }
}
