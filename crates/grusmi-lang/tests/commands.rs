mod support;

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use grusmi_abi::Executable;
use grusmi_abi::command::{Command, CommandOn, CommandResult, command_op, default_phrase};
use grusmi_abi::device::OpSpec;
use grusmi_abi::review::{DataFlow, Review, review};
use grusmi_lang::{Phrases, compile};
use support::fetching;

const SOURCE: &str = "Program watch\n\nFetch https://shop.example.com/daily, into data\nRun compare on {data}, into changes\nReturn changes\n";

type Commands = BTreeMap<String, Command>;

fn image(digit: char) -> String {
    format!("sha256:{}", digit.to_string().repeat(64))
}

fn command(name: &str) -> Command {
    Command {
        image: image('a'),
        run: vec![name.to_owned()],
        phrase: default_phrase(name),
        result: CommandResult::Output,
        confidential: true,
        memory_mb: NonZeroU64::new(256).unwrap(),
        seconds: NonZeroU64::new(60).unwrap(),
        on: CommandOn::Data,
        protected: Vec::new(),
        free: false,
    }
}

fn known() -> Commands {
    ["compare", "other"]
        .map(|name| (name.to_owned(), command(name)))
        .into()
}

fn changed(change: impl FnOnce(&mut Command)) -> Commands {
    let mut commands = known();
    change(commands.get_mut("compare").unwrap());
    commands
}

fn ops(commands: &Commands) -> Vec<OpSpec> {
    let mut ops = vec![fetching()];
    ops.extend(
        commands
            .iter()
            .map(|(name, command)| command_op(name, command)),
    );
    ops
}

fn phrases(commands: &Commands) -> Phrases {
    Phrases::new(&ops(commands)).unwrap()
}

fn reviewed(executable: &Executable, ops: &[OpSpec]) -> Review {
    review(executable, &|name| ops.iter().find(|op| op.name == name))
}

fn built(commands: &Commands) -> Executable {
    let mut executable = compile(SOURCE, &phrases(commands)).unwrap();
    executable.pin_commands(commands);
    executable
}

fn of(executable: &Executable, commands: &Commands) -> Review {
    reviewed(executable, &ops(commands))
}

#[test]
fn a_program_carries_the_commands_it_uses_and_no_other() {
    let executable = built(&known());
    assert_eq!(
        executable.commands,
        Commands::from([("compare".to_owned(), command("compare"))])
    );
    let text = serde_json::to_string(&executable).unwrap();
    assert_eq!(Executable::from_json(&text).unwrap(), executable);
}

#[test]
fn a_program_without_commands_keeps_its_digest() {
    let source = "Program quiet\n\nFetch https://shop.example.com/daily, into data\nReturn data\n";
    let plain = compile(source, &phrases(&known())).unwrap();
    let mut pinned = plain.clone();
    pinned.pin_commands(&known());
    assert_eq!(pinned.digest(), plain.digest());
    assert!(!serde_json::to_string(&pinned).unwrap().contains("commands"));
    assert_eq!(pinned.outdated_command(&Commands::new()), None);
}

#[test]
fn a_change_in_a_box_makes_the_program_another_one() {
    let before = built(&known());
    assert_eq!(before.outdated_command(&known()), None);
    let changes: [fn(&mut Command); 6] = [
        |command| command.image = image('b'),
        |command| command.run.push("-v".to_owned()),
        |command| command.memory_mb = NonZeroU64::MIN,
        |command| command.seconds = NonZeroU64::MIN,
        |command| command.confidential = false,
        |command| command.result = CommandResult::Check,
    ];
    for change in changes {
        let commands = changed(change);
        assert_eq!(
            before.outdated_command(&commands).as_deref(),
            Some("the command `compare` changed after the program was approved")
        );
        assert_ne!(built(&commands).digest(), before.digest());
    }
}

#[test]
fn another_phrase_needs_the_program_compiled_again() {
    let before = built(&known());
    for phrase in [
        "Run compare",
        "Run compare on {csv}",
        "Run compare for {data}",
    ] {
        let commands = changed(|command| command.phrase = phrase.to_owned());
        assert_eq!(
            before.outdated_command(&commands).as_deref(),
            Some("the command `compare` changed after the program was approved"),
            "{phrase}"
        );
        assert_eq!(before.with_current_commands(&commands), None, "{phrase}");
    }
}

#[test]
fn another_command_changes_nothing_approved() {
    let before = built(&known());
    let mut commands = known();
    commands.get_mut("other").unwrap().image = image('c');
    commands.insert("third".to_owned(), command("third"));
    assert_eq!(before.outdated_command(&commands), None);
}

