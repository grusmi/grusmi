mod support;

use grusmi_abi::exe::Reference;
use grusmi_abi::{Range, Schema, Step, Value};
use grusmi_lang::Phrases;
use support::{compile, file_ops};

#[test]
fn into_binds_a_variable() {
    let exe = compile("Program p\n\nSummarize the notes, into summary\nReturn summary\n").unwrap();
    assert_eq!(
        exe.body[0],
        Step::Instruct {
            line: 3,
            text: "Summarize the notes".to_owned(),
            schema: Schema::Text,
            into: Some("summary".to_owned()),
            can: Vec::new(),
            reads: Vec::new()
        }
    );
    assert_eq!(
        exe.body[1],
        Step::Return {
            line: 4,
            value: Value::Var(Reference {
                var: "summary".to_owned(),
                field: None
            })
        }
    );
}

#[test]
fn into_needs_the_comma_suffix() {
    let exe = compile("Program p\n\nTurn the text into a list\n").unwrap();
    assert_eq!(
        exe.body[0],
        Step::Instruct {
            line: 3,
            text: "Turn the text into a list".to_owned(),
            schema: Schema::Text,
            into: None,
            can: Vec::new(),
            reads: Vec::new()
        }
    );
}

#[test]
fn return_literal_keeps_its_commas() {
    let exe = compile("Program p\n\nReturn \"a, into b\"\n").unwrap();
    assert_eq!(
        exe.body[0],
        Step::Return {
            line: 3,
            value: Value::Text("a, into b".to_owned())
        }
    );
}

#[test]
fn inputs_can_be_returned() {
    assert!(compile("Program p\nInput who: x\n\nReturn who\n").is_ok());
}

#[test]
fn returning_an_unknown_variable_is_rejected() {
    let err = compile("Program p\n\nReturn nothing\n").unwrap_err();
    assert_eq!(err.line, 3);
}

#[test]
fn into_cannot_redefine_an_input() {
    assert!(compile("Program p\nInput who: x\n\nFind someone, into who\n").is_err());
}

#[test]
fn a_line_after_return_is_rejected() {
    let err = compile("Program p\n\nReturn \"done\"\nSay more\n").unwrap_err();
    assert_eq!(err.line, 4);
}

#[test]
fn an_invalid_variable_name_is_rejected() {
    assert!(compile("Program p\n\nCount, into Total\n").is_err());
}

const LINK: &str = "Program p\n\nOpen it, as a pr with link and number (an integer), into pr\n";

#[test]
fn returning_a_field_has_the_type_of_the_field() {
    let exe = compile(&format!("{LINK}Return pr number\n")).unwrap();
    assert_eq!(exe.output, Schema::Integer(Range::default()));
    assert_eq!(
        exe.body[1],
        Step::Return {
            line: 4,
            value: Value::Var(Reference {
                var: "pr".to_owned(),
                field: Some("number".to_owned())
            })
        }
    );
    let text = compile(&format!("{LINK}Return pr link\n")).unwrap();
    assert_eq!(text.output, Schema::Text);
}

#[test]
fn returning_an_unknown_field_lists_the_fields() {
    let err = compile(&format!("{LINK}Return pr url\n")).unwrap_err();
    assert_eq!(err.line, 4);
    assert_eq!(
        err.message,
        "pr has no field \"url\"; it has link and number"
    );
    let plain = compile("Program p\nInput who: x\n\nReturn who name\n").unwrap_err();
    assert_eq!(plain.message, "who is text and has no fields");
}

#[test]
fn two_returns_of_different_types_are_rejected() {
    let err = compile("Program p\nInput m: x\n\nCount, as an integer, into n\nIf m is fast:\n  Return n\nReturn \"none\"\n").unwrap_err();
    assert_eq!(err.line, 7);
    assert_eq!(
        err.message,
        "this Return gives text and the one on line 6 gives an integer"
    );
}

#[test]
fn text_and_an_option_return_text() {
    let exe = compile(
        "Program p\n\nDecide it: a or b, into x\nIf x is a:\n  Return x\nReturn \"other\"\n",
    )
    .unwrap();
    assert_eq!(exe.output, Schema::Text);
    let only = compile("Program p\n\nDecide it: a or b, into x\nReturn x\n").unwrap();
    assert_eq!(
        only.output,
        Schema::OneOf(vec!["a".to_owned(), "b".to_owned()])
    );
    let none = compile("Program p\n\nSay hi\n").unwrap();
    assert_eq!(none.output, Schema::Text);
}

#[test]
fn a_typed_program_must_always_return() {
    let err = compile("Program p\nInput m: x\n\nCount, as an integer, into n\nIf m is fast:\n  Return n\nSay hi\n").unwrap_err();
    assert_eq!(err.line, 7);
    assert_eq!(
        err.message,
        "the program returns an integer on line 6, so every path must end in Return"
    );
}

#[test]
fn a_line_that_ends_in_a_comma_continues_when_the_next_one_is_deeper() {
    let exe = compile("Program p\nInput who: a person,\n  by name\n\nOpen it for {who},\n    then sum it,\n  as an integer, into n\nReturn n\n").unwrap();
    assert_eq!(exe.inputs[0].description, "a person, by name");
    let Step::Instruct { line, text, .. } = &exe.body[0] else {
        panic!("not an instruction")
    };
    assert_eq!(
        (*line, text.as_str()),
        (5, "Open it for {who}, then sum it")
    );
}

#[test]
fn a_line_that_does_not_end_in_a_comma_is_not_continued() {
    let err = compile("Program p\n\nOpen it\n  and sum it, into n\n").unwrap_err();
    assert_eq!(
        (err.line, err.message.as_str()),
        (4, "unexpected indentation")
    );
    let flat = compile("Program p\n\nOpen it,\nSum it\n").unwrap();
    assert_eq!(flat.body.len(), 2);
}

fn instruct_permissions(body: &[Step], found: &mut Vec<Vec<String>>) {
    for step in body {
        match step {
            Step::Instruct { can, .. } => found.push(can.iter().map(ToString::to_string).collect()),
            Step::If {
                then, otherwise, ..
            } => {
                instruct_permissions(then, found);
                instruct_permissions(otherwise, found);
            }
            Step::Parallel { branches, .. } => instruct_permissions(branches, found),
            Step::ForEach(repeated) => instruct_permissions(&repeated.body, found),
            Step::Act { .. } | Step::Agent { .. } | Step::Decide { .. } | Step::Return { .. } => {}
        }
    }
}

#[test]
fn an_instruction_has_no_permissions_even_beside_an_action() {
    let source = "Program p\n\nRead docs/a.txt, into notes\nDecide what to do: act or wait, into choice\nIf choice is act:\n  Act on {notes}, into acted\n  Return acted\nOtherwise:\n  In parallel:\n    Think about {notes}, into a\n    Think twice about {notes}, into b\n  Combine {a} and {b}, into joined\n  Return joined\nReturn notes\n";
    let phrases = Phrases::new(&file_ops("fs")).unwrap();
    let exe = grusmi_lang::compile(source, &phrases).unwrap();
    assert_eq!(exe.can_text(), ["fs.read in docs/a.txt"]);
    let mut found = Vec::new();
    instruct_permissions(&exe.body, &mut found);
    assert_eq!(found, vec![Vec::<String>::new(); 4]);
}
