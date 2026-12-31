mod support;

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use grusmi_abi::command::{Command, CommandOn, CommandResult, command_op};
use grusmi_abi::flows::flows;
use grusmi_abi::gained::{Fact, gained, granted};
use grusmi_abi::review::{Review, review};
use grusmi_abi::{Confidentiality, Executable, Step};
use grusmi_lang::{CompileError, Phrases};
use support::{op, workshop};

fn command(name: &str, on: CommandOn, free: bool) -> Command {
    Command {
        image: format!("sha256:{}", "a".repeat(64)),
        run: if free {
            Vec::new()
        } else {
            vec![name.to_owned()]
        },
        phrase: on.phrase(name, free),
        result: CommandResult::Check,
        confidential: true,
        memory_mb: NonZeroU64::new(256).unwrap(),
        seconds: NonZeroU64::new(60).unwrap(),
        on,
        protected: Vec::new(),
        free,
    }
}

fn commands() -> BTreeMap<String, Command> {
    [
        ("tests", CommandOn::Copy, false),
        ("shell", CommandOn::Copy, true),
        ("count", CommandOn::Data, false),
    ]
    .map(|(name, on, free)| (name.to_owned(), command(name, on, free)))
    .into()
}

fn ops() -> Vec<grusmi_abi::device::OpSpec> {
    let mut ops = workshop();
    let commands = commands();
    ops.extend(commands.iter().map(|(name, known)| command_op(name, known)));
    ops
}

fn compile(source: &str) -> Result<Executable, CompileError> {
    grusmi_lang::compile(source, &Phrases::new(&ops()).unwrap())
}

fn with_copies(lines: &str) -> Result<Executable, CompileError> {
    compile(&format!(
        "Program fixer\nInput issue: what is failing\n\nCopy src/, into work\nCopy lib/, into other\n{lines}\nCompare {{work}} with src/, into patch\nCompare {{other}} with lib/, into rest\nExplain {{issue}}, {{patch}} and {{rest}}\n"
    ))
}

fn agent_on(resources: &str) -> Result<Vec<String>, String> {
    let program = with_copies(&format!(
        "Agent using {resources}, up to 5 actions:\n  Fix it."
    ))
    .map_err(|error| error.message)?;
    let Step::Agent { can, .. } = &program.body[2] else {
        panic!("not an agent")
    };
    Ok(can.iter().map(ToString::to_string).collect())
}

fn problem(lines: &str) -> String {
    with_copies(lines).unwrap_err().message
}

#[test]
fn a_line_runs_a_command_on_a_copy() {
    let program = with_copies(
        "Run tests on {work}, into check\nIf check passed is no:\n  Tell the operator \"it fails\"",
    )
    .unwrap();
    let Step::Act { op, can, reads, .. } = &program.body[2] else {
        panic!("not an action")
    };
    assert_eq!(op, "run.tests");
    assert_eq!(reads, &["work"]);
    let can: Vec<String> = can.iter().map(ToString::to_string).collect();
    assert_eq!(can, ["run.tests in work/"]);
}

#[test]
fn a_command_receives_what_it_works_on_and_nothing_else() {
    assert_eq!(
        problem("Run tests on {issue}, into check"),
        "<copy> must be a copy of a folder, made with Copy <path>, into <name>"
    );
    assert_eq!(
        problem("Run tests on \"src\", into check"),
        "<copy> must be a copy of a folder, made with Copy <path>, into <name>"
    );
    assert!(problem("Run count on {work}, into check").starts_with("work is a copy of a folder"));
}

#[test]
fn an_agent_runs_a_command_on_the_copy_of_its_line() {
    assert_eq!(
        agent_on("work to change, tests to run").unwrap(),
        [
            "copy.list in work/",
            "copy.read in work/",
            "copy.write in work/",
            "run.tests in work/",
        ]
    );
    assert_eq!(
        agent_on("tests to run, other").unwrap(),
        [
            "copy.list in other/",
            "copy.read in other/",
            "run.tests in other/",
        ]
    );
    assert_eq!(
        agent_on("work to change, shell to run").unwrap()[3],
        "run.shell in work/"
    );
}

#[test]
fn an_agent_never_guesses_which_copy_or_which_command() {
    for (resources, expected) in [
        (
            "work, other, tests to run",
            "tests runs on one copy, and this line names work and other: leave only one",
        ),
        (
            "src/, tests to run",
            "tests runs on a copy: name the copy in the same line, as in Agent using work, tests to run",
        ),
        ("work, tests", "tests is a command: write tests to run"),
        (
            "work, tests to change",
            "tests is a command: write tests to run",
        ),
        (
            "work, shell to run",
            "shell can change the copy: write work to change",
        ),
        (
            "work, count to run",
            "count runs on data, not on a copy: an agent cannot use it, only a line that starts with Run count",
        ),
        (
            "work, run to run",
            "run is not a resource: write the name of a command, as in tests to run",
        ),
        ("work, tests to run, tests to run", "tests is repeated"),
    ] {
        assert_eq!(agent_on(resources).unwrap_err(), expected, "{resources}");
    }
}