#[test]
fn a_command_that_is_gone_leaves_the_program_outdated() {
    let before = built(&known());
    assert_eq!(
        before.outdated_command(&Commands::new()).as_deref(),
        Some("the command `compare` is no longer in the configuration")
    );
    assert_eq!(before.with_current_commands(&Commands::new()), None);
}

#[test]
fn a_program_takes_the_new_command_unless_its_result_has_another_type() {
    let before = built(&known());
    let faster = changed(|command| command.seconds = NonZeroU64::MIN);
    let renewed = before.with_current_commands(&faster).unwrap();
    assert_eq!(renewed, built(&faster));
    assert_eq!(renewed.outdated_command(&faster), None);
    let checking = changed(|command| command.result = CommandResult::Check);
    assert_eq!(before.with_current_commands(&checking), None);
}

#[test]
fn the_review_shows_what_each_command_runs() {
    let shown = of(&built(&known()), &known());
    assert_eq!(shown.actions[1].label(), "execute run.compare");
    let [terms] = shown.commands.as_slice() else {
        panic!("{:?}", shown.commands);
    };
    assert_eq!(terms.op, "run.compare");
    assert_eq!(
        terms.terms,
        "compare in the image aaaaaaaaaaaa, up to 256 MiB and 60 s"
    );
}

#[test]
fn the_review_shows_the_command_before_and_after() {
    let commands = changed(|command| {
        command.image = image('b');
        command.seconds = NonZeroU64::new(90).unwrap();
    });
    let before = of(&built(&known()), &known());
    let now = of(&built(&commands), &commands);
    assert_eq!(
        now.changes_since(&before),
        [
            "+ runs: run.compare as compare in the image bbbbbbbbbbbb, up to 256 MiB and 90 s",
            "- runs: run.compare as compare in the image aaaaaaaaaaaa, up to 256 MiB and 60 s",
        ]
    );
}

fn leaving(confidential: bool, source: &str) -> Vec<String> {
    let commands = changed(|command| command.confidential = confidential);
    let executable = compile(source, &phrases_with_mail(&commands));
    let executable = executable.unwrap_or_else(|error| panic!("{source}\n{error}"));
    reviewed(&executable, &ops_with_mail(&commands))
        .flows
        .iter()
        .filter(|flow| flow.destination == "team@example.com")
        .map(DataFlow::label)
        .collect()
}

fn ops_with_mail(commands: &Commands) -> Vec<OpSpec> {
    let mut ops = ops(commands);
    ops.push(support::sending());
    ops
}

fn phrases_with_mail(commands: &Commands) -> Phrases {
    Phrases::new(&ops_with_mail(commands)).unwrap()
}

#[test]
fn a_result_is_as_secret_as_its_data_or_its_command_and_never_trusted() {
    let program = |level: &str, shares: &str| {
        format!(
            "Program p\nInput data{level}: x\n{shares}\nRun compare on {{data}}, into changes\nSend {{changes}} to team@example.com\n"
        )
    };
    let share_run = "Share run with team@example.com\n";
    let share_data = "Share data with team@example.com\n";
    assert_eq!(
        leaving(false, &program(" (public)", "")),
        [
            "public run to team@example.com, untrusted",
            "public data to team@example.com, untrusted",
        ]
    );
    assert_eq!(
        leaving(true, &program(" (public)", share_run)),
        [
            "CONFIDENTIAL run to team@example.com, untrusted (Share run with team@example.com)",
            "public data to team@example.com, untrusted",
        ]
    );
    assert_eq!(
        leaving(false, &program("", share_data)),
        [
            "CONFIDENTIAL data to team@example.com, untrusted (Share data with team@example.com)",
            "public run to team@example.com, untrusted",
        ]
    );
    let phrases = phrases_with_mail(&known());
    let refused = compile(&program(" (public)", ""), &phrases);
    assert_eq!(
        grusmi_abi::flows::leaks(&refused.unwrap(), &|op| phrases.facts(op)),
        ["line 5 sends run to team@example.com; add: Share run with team@example.com"]
    );
}

#[test]
fn a_command_may_run_for_several_items_at_once() {
    let source = "Program watch\nInput notes (public): a list of text\n\nFor each note in {notes}, up to 4 at once, collecting out into all:\n  Run compare on {note}, into out\nReturn all\n";
    let commands = known();
    let executable = compile(source, &phrases(&commands)).unwrap();
    let repeated = of(&executable, &commands).repeats;
    let told: Vec<&str> = repeated.iter().map(|line| line.what.as_str()).collect();
    assert_eq!(told, ["Run compare on {note} (run.compare)"]);
}
