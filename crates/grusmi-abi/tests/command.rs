use std::num::NonZeroU64;

use grusmi_abi::command::{Command, CommandOn, CommandResult, check_schema, command_op};
use grusmi_abi::copies::shown_to_a_model;
use grusmi_abi::device::{DriverClass, Manifest, OpClass};
use grusmi_abi::{Confidentiality, Schema};
use serde_json::json;

const IMAGE: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn compare() -> Command {
    Command {
        image: IMAGE.to_owned(),
        run: ["compare", "--days", "7"].map(str::to_owned).to_vec(),
        phrase: "Run compare on {data}".to_owned(),
        result: CommandResult::Output,
        confidential: true,
        memory_mb: NonZeroU64::new(256).unwrap(),
        seconds: NonZeroU64::new(60).unwrap(),
        on: CommandOn::Data,
        protected: Vec::new(),
        free: false,
    }
}

fn problem(name: &str, change: impl FnOnce(&mut Command)) -> String {
    let mut command = compare();
    change(&mut command);
    command.check(name).unwrap_err()
}

#[test]
fn an_image_is_named_by_its_whole_id() {
    let wrong = "command `compare`: image must be the id of a local image, as in sha256:<64 hexadecimal digits>, not ";
    for image in [
        "latest",
        "docker.io/library/alpine:3.20",
        "sha256:0123456789ab",
        &IMAGE.to_uppercase(),
        &IMAGE.replace("sha256:", ""),
        "",
    ] {
        assert_eq!(
            problem("compare", |command| command.image = image.to_owned()),
            format!("{wrong}`{image}`")
        );
    }
    assert_eq!(compare().check("compare"), Ok(()));
}

#[test]
fn a_command_says_what_it_runs() {
    assert_eq!(
        problem("compare", |command| command.run = Vec::new()),
        "command `compare`: run needs the program to run"
    );
    assert_eq!(
        problem("compare", |command| command.run = vec![String::new()]),
        "command `compare`: run needs the program to run"
    );
    assert_eq!(
        problem("compare", |command| command.run.push("a\0b".to_owned())),
        "command `compare`: run cannot have null characters"
    );
}

#[test]
fn a_name_is_one_lowercase_word_that_no_file_operation_has() {
    for name in ["Compare", "7days", "a.b", "a-b", ""] {
        assert_eq!(
            compare().check(name).unwrap_err(),
            format!(
                "command `{name}`: a name is a lowercase letter followed by lowercase letters, digits or `_`"
            )
        );
    }
    for name in ["read", "write", "list"] {
        assert_eq!(
            compare().check(name).unwrap_err(),
            format!("command `{name}`: that is the name of a file operation, choose another one")
        );
    }
}

#[test]
fn a_phrase_starts_with_run_and_the_name_and_has_one_hole_at_most() {
    let phrased = |phrase: &str| {
        let mut command = compare();
        command.phrase = phrase.to_owned();
        command.check("compare")
    };
    for phrase in [
        "Run compare",
        "Run compare for {city}",
        "Run compare {data}",
        "Run compare on {data} once",
    ] {
        assert_eq!(phrased(phrase), Ok(()), "{phrase}");
    }
    for phrase in [
        "Compare {data}",
        "Run compared on {data}",
        "Run other on {data}",
        "run compare on {data}",
        "Run compare{data}",
    ] {
        assert_eq!(
            phrased(phrase).unwrap_err(),
            format!("command `compare`: the phrase `{phrase}` must start with `Run compare`")
        );
    }
    assert_eq!(
        phrased("Run compare on {data} and {more}").unwrap_err(),
        "command `compare`: the phrase `Run compare on {data} and {more}` can have one hole at most"
    );
    assert_eq!(
        phrased("Run compare  on {data}").unwrap_err(),
        "command `compare`: the phrase `Run compare  on {data}` can only have words and holes"
    );
    assert_eq!(
        phrased("Run compare in {path}").unwrap_err(),
        "command `compare`: the phrase `Run compare in {path}` cannot name its hole {path}: it would choose a place, and a command only receives data"
    );
}

