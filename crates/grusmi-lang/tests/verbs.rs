mod support;

use grusmi_abi::Step;
use grusmi_lang::{CompileError, Phrases};
use support::{fetching, file_ops, op, sending, world};

fn problem(ops: &[grusmi_abi::device::OpSpec], line: &str) -> String {
    let source = format!("Program p\nInput data (public): x\n\n{line}\n");
    let CompileError {
        line: at, message, ..
    } = grusmi_lang::compile(&source, &Phrases::new(ops).unwrap()).expect_err(line);
    assert_eq!(at, 4, "{message}");
    message
}

const TO_A_MODEL: &str = "To ask a model instead, start with another word.";

#[test]
fn a_verb_that_no_node_offers_does_not_reach_a_model() {
    for verb in ["Read", "Save", "Fetch", "Run", "Send", "Copy"] {
        for line in [
            format!("{verb} {{data}} to a@b.c"),
            format!("{verb} {{data}}, into x"),
            format!("{verb}, please, {{data}}"),
            format!("{verb}: {{data}}"),
        ] {
            assert_eq!(
                problem(&[], &line),
                format!("{verb} is an action and no node here offers it. {TO_A_MODEL}"),
                "{line}"
            );
        }
    }
}

#[test]
fn a_verb_written_in_no_known_way_tells_the_ways_there_are() {
    let commands = [
        op("run.compare", "Run compare on {data}", &["data"]),
        op("run.tests", "Run tests on {work}", &["work"]),
    ];
    assert_eq!(
        problem(&commands, "Run comapre on {data}, into changes"),
        format!(
            "Run is an action here and must be written as: Run compare on <data> or Run tests on <work>. {TO_A_MODEL}"
        )
    );
    assert_eq!(
        problem(&world(), "Send {data}"),
        format!(
            "Send is an action here and must be written as: Send <content> to <to>. {TO_A_MODEL}"
        )
    );
    assert_eq!(
        problem(&file_ops("fs"), "Read: {data}"),
        format!("Read is an action here and must be written as: Read <path>. {TO_A_MODEL}")
    );
    assert_eq!(
        problem(&[fetching()], "Read {data}"),
        format!("Read is an action and no node here offers it. {TO_A_MODEL}")
    );
}

#[test]
fn the_verb_of_a_branch_is_checked_too() {
    let source = "Program p\nInput data (public): x, as yes or no\n\nIn parallel:\n  Say hello\n  Send {data}\nIf data is yes:\n  Copy it\n";
    let error = grusmi_lang::compile(source, &Phrases::builtin()).unwrap_err();
    assert_eq!(error.line, 6);
    let source = source.replace("  Send {data}\n", "  Say bye\n");
    let error = grusmi_lang::compile(&source, &Phrases::builtin()).unwrap_err();
    assert_eq!(error.line, 8);
}

#[test]
fn a_word_that_only_looks_like_a_verb_still_reaches_a_model() {
    for line in [
        "Reading {data}, say what it is",
        "Runs of {data}: count them",
        "Send-off {data}",
        "read {data}",
        "Please Send {data}",
        "List what {data} says",
    ] {
        let source = format!("Program p\nInput data (public): x\n\n{line}\n");
        let program = grusmi_lang::compile(&source, &Phrases::builtin()).unwrap();
        assert!(matches!(program.body[0], Step::Instruct { .. }), "{line}");
    }
}

#[test]
fn the_objective_of_an_agent_may_start_with_any_verb() {
    let source = "Program p\n\nAgent using notes/ to change, up to 5 actions:\n  Read every note.\n  Send nothing.\n  Run no command.\n";
    let ops = file_ops("fs");
    assert!(grusmi_lang::compile(source, &Phrases::new(&ops).unwrap()).is_ok());
    assert!(!ops.contains(&sending()));
}
