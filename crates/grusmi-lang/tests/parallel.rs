mod support;

use grusmi_abi::Step;
use support::compile;

const RESEARCH: &str = "Program research\nInput t: a ticket\n\nIn parallel:\n  Open the logs about {t}, into logs\n  Open the code about {t}, into code\nCompare {logs} and {code}, into diagnosis\nReturn diagnosis\n";

#[test]
fn parallel_branches_are_instructions() {
    let exe = compile(RESEARCH).unwrap();
    let Step::Parallel { line, branches } = &exe.body[0] else {
        panic!("not parallel")
    };
    assert_eq!(*line, 4);
    assert_eq!(branches.len(), 2);
    assert!(matches!(&branches[1], Step::Instruct { into: Some(v), .. } if v == "code"));
}

#[test]
fn parallel_variables_are_visible_after_the_block() {
    assert!(compile(RESEARCH).is_ok());
}

#[test]
fn two_branches_cannot_write_the_same_variable() {
    let err =
        compile("Program p\n\nIn parallel:\n  Open a, into x\n  Open b, into x\n").unwrap_err();
    assert_eq!(err.line, 5);
}

#[test]
fn parallel_cannot_nest_blocks() {
    assert!(compile("Program p\nInput m: x\n\nIn parallel:\n  If m is a:\n    Say a\n").is_err());
}

#[test]
fn parallel_cannot_contain_decide_or_return() {
    assert!(compile("Program p\n\nIn parallel:\n  Return \"x\"\n").is_err());
    assert!(compile("Program p\n\nIn parallel:\n  Decide it: a or b, into x\n").is_err());
}