#[test]
fn only_the_boxes_of_the_operator_can_execute_without_effects() {
    let manifest = |driver: &str| Manifest {
        driver: driver.to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: Vec::new(),
        ops: vec![command_op("compare", &compare())],
    };
    assert_eq!(manifest("run").check(), Ok(()));
    assert_eq!(
        manifest("runner").check().unwrap_err(),
        "`run.compare` is of class execute and must have effects"
    );
    let mut changing = manifest("run");
    changing.ops[0].class = OpClass::Change;
    assert_eq!(
        changing.check().unwrap_err(),
        "`run.compare` is of class change and must have effects"
    );
}

#[test]
fn an_operation_runs_and_has_no_effects() {
    let op = command_op("compare", &compare());
    assert_eq!(op.name, "run.compare");
    assert_eq!(op.class, OpClass::Execute);
    assert!(!op.effects);
    assert!(!op.exports);
    assert_eq!(op.confidentiality, Confidentiality::Confidential);
    assert_eq!(op.phrases, ["Run compare on {data}"]);
    assert_eq!(op.returns, None);
    assert_eq!(op.destinations, Vec::<String>::new());
    assert_eq!(
        op.parameters,
        json!({
            "type": "object",
            "properties": { "data": { "type": "string" } },
            "required": ["data"],
        })
    );
    assert_eq!(
        op.description,
        "Run compare --days 7 in the image 0123456789ab, up to 256 MiB and 60 s"
    );
}

#[test]
fn a_command_without_a_hole_takes_nothing() {
    let mut command = compare();
    command.phrase = "Run compare".to_owned();
    let op = command_op("compare", &command);
    assert_eq!(
        op.parameters,
        json!({ "type": "object", "properties": {}, "required": [] })
    );
}

#[test]
fn a_check_returns_whether_it_passed_and_what_it_said() {
    let mut command = compare();
    command.result = CommandResult::Check;
    command.confidential = false;
    let op = command_op("tests", &command);
    assert_eq!(op.confidentiality, Confidentiality::Public);
    assert_eq!(op.returns, Some(check_schema()));
    assert_eq!(
        check_schema().describe(),
        "an object with passed (yes or no) and output (text)"
    );
    let Schema::Record(record) = check_schema() else {
        panic!("a check is a record");
    };
    assert_eq!(record.name, "check");
}

#[test]
fn the_terms_tell_apart_what_the_arguments_hold() {
    let mut command = compare();
    assert_eq!(
        command.terms(),
        "compare --days 7 in the image 0123456789ab, up to 256 MiB and 60 s"
    );
    command.run = ["sh", "-c", "echo a b", "", "\u{1b}[2J"]
        .map(str::to_owned)
        .to_vec();
    command.result = CommandResult::Check;
    command.confidential = false;
    assert_eq!(
        command.terms(),
        "sh -c \"echo a b\" \"\" \"\\u001b[2J\" in the image 0123456789ab, up to 256 MiB and 60 s, as a check, with a public result"
    );
}

fn on_a_copy() -> Command {
    Command {
        phrase: "Run compare on {copy}".to_owned(),
        on: CommandOn::Copy,
        protected: vec!["tests/".to_owned(), "Makefile".to_owned()],
        ..compare()
    }
}

fn free() -> Command {
    Command {
        run: Vec::new(),
        phrase: String::new(),
        result: CommandResult::Check,
        on: CommandOn::Copy,
        free: true,
        ..compare()
    }
}

fn why_not(command: Command, change: impl FnOnce(&mut Command)) -> String {
    let mut command = command;
    change(&mut command);
    let problem = command.check("compare").unwrap_err();
    problem
        .strip_prefix("command `compare`: ")
        .unwrap()
        .to_owned()
}

