use std::io;

use clap::{CommandFactory, Parser};
use grusmi_cli::{Cli, Context, ErrorCode, agent_brief, execute};
use serde_json::Value;

fn paths(command: &clap::Command, path: &str, found: &mut Vec<String>) {
    for sub in command.get_subcommands() {
        if sub.get_name() == "help" {
            continue;
        }
        let path = format!("{path} {}", sub.get_name());
        if !sub.is_subcommand_required_set() {
            found.push(path.clone());
        }
        paths(sub, &path, found);
    }
}

fn every_command() -> Vec<String> {
    let mut found = Vec::new();
    paths(&Cli::command(), "grusmi", &mut found);
    found
}

fn named_commands(brief: &str) -> Vec<String> {
    brief
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|quoted| quoted.starts_with("grusmi "))
        .map(str::to_owned)
        .collect()
}

fn exists(line: &str) -> bool {
    let root = Cli::command();
    let mut command = &root;
    for word in line.split_whitespace().skip(1) {
        if let Some(flag) = word.strip_prefix("--") {
            let known = |command: &clap::Command| {
                command
                    .get_arguments()
                    .any(|argument| argument.get_long() == Some(flag))
            };
            if !known(command) && !known(&root) {
                return false;
            }
        } else if let Some(sub) = command.find_subcommand(word) {
            command = sub;
        } else if command.get_positionals().next().is_none() && !word.starts_with('<') {
            return false;
        }
    }
    !command.is_subcommand_required_set()
}

#[test]
fn the_brief_lists_every_command() {
    let brief = agent_brief(&Cli::command());
    let commands = every_command();
    assert!(commands.len() > 25, "{commands:?}");
    for command in commands {
        assert!(
            brief.lines().any(|line| line == format!("- `{command}`")
                || line.starts_with(&format!("- `{command} "))
                || line.starts_with(&format!("- `{command}`"))),
            "{command} is missing"
        );
    }
}

#[test]
fn every_command_named_in_the_brief_exists() {
    let brief = agent_brief(&Cli::command());
    let prose = brief.split("## Commands").next().unwrap();
    let named = named_commands(prose);
    assert!(named.len() >= 8, "{named:?}");
    for command in named {
        assert!(exists(&command), "`{command}` does not exist");
    }
    assert!(!exists("grusmi operator"));
    assert!(!exists("grusmi run <file> --nope <x>"));
}

#[test]
fn the_brief_lists_every_error_code() {
    let brief = agent_brief(&Cli::command());
    for code in ErrorCode::ALL {
        let row = format!("- `{}` (exit {}): ", code.as_str(), code.exit());
        assert!(brief.contains(&row), "{row}");
        assert!(!code.meaning().is_empty());
    }
}

