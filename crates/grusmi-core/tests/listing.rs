mod support;

use std::collections::BTreeMap;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::EMPTY_FOLDER;
use grusmi_abi::flows::Taint;
use grusmi_abi::{Confidentiality, Input, JobId, JobSpec, Output, Pid};
use grusmi_core::ToolInfo;
use grusmi_core::interpreter::{Advance, Completion, Interpreter};
use grusmi_lang::{Phrases, compile};
use serde_json::{Value, json};
use support::{Run, Setup, acting_with, placing, submitted};

fn op(name: &str, phrase: &str) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        description: String::new(),
        parameters: json!({
            "properties": { "path": { "type": "string" } },
            "required": ["path"],
        }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: false,
        class: OpClass::Observe,
        mode: None,
        destinations: vec!["path".to_owned()],
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

fn read_as(line: &str, answer: &str) -> Result<Value, String> {
    let lists_a_folder = line.starts_with("List the files");
    let ops = [
        op("fs.list", "List the files in {path}"),
        op("fs.read", "Read {path}"),
    ];
    let source = format!("Program p\n\n{line}, into found\nReturn found\n");
    let executable = compile(&source, &Phrases::new(&ops).unwrap()).unwrap();
    let mut interpreter = Interpreter::new(executable, BTreeMap::new(), &[]).unwrap();
    interpreter.advance();
    interpreter.complete(vec![Completion {
        line: 3,
        result: Ok(answer.to_owned()),
        origins: Taint::default(),
        lists_a_folder,
    }]);
    match interpreter.advance() {
        Advance::Finished(Ok(_)) => Ok(interpreter.returned().unwrap().clone()),
        Advance::Finished(Err(reason)) => Err(reason),
        other => panic!("the program goes on: {other:?}"),
    }
}

const NAMES: &str = "List the files in inbox/, as a list of file names";
const TEXTS: &str = "List the files in inbox/, as a list of text";

#[test]
fn the_files_of_a_folder_are_a_list_of_file_names_without_its_folders() {
    assert_eq!(
        read_as(NAMES, "a.txt\narchive/\nb c.txt"),
        Ok(json!(["a.txt", "b c.txt"]))
    );
    assert_eq!(read_as(NAMES, "archive/"), Ok(json!([])));
}

#[test]
fn a_list_of_text_keeps_the_folders() {
    assert_eq!(
        read_as(TEXTS, "a.txt\narchive/"),
        Ok(json!(["a.txt", "archive/"]))
    );
}

#[test]
fn an_empty_folder_is_an_empty_list() {
    assert_eq!(read_as(NAMES, EMPTY_FOLDER), Ok(json!([])));
    assert_eq!(read_as(TEXTS, EMPTY_FOLDER), Ok(json!([])));
}

#[test]
fn a_file_called_empty_is_not_an_empty_folder() {
    for listing in ["(empty)", "(empty)\na.txt"] {
        let names: Vec<&str> = listing.lines().collect();
        assert_eq!(read_as(NAMES, listing), Ok(json!(names)));
        assert_eq!(read_as(TEXTS, listing), Ok(json!(names)));
    }
}

#[test]
fn a_file_named_like_a_list_does_not_hide_the_others() {
    assert_eq!(
        read_as(NAMES, "[]\n[\"x\"]\na.txt"),
        Ok(json!(["[]", "[\"x\"]", "a.txt"]))
    );
}

#[test]
fn a_name_that_cannot_choose_a_file_fails_the_line() {
    assert_eq!(
        read_as(NAMES, "a.txt\n..\\b"),
        Err("line 3: the result must be a list of file name".to_owned())
    );
}

#[test]
fn only_a_folder_is_read_line_by_line() {
    let line = "Read inbox/names.json, as a list of file names";
    assert_eq!(read_as(line, "[\"a.txt\"]"), Ok(json!(["a.txt"])));
    assert!(read_as(line, "a.txt\nb.txt").is_err());
    assert_eq!(
        read_as("List the files in inbox/", "a.txt\nb.txt"),
        Ok(json!("a.txt\nb.txt"))
    );
}

#[test]
fn a_listed_name_with_spaces_around_it_is_never_changed_into_another() {
    for listing in ["a.txt\n b.txt", "a.txt\nb.txt ", "a.txt\n   "] {
        assert_eq!(
            read_as(NAMES, listing),
            Err("line 3: the result must be a list of file name".to_owned()),
            "{listing:?}"
        );
    }
    assert_eq!(read_as(TEXTS, " b.txt"), Ok(json!([" b.txt"])));
}

const NUMBER: &str = "Read inbox/count.txt, as an integer";
const STATUS: &str = "Read inbox/status.json, as a status with ok (yes or no)";
const NAME: &str = "Read inbox/name.txt, as a file name";
const SURE: &str = "Read inbox/sure.txt, as yes or no";

#[test]
fn what_an_action_gives_is_read_whole_without_the_spaces_around_it() {
    for (line, answer, value) in [
        (NUMBER, " 4\r\n", json!(4)),
        (STATUS, "\n{\"ok\": true}\n", json!({ "ok": true })),
        (NAME, " a b.txt\n", json!("a b.txt")),
        (SURE, "yes\n", json!(true)),
        ("Read inbox/a.txt", " two\n\n", json!(" two\n\n")),
        ("Read inbox/a.txt, as text", " two\n\n", json!(" two\n\n")),
    ] {
        assert_eq!(read_as(line, answer), Ok(value), "{line}");
    }
}

#[test]
fn what_an_action_gives_may_have_fields_that_nobody_asked_for() {
    for answer in [
        "{\"ok\": true, \"id\": 7}",
        "{\"id\": {\"ok\": false}, \"ok\": true}",
    ] {
        assert_eq!(read_as(STATUS, answer), Ok(json!({ "ok": true })));
    }
}

#[test]
fn a_field_that_an_action_gives_in_another_way_is_still_refused() {
    for answer in [
        "{\"OK\": true, \"id\": 7}",
        "{\"ok\": \"yes\", \"id\": 7}",
        "{\"ok\": true, \"ok\": false}",
        "{\"id\": 7}",
    ] {
        assert!(read_as(STATUS, answer).is_err(), "{answer}");
    }
}

#[test]
fn a_value_inside_something_else_is_not_the_result_of_an_action() {
    for (line, answer) in [
        (
            NUMBER,
            "Error: failed to compute count.\nExample:\n```\n0\n```\n",
        ),
        (NUMBER, "```\n0\n```"),
        (NUMBER, "\"4\""),
        (
            STATUS,
            "<html><body>Service error <!-- {\"ok\": true} --></body></html>",
        ),
        (STATUS, "It is fine: {\"ok\": true}"),
        (STATUS, "```json\n{\"ok\": true}\n```"),
        (NAME, "bad/path\n```\nother.txt\n```"),
        (SURE, "\"yes\"."),
    ] {
        let refused = read_as(line, answer).unwrap_err();
        assert!(refused.starts_with("line 3: "), "{line}: {refused}");
    }
}

fn given_by(op_name: &str, line: &str, answer: &str) -> Result<Value, String> {
    let source = format!("Program p\n\n{line}, into found\nReturn found\n");
    let executable = acting_with(&[op(op_name, "List what {path} has")], &source);
    let tool = ToolInfo {
        name: op_name.to_owned(),
        effects: false,
        class: OpClass::Observe,
        destinations: vec!["path".to_owned()],
        ..placing()
    };
    let setup = Setup {
        extra_tools: vec![tool],
        ..Setup::default()
    };
    let mut run = Run::new(setup.build());
    let mut step = run.step(submitted(0, JobSpec::new(executable)));
    if let [Output::ResolveAction { .. }] = &step.outputs[..] {
        step = run.step(Input::ActionResolved {
            pid: Pid(0),
            call_id: "action".to_owned(),
            resolved: None,
            unresolved: None,
        });
    }
    assert!(matches!(&step.outputs[..], [Output::RunTool { .. }]));
    run.step(Input::ToolCompleted {
        pid: Pid(0),
        call_id: "action".to_owned(),
        output: answer.to_owned(),
        failed: false,
    });
    let value = run.kernel.job_value(JobId(0));
    value.ok_or_else(|| run.kernel.job_output(JobId(0)).unwrap())
}

#[test]
fn a_list_that_is_not_of_a_folder_is_read_by_its_type() {
    let texts = "List what box/ has, as a list of text";
    let numbers = "List what box/ has, as a list of integers";
    assert_eq!(
        given_by("mail.list", texts, r#"["a@x.com","b@x.com"]"#),
        Ok(json!(["a@x.com", "b@x.com"]))
    );
    assert_eq!(given_by("mail.list", numbers, "[1,2]"), Ok(json!([1, 2])));
    assert!(given_by("mail.list", texts, "a@x.com\nb@x.com").is_err());
}