#[test]
fn what_a_command_works_on_is_written_only_when_it_is_a_copy() {
    let text = serde_json::to_string(&compare()).unwrap();
    for field in ["\"on\"", "protected", "free"] {
        assert!(!text.contains(field), "{text}");
    }
    for command in [compare(), on_a_copy(), free()] {
        assert_eq!(command.check("compare"), Ok(()));
        let text = serde_json::to_string(&command).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&text).unwrap(), command);
    }
}

#[test]
fn only_a_command_on_a_copy_protects_or_is_free() {
    assert_eq!(
        why_not(compare(), |command| command.protected =
            vec!["a/".to_owned()]),
        "protected needs a copy to protect: write on = \"copy\""
    );
    assert_eq!(
        why_not(free(), |command| command.on = CommandOn::Data),
        "free needs a copy to work on: write on = \"copy\""
    );
    assert_eq!(
        why_not(free(), |command| command.protected = vec!["a/".to_owned()]),
        "protected and free do not go together: what a free command writes stays in the copy"
    );
}

#[test]
fn a_command_on_a_copy_has_a_place_for_it_in_its_phrase() {
    assert_eq!(
        why_not(on_a_copy(), |command| command.phrase =
            "Run compare".to_owned()),
        "the phrase `Run compare` needs a hole for the copy, as in `Run compare on {copy}`"
    );
}

#[test]
fn a_free_command_says_neither_what_it_runs_nor_how_it_is_asked() {
    assert_eq!(
        why_not(free(), |command| command.run = vec!["sh".to_owned()]),
        "a free command has no run: the agent writes what it runs"
    );
    assert_eq!(
        why_not(free(), |command| command.phrase = "Run compare".to_owned()),
        "a free command has no phrase: only an agent can use it, with <name> to run"
    );
}

#[test]
fn a_protected_path_stays_inside_and_is_written_once() {
    for path in ["", "/", "/etc", "../tests", "a/../b", "./a", "a//b", "a:b"] {
        assert!(
            why_not(on_a_copy(), |command| command.protected =
                vec![path.to_owned()])
            .starts_with(&format!("`{path}` is not a path to protect")),
            "{path}"
        );
    }
    for (one, another) in [("a/", "a/"), ("a/", "a/b/"), ("a/b", "a/"), ("a", "a/")] {
        assert_eq!(
            why_not(on_a_copy(), |command| command.protected =
                vec![one.to_owned(), another.to_owned()]),
            format!("`{one}` and `{another}` protect the same place")
        );
    }
    let apart = Command {
        protected: ["a/b/", "a/bc/", "ab"].map(str::to_owned).to_vec(),
        ..on_a_copy()
    };
    assert_eq!(apart.check("compare"), Ok(()));
}

#[test]
fn the_terms_say_what_a_command_does_with_a_copy() {
    assert_eq!(
        on_a_copy().terms(),
        "compare --days 7 in the image 0123456789ab, up to 256 MiB and 60 s, on a copy that it cannot change, with tests/ and Makefile from the original"
    );
    assert_eq!(
        free().terms(),
        "whatever the agent writes in the image 0123456789ab, up to 256 MiB and 60 s, on a copy that it can change, as a check"
    );
}

#[test]
fn an_agent_runs_a_command_on_a_copy_without_choosing_the_copy() {
    let op = command_op("compare", &on_a_copy());
    assert_eq!(op.mode.as_deref(), Some("run"));
    assert_eq!(op.copy_parameter(), Some("copy"));
    assert_eq!(
        shown_to_a_model(&op.parameters),
        json!({ "type": "object", "properties": {}, "required": [] })
    );
    let op = command_op("compare", &free());
    assert_eq!(op.mode.as_deref(), Some("run"));
    assert_eq!(op.copy_parameter(), None);
    assert!(op.phrases.is_empty());
    assert_eq!(op.parameters["required"], json!(["command"]));
    assert_eq!(command_op("compare", &compare()).mode, None);
}
