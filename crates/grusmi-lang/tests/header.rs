mod support;

use grusmi_abi::{Range, Schema};
use support::compile;

const HELLO: &str = include_str!("../../../sdk/go/e2e/testdata/hello.grus");
const HELLO_DIGEST: &str = "b0f43793879faa6d73bfb6c25fa8a774cb60b3c64bc5ee22b7c08f3b0dfd9322";

#[test]
fn a_minimal_program_compiles() {
    let exe = compile("Program hello\n\nSay hello\n").unwrap();
    assert_eq!(exe.name, "hello");
    assert!(exe.can.is_empty());
    assert_eq!(exe.body.len(), 1);
}

#[test]
fn inputs_fill_the_header() {
    let exe = compile("Program hello\nInput who: the person\n\nGreet {who}\n").unwrap();
    assert_eq!(exe.inputs[0].name, "who");
    assert_eq!(exe.inputs[0].description, "the person");
}

#[test]
fn a_goal_is_kept_in_the_executable() {
    let exe = compile(
        "Program hello\nGoal: Greet, by name, whoever arrives\nInput who: a person\n\nGreet {who}\n",
    )
    .unwrap();
    assert_eq!(exe.goal.as_deref(), Some("Greet, by name, whoever arrives"));
    assert_eq!(compile("Program hello\n\nSay hi\n").unwrap().goal, None);
}

#[test]
fn a_goal_goes_once_and_before_the_inputs() {
    for (source, line) in [
        ("Program p\nInput a: b\nGoal: x\n\nSay {a}\n", 3),
        ("Program p\nGoal: x\nGoal: y\n\nSay hi\n", 3),
        ("Program p\n\nSay hi\nGoal: x\n", 4),
    ] {
        let err = compile(source).unwrap_err();
        assert_eq!(err.line, line, "{source}");
        assert_eq!(
            err.message, "Goal must appear once, right after Program",
            "{source}"
        );
    }
}

#[test]
fn an_empty_or_long_goal_is_rejected() {
    for text in ["", "   ", &"é".repeat(501)] {
        let err = compile(&format!("Program p\nGoal: {text}\n\nSay hi\n")).unwrap_err();
        assert_eq!(err.line, 2);
        assert_eq!(err.message, "a goal needs between 1 and 500 characters");
    }
    let longest = "é".repeat(500);
    let exe = compile(&format!("Program p\nGoal: {longest}\n\nSay hi\n")).unwrap();
    assert_eq!(exe.goal, Some(longest));
}

#[test]
fn a_goal_cannot_name_a_variable() {
    let err =
        compile("Program p\nGoal: Greet {who}\nInput who: a person\n\nGreet {who}\n").unwrap_err();
    assert_eq!(err.line, 2);
    assert_eq!(err.message, "a goal cannot use variables: {who}");
    let exe = compile("Program p\nGoal: Fill {Name} in\n\nSay hi\n").unwrap();
    assert_eq!(exe.goal.as_deref(), Some("Fill {Name} in"));
}

#[test]
fn an_indented_goal_is_rejected() {
    let err = compile("Program p\n  Goal: x\n\nSay hi\n").unwrap_err();
    assert_eq!(err.line, 2);
}

#[test]
fn a_missing_program_line_is_rejected() {
    let err = compile("Say hello\n").unwrap_err();
    assert_eq!(err.line, 1);
}

#[test]
fn an_invalid_program_name_is_rejected() {
    assert!(compile("Program Hello World\n\nSay hi\n").is_err());
}

#[test]
fn a_repeated_input_is_rejected() {
    let err = compile("Program hello\nInput a: x\nInput a: y\n\nSay hi\n").unwrap_err();
    assert_eq!(err.line, 3);
}

#[test]
fn an_empty_body_is_rejected() {
    assert!(compile("Program hello\n").is_err());
}

#[test]
fn a_tab_in_indentation_is_rejected() {
    let err = compile("Program hello\n\n\tSay hi\n").unwrap_err();
    assert_eq!(err.line, 3);
}

#[test]
fn an_input_can_have_a_type() {
    let exe = compile("Program hello\nInput who: the person\nInput severity: how bad it is, as an integer from 1 to 5\n\nGreet {who} at {severity}\n").unwrap();
    assert_eq!(exe.inputs[0].schema, Schema::Text);
    assert_eq!(exe.inputs[1].description, "how bad it is");
    assert_eq!(
        exe.inputs[1].schema,
        Schema::Integer(Range {
            minimum: Some(1.into()),
            maximum: Some(5.into()),
        })
    );
    let err =
        compile("Program hello\nInput who: the person, as usual\n\nGreet {who}\n").unwrap_err();
    assert_eq!(err.line, 2);
    assert!(err.message.contains("is not a type"), "{err}");
}

#[test]
fn a_program_without_kernel_calls_keeps_its_digest() {
    assert_eq!(compile(HELLO).unwrap().digest(), HELLO_DIGEST);
}

#[test]
fn can_does_not_compile() {
    for (source, line) in [
        ("Program p\nCan fs.read\n\nSay hi\n", 2),
        ("Program p\nCan\n\nSay hi\n", 2),
        (
            "Program p\nInput who: a person\nCan fs.read\n\nGreet {who}\n",
            3,
        ),
        ("Program p\n\nSay hi\nCan fs.read\n", 4),
        ("Program p\n\nIn parallel:\n  Say hi\n  Can fs.read\n", 5),
    ] {
        let err = compile(source).unwrap_err();
        assert_eq!(err.line, line, "{source}");
        assert_eq!(
            err.message, "permissions come from the actions of the program; remove Can",
            "{source}"
        );
    }
    assert!(compile("Program p\n\nCancel the visit\n").is_ok());
}
