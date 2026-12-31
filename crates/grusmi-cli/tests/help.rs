use clap::CommandFactory;
use grusmi_cli::Cli;

fn missing_help(command: &clap::Command, path: &str, missing: &mut Vec<String>) {
    for argument in command.get_arguments() {
        let id = argument.get_id().as_str();
        if id == "help" || id == "version" {
            continue;
        }
        if argument.get_help().is_none() {
            missing.push(format!("{path} {id}"));
        }
    }
    for sub in command.get_subcommands() {
        if sub.get_name() == "help" {
            continue;
        }
        let sub_path = format!("{path} {}", sub.get_name());
        if sub.get_about().is_none() {
            missing.push(sub_path.clone());
        }
        missing_help(sub, &sub_path, missing);
    }
}

#[test]
fn every_command_and_argument_has_help() {
    let command = Cli::command();
    command.clone().debug_assert();
    assert!(command.get_about().is_some());
    let mut missing = Vec::new();
    missing_help(&command, "grusmi", &mut missing);
    assert!(missing.is_empty(), "without help: {missing:?}");
}

#[test]
fn the_raw_trace_says_it_is_the_only_output_without_schema() {
    let command = Cli::command();
    let trace = command
        .find_subcommand("job")
        .and_then(|job| job.find_subcommand("trace"))
        .unwrap();
    let raw = trace
        .get_arguments()
        .find(|argument| argument.get_id() == "raw")
        .and_then(|argument| argument.get_help())
        .map(ToString::to_string)
        .unwrap_or_default();
    assert_eq!(
        raw,
        "Print the log lines (WAL) as they are; the only output without \"schema\""
    );
}