#[test]
fn a_command_that_shares_its_name_with_a_node_is_not_guessed() {
    let mut ops = ops();
    ops.push(op("tests.start", "Start the tests", &[]));
    let phrases = Phrases::new(&ops).unwrap();
    let source = "Program p\n\nCopy src/, into work\nAgent using work, tests to run, up to 5 actions:\n  Look.\nReturn \"done\"\n";
    assert_eq!(
        grusmi_lang::compile(source, &phrases).unwrap_err().message,
        "tests is a command and also a node, and an agent cannot tell them apart"
    );
}

#[test]
fn a_free_command_belongs_to_an_agent() {
    let error = problem("Run shell on {work}");
    assert!(
        error.starts_with("Run is an action") || error.starts_with("Run shell"),
        "{error}"
    );
}

#[test]
fn nobody_checks_a_copy_while_an_agent_changes_it() {
    let error = problem(
        "In parallel:\n  Agent using work to change, up to 5 actions:\n    Fix it.\n  Run tests on {work}",
    );
    assert!(error.contains("use work, and one of them changes it"));
}

fn reviewed(lines: &str) -> Review {
    let mut program = with_copies(lines).unwrap();
    program.pin_commands(&commands());
    let ops = ops();
    review(&program, &|name| ops.iter().find(|op| op.name == name))
}

#[test]
fn the_approval_names_the_command_and_stands_out_a_free_one() {
    let safe = reviewed("Agent using work to change, tests to run, up to 5 actions:\n  Fix it.");
    assert_eq!(
        safe.models[0].label(),
        "agent using work to observe and change, tests to run, up to 5 actions"
    );
    assert_eq!(safe.box_warnings(), Vec::<String>::new());
    let free = reviewed("Agent using work to change, shell to run, up to 5 actions:\n  Fix it.");
    assert_eq!(
        free.box_warnings(),
        ["an agent writes everything that run.shell runs, and it changes the copy"]
    );
    assert!(
        free.changes_since(&safe)
            .iter()
            .any(|change| change.starts_with("+ runs: run.shell as whatever the agent writes"))
    );
}

#[test]
fn a_command_that_cannot_change_a_copy_leaves_nothing_in_it() {
    let public = |name: &str| Command {
        confidential: false,
        ..command(name, CommandOn::Copy, false)
    };
    let mut ops: Vec<_> = support::copying("site")
        .map(|op| grusmi_abi::device::OpSpec {
            confidentiality: Confidentiality::Public,
            ..op
        })
        .into();
    ops.extend(support::copy_ops());
    ops.extend([
        support::sending(),
        command_op("lint", &public("lint")),
        command_op("tests", &command("tests", CommandOn::Copy, false)),
        command_op("shell", &command("shell", CommandOn::Copy, true)),
    ]);
    let found = |lines: &str| {
        let source = format!(
            "Program p\nInput secret: yes or no\n\nCopy src/, using site, into work\n{lines}\nRun lint on {{work}}, into out\nSend {{out}} to team@example.com\nReturn \"sent\"\n"
        );
        let program = grusmi_lang::compile(&source, &Phrases::new(&ops).unwrap()).unwrap();
        let facts = |op: &str| {
            let known = ops.iter().find(|known| known.name == op);
            known.map(|known| known.facts())
        };
        let flows = flows(&program, &facts);
        flows.iter().any(|flow| flow.confidential)
    };
    assert!(!found(
        "If secret is yes:\n  Run tests on {work}, into check\n  Tell the operator {check}"
    ));
    assert!(found(
        "If secret is yes:\n  Agent using work to change, shell to run, up to 5 actions:\n    Fix it."
    ));
}

#[test]
fn the_approval_names_the_folder_of_each_copy() {
    let agent = "Agent using work to change, shell to run, up to 5 actions:\n  Fix it.";
    let review = reviewed(agent);
    let told: Vec<String> = review.copies.iter().map(ToString::to_string).collect();
    assert_eq!(told, ["other from lib/ of fs", "work from src/ of fs"]);
    assert_eq!(review.copies[1].lines, [4]);
    let mut turned = with_copies(agent).unwrap();
    for step in &mut turned.body[..2] {
        if let Step::Act { into, .. } = step {
            let other = if into.as_deref() == Some("work") {
                "other"
            } else {
                "work"
            };
            *into = Some(other.to_owned());
        }
    }
    turned.pin_commands(&commands());
    let ops = ops();
    let turned = grusmi_abi::review::review(&turned, &|name| ops.iter().find(|op| op.name == name));
    assert_eq!(
        turned.changes_since(&review),
        [
            "+ copies: other from src/ of fs",
            "+ copies: work from lib/ of fs",
            "- copies: other from lib/ of fs",
            "- copies: work from src/ of fs",
        ]
    );
}

