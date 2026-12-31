mod support;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::Test;
use grusmi_abi::{Executable, Schema, Step};
use grusmi_lang::{CompileError, Phrases, compile};
use support::op;

const SOURCE: &str = "Program p\nInput data: x\n\nRun tests on {data}, into check\nIf check passed is yes:\n  Return check\nReturn check\n";

fn check() -> Schema {
    grusmi_lang::types::parse_type(1, "a check with passed (yes or no) and output (text)").unwrap()
}

fn commands() -> Phrases {
    let running = |name: &str, phrase: &str, returns: Option<Schema>| OpSpec {
        class: OpClass::Execute,
        effects: false,
        returns,
        ..op(name, phrase, &["data"])
    };
    Phrases::new(&[
        running("run.tests", "Run tests on {data}", Some(check())),
        running("run.compare", "Run compare on {data}", None),
    ])
    .unwrap()
}

fn built(source: &str) -> Result<Executable, CompileError> {
    compile(source, &commands())
}

#[test]
fn a_result_has_the_type_its_operation_declares() {
    let executable = built(SOURCE).unwrap();
    let Step::Act { schema, .. } = &executable.body[0] else {
        panic!("{:?}", executable.body[0]);
    };
    assert_eq!(*schema, check());
    let Step::If { condition, .. } = &executable.body[1] else {
        panic!("{:?}", executable.body[1]);
    };
    assert_eq!(condition.of.field.as_deref(), Some("passed"));
    assert_eq!(condition.test, Test::Flag(true));
    assert_eq!(executable.output, check());
}

#[test]
fn a_declared_type_can_be_repeated_and_not_replaced() {
    let typed =
        |kind: &str| built(&SOURCE.replace(", into check", &format!(", as {kind}, into check")));
    let same = typed("a check with passed (yes or no) and output (text)").unwrap();
    assert_eq!(same.output, check());
    assert_eq!(
        typed("yes or no").unwrap_err().to_string(),
        "line 4: this action always gives an object with passed (yes or no) and output (text): remove , as yes or no"
    );
}

#[test]
fn a_declared_type_needs_no_name() {
    let executable = built("Program p\n\nRun tests on \"a\"\nReturn \"done\"\n").unwrap();
    let Step::Act { schema, into, .. } = &executable.body[0] else {
        panic!("{:?}", executable.body[0]);
    };
    assert_eq!((schema, into), (&check(), &None));
}

#[test]
fn a_result_without_a_declared_type_is_read_with_the_one_of_its_line() {
    let compared = |rest: &str| {
        built(&format!(
            "Program p\nInput data: x\n\nRun compare on {{data}}{rest}, into it\nReturn it\n"
        ))
        .unwrap()
        .output
    };
    assert_eq!(compared(""), Schema::Text);
    assert_eq!(
        compared(", as an integer from 1 to 5").describe(),
        "an integer from 1 to 5"
    );
}