fn example_in(text: &str) -> String {
    let start = text.find("  Program ").expect("there is an example");
    text[start..]
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with("  "))
        .map(|line| line.strip_prefix("  ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn the_brief_and_the_help_teach_a_program_that_compiles() {
    let help = Cli::command().render_long_help().to_string();
    for text in [agent_brief(&Cli::command()), help] {
        for taught in [
            "{name}",
            "`Goal:`",
            "`sys_exit`",
            "`done`",
            "`failed`",
            "`Read <path>`",
            "`List the files in <folder>`",
            "`Save <content> to <path>`",
            "`Fetch <url>`",
            "`Tell the operator <text>`",
            "`Ask the operator <question>`",
            "`For each <name> in {<list>}:`",
            "`For each part of {<text>}:`",
            "`, up to 4 at once`",
            "`, collecting <variable> into <name>`",
            "`, up to 20 messages`",
            "A value reaches a model whole or the step fails before any call",
            "`Share <source> with <destination>`",
            "`Share reports/ in vault with team@example.com`",
            "a number with a range",
            "never chooses where something goes",
            "Input file: a file name\n",
            "`Input urgent: whether it is urgent, as yes or no`",
        ] {
            assert!(text.contains(taught), "{taught} is missing: {text}");
        }
        assert!(!text.contains("sent to others"), "{text}");
        assert!(!text.contains("Can "), "{text}");
        assert!(!text.contains("`Can"), "{text}");
        let example = example_in(&text);
        assert!(example.contains("\nGoal: "), "{example}");
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("example.grus");
        std::fs::write(&file, example).unwrap();
        let out = printed(&["grusmi", "test", file.to_str().unwrap()]).await;
        assert!(out.contains("1 program without cases"), "{out}");
    }
}

fn test_help() -> String {
    Cli::command()
        .find_subcommand_mut("test")
        .unwrap()
        .render_long_help()
        .to_string()
}

fn indented_from(help: &str, first: &str) -> String {
    help.lines()
        .skip_while(|line| line.split('#').next().unwrap().trim() != first)
        .take_while(|line| line.is_empty() || line.starts_with("  "))
        .map(|line| line.strip_prefix("  ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_passes(program: &str, cases: &str) {
    let report = grusmi_testing::test_program(program, Some(cases), None);
    assert_eq!(report.cases.len(), 1, "{report:?}\n{cases}");
    assert!(report.cases[0].passed(), "{report:?}\n{cases}");
}

#[test]
fn the_case_of_the_test_help_passes_with_the_program_it_describes() {
    let program = example_in(&Cli::command().render_long_help().to_string());
    assert_passes(&program, &indented_from(&test_help(), "[[case]]"));
}

#[test]
fn what_the_test_help_adds_for_a_site_a_command_and_a_person_works_as_written() {
    let program = "Program visit

Fetch https://api.example.com/, into page
Run compare on {page}, into changes
Ask the operator \"When?\", into day
Tell the operator {changes}
Return day
";
    let answers = indented_from(&test_help(), "[[case.http]]");
    let cases = format!("[commands.compare]\n[[case]]\nname = \"x\"\n{answers}");
    assert_passes(program, &cases);
}

#[test]
fn the_brief_says_what_to_show_before_an_approval() {
    let brief = agent_brief(&Cli::command());
    for told in [
        "show what it does, what data leaves and what its models use",
        "`review`",
        "every line that is missing, ready to copy: do not add them unless the person agrees",
        "`(not declared)`",
        "never add a package unless the person agrees",
    ] {
        assert!(brief.contains(told), "{told} is missing: {brief}");
    }
}

#[test]
fn the_brief_is_short() {
    let brief = agent_brief(&Cli::command());
    assert!(brief.lines().count() <= 136, "{}", brief.lines().count());
}

async fn printed(args: &[&str]) -> String {
    let cli = Cli::try_parse_from(args).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: grusmi_cli::Environment::default(),
        answers: None,
        socket: Default::default(),
        json: cli.json,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut io::empty(),
    };
    let result = execute(cli.command, context, &mut out, &mut io::sink()).await;
    assert_eq!(result, Ok(0));
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn the_brief_needs_no_daemon_and_has_a_json_form() {
    let text = printed(&["grusmi", "agent-brief"]).await;
    assert_eq!(text.trim_end(), agent_brief(&Cli::command()).trim_end());
    let value: Value =
        serde_json::from_str(&printed(&["grusmi", "--json", "agent-brief"]).await).unwrap();
    assert_eq!(value["schema"], 1);
    assert_eq!(
        value["commands"].as_array().unwrap().len(),
        every_command().len()
    );
    assert_eq!(
        value["errors"].as_array().unwrap().len(),
        ErrorCode::ALL.len()
    );
    let run = value["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| {
            command["usage"]
                .as_str()
                .unwrap()
                .starts_with("grusmi run ")
        })
        .unwrap();
    assert_eq!(
        run["usage"],
        "grusmi run <PROGRAM> [--input <KEY=VALUE>]... [--confidential <KEY>]... [--digest <HASH>] [--request-id <ID>] [--detach]"
    );
}

#[test]
fn the_binary_prints_the_brief_without_a_home() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_grusmi"))
        .arg("agent-brief")
        .env_clear()
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("# grusmi"));
}

#[test]
fn the_brief_teaches_how_to_write_an_agent_and_to_follow_it() {
    let brief = agent_brief(&Cli::command());
    for part in [
        "Agent using notes/ to change, up to 20 actions and 10 minutes, into done:",
        "an agent that only looks may repeat a call while it has actions left",
        "`action_started` and `action_ended`",
        "[[nodes.<name>.ops]]",
    ] {
        assert!(brief.contains(part), "{part} is missing");
    }
    assert!(!brief.contains("any other line go to a model"), "{brief}");
}

#[test]
fn the_part_that_the_brief_and_the_help_teach_compiles_with_the_line_that_uses_it() {
    let phrase = "To classify {message}";
    let input = "Input message: a message from a customer";
    let line = "Classify {message}, using ./classify, into kind";
    let allow = "Allow ana/polite-reply to sys_tell";
    let help = Cli::command().render_long_help().to_string();
    for text in [agent_brief(&Cli::command()), help] {
        for taught in [phrase, input, line, allow] {
            assert!(text.contains(&format!("`{taught}`")), "{taught}: {text}");
        }
        assert!(text.contains("That line never goes to a model"));
    }
    let classify = format!("{phrase}\n{input}\n\nThink of {{message}}, into kind\nReturn kind\n");
    let polite = "To reply\n\nTell the operator \"hello\"\n".to_owned();
    let parts = [("classify", classify), ("ana/polite-reply", polite)]
        .map(|(name, text)| (name.to_owned(), text));
    let phrases = grusmi_lang::Phrases::new(&[])
        .unwrap()
        .with_parts(parts.into());
    let source = format!(
        "Program p\nInput message: text\n{allow}\n\nReply, using ana/polite-reply\n{line}\nReturn kind\n"
    );
    grusmi_lang::compile(&source, &phrases).unwrap_or_else(|error| panic!("{source}\n{error}"));
}

#[test]
fn the_agent_of_the_brief_compiles() {
    let brief = agent_brief(&Cli::command());
    let agent: String = brief
        .lines()
        .skip_while(|line| !line.trim().starts_with("Agent using notes/"))
        .take_while(|line| !line.trim().is_empty())
        .map(|line| format!("{}\n", line.strip_prefix("  ").unwrap()))
        .collect();
    let ops = grusmi_devices::prefixed_files_manifest("fs", true).ops;
    let phrases = grusmi_lang::Phrases::new(&ops).unwrap();
    let source = format!("Program tidy\n\n{agent}Return done\n");
    grusmi_lang::compile(&source, &phrases).unwrap_or_else(|error| panic!("{source}\n{error}"));
}