#[test]
fn a_folder_chosen_while_running_is_named_as_it_is_written() {
    let source = "Program p\nInput name: a file name\n\nCopy projects/{name}/, into work\nAgent using work, up to 5 actions:\n  Look.\nReturn \"done\"\n";
    let program = compile(source).unwrap();
    let ops = ops();
    let review = review(&program, &|name| ops.iter().find(|op| op.name == name));
    assert_eq!(
        review.copies[0].to_string(),
        "work from projects/{name}/ of fs"
    );
}

#[test]
fn a_free_command_stands_out_among_the_changes() {
    let safe = reviewed("Agent using work to change, up to 5 actions:\n  Fix it.");
    let free = reviewed("Agent using work to change, shell to run, up to 5 actions:\n  Fix it.");
    let warning =
        "runs: an agent writes everything that run.shell runs, and it changes the copy".to_owned();
    assert!(free.changes_since(&safe).contains(&format!("+ {warning}")));
    assert!(safe.changes_since(&free).contains(&format!("- {warning}")));
}

fn gained_with(before: (&str, &Command), now: (&str, &Command)) -> Vec<String> {
    let grants = |(source, tests): (&str, &Command)| {
        let mut ops = ops();
        ops.retain(|op| op.name != "run.tests");
        ops.push(command_op("tests", tests));
        ops.push(command_op("lint", &command("lint", CommandOn::Copy, false)));
        let mut executable = grusmi_lang::compile(source, &Phrases::new(&ops).unwrap()).unwrap();
        executable
            .commands
            .insert("tests".to_owned(), tests.clone());
        granted(&executable, &|name| ops.iter().find(|op| op.name == name))
    };
    let before: Vec<Fact> = grants(before).into_iter().map(|grant| grant.fact).collect();
    gained(&grants(now), &before)
}

const TWO_COPIES: &str = "Program fixer\n\nCopy src/, into work\nCopy lib/, into other\nRun tests on {work}, into found\nRun lint on {other}, into rest\nJoin {found} and {rest}, into it\nReturn it\n";

#[test]
fn a_copy_is_known_by_its_origin_and_not_by_its_name() {
    let tests = &command("tests", CommandOn::Copy, false);
    let gains = |now: &str| gained_with((TWO_COPIES, tests), (now, tests));
    let renamed = TWO_COPIES.replace("work", "bench");
    assert_eq!(gains(&renamed), Vec::<String>::new());
    let swapped = TWO_COPIES
        .replace("src/, into work", "lib/, into work")
        .replace("lib/, into other", "src/, into other");
    assert_eq!(
        gains(&swapped),
        [
            "does: execute run.lint in other/, a copy from src/ of fs",
            "does: execute run.tests in work/, a copy from lib/ of fs",
        ]
    );
    let elsewhere = TWO_COPIES.replace("Copy lib/", "Copy docs/");
    let gains = gains(&elsewhere);
    assert!(
        gains.contains(&"copies: other from docs/ of fs".to_owned()),
        "{gains:?}"
    );
}

#[test]
fn a_command_gains_with_what_it_can_do_and_not_with_its_words() {
    let tests = command("tests", CommandOn::Copy, false);
    let gains = |source: &str, now: &Command| gained_with((TWO_COPIES, &tests), (source, now));
    let mut said = tests.clone();
    said.phrase = "Run tests over {copy}".to_owned();
    let source = TWO_COPIES.replace("Run tests on", "Run tests over");
    assert_eq!(gains(&source, &said), Vec::<String>::new());

    let mut smaller = tests.clone();
    smaller.memory_mb = NonZeroU64::new(128).unwrap();
    smaller.seconds = NonZeroU64::new(30).unwrap();
    smaller.protected = vec!["tests/".to_owned()];
    assert_eq!(gains(TWO_COPIES, &smaller), Vec::<String>::new());

    let larger = |change: fn(&mut Command)| {
        let mut larger = tests.clone();
        change(&mut larger);
        gains(TWO_COPIES, &larger)
    };
    for gained in [
        larger(|known| known.memory_mb = NonZeroU64::new(512).unwrap()),
        larger(|known| known.seconds = NonZeroU64::new(61).unwrap()),
        larger(|known| known.run.push("--all".to_owned())),
        larger(|known| known.image = format!("sha256:{}", "b".repeat(64))),
    ] {
        assert_eq!(gained.len(), 1, "{gained:?}");
        assert!(gained[0].starts_with("runs: run.tests as "), "{gained:?}");
    }
}

#[test]
fn a_free_command_is_gained() {
    let tests = &command("tests", CommandOn::Copy, false);
    let agent = |resources: &str| {
        TWO_COPIES.replace(
            "Run tests on {work}, into found",
            &format!("Agent using {resources}, up to 5 actions, into found:\n  Look."),
        )
    };
    let before = agent("work to change, tests to run");
    let now = agent("work to change, tests to run, shell to run");
    let gains = gained_with((&before, tests), (&now, tests));
    assert_eq!(
        gains[0],
        "does: execute run.shell in work/, a copy from src/ of fs"
    );
    assert!(
        gains.iter().any(|gain| gain.starts_with("models: ")),
        "{gains:?}"
    );
}
