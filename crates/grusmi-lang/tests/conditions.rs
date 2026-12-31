mod support;

use grusmi_abi::exe::{Condition, Reference, Test};
use grusmi_abi::{Executable, Range, Schema, Step, Value};
use support::compile;

const TRIAGE: &str = "Program triage\nInput t: a ticket\n\nDecide what {t} is: bug or question, into kind\nIf kind is question:\n  Answer {t} briefly, into answer\n  Return answer\nReturn \"routed\"\n";

#[test]
fn if_nests_its_block() {
    let exe = compile(TRIAGE).unwrap();
    assert_eq!(
        exe.body[1],
        Step::If {
            line: 5,
            condition: Condition {
                of: Reference {
                    var: "kind".to_owned(),
                    field: None
                },
                test: Test::Word("question".to_owned()),
            },
            then: vec![
                Step::Instruct {
                    line: 6,
                    text: "Answer {t} briefly".to_owned(),
                    schema: Schema::Text,
                    into: Some("answer".to_owned()),
                    can: Vec::new(),
                    reads: vec!["t".to_owned()]
                },
                Step::Return {
                    line: 7,
                    value: Value::Var(Reference {
                        var: "answer".to_owned(),
                        field: None
                    })
                },
            ],
            otherwise: Vec::new(),
        }
    );
    assert_eq!(exe.body.len(), 3);
}

#[test]
fn if_must_compare_against_a_decide_option() {
    let err = compile("Program p\n\nDecide it: a or b, into x\nIf x is c:\n  Say c\n").unwrap_err();
    assert_eq!(err.line, 4);
}

#[test]
fn if_on_an_unknown_variable_is_rejected() {
    assert!(compile("Program p\n\nIf ghost is a:\n  Say a\n").is_err());
}

#[test]
fn if_branch_variables_do_not_leak() {
    let err = compile(
        "Program p\n\nDecide it: a or b, into x\nIf x is a:\n  Find more, into extra\nReturn extra\n",
    )
    .unwrap_err();
    assert_eq!(err.line, 6);
}

#[test]
fn an_empty_if_block_is_rejected() {
    assert!(compile("Program p\n\nDecide it: a or b, into x\nIf x is a:\nReturn x\n").is_err());
}

#[test]
fn indentation_cannot_skip_a_level() {
    let err =
        compile("Program p\n\nDecide it: a or b, into x\nIf x is a:\n      Say a\n").unwrap_err();
    assert_eq!(err.line, 5);
}

#[test]
fn if_on_an_input_accepts_any_word() {
    assert!(compile("Program p\nInput mode: x\n\nIf mode is fast:\n  Hurry\n").is_ok());
}

const DIAGNOSIS: &str = "Program p\nInput t: a ticket\n\nDiagnose {t}, as a diagnosis with cause, severity from 1 to 5, score (a number), urgent (yes or no), kind (one of bug or feature) and tags (a list of text), into diagnosis\n";

fn with(rest: &str) -> Result<Executable, grusmi_lang::CompileError> {
    compile(&format!("{DIAGNOSIS}{rest}"))
}

fn test_of(condition: &str) -> Condition {
    let exe = with(&format!("If {condition}:\n  Say it\n")).unwrap();
    let Step::If { condition, .. } = &exe.body[1] else {
        panic!("not an if")
    };
    condition.clone()
}

fn problem(condition: &str) -> String {
    let error = with(&format!("If {condition}:\n  Say it\n")).unwrap_err();
    assert_eq!(error.line, 5);
    error.message
}

fn field(name: &str) -> Reference {
    Reference {
        var: "diagnosis".to_owned(),
        field: Some(name.to_owned()),
    }
}

#[test]
fn a_field_is_compared_with_a_number() {
    assert_eq!(
        test_of("diagnosis severity is 4 or more"),
        Condition {
            of: field("severity"),
            test: Test::AtLeast(4.into()),
        }
    );
    assert_eq!(
        test_of("diagnosis severity is 4").test,
        Test::Equal(4.into())
    );
    assert_eq!(
        test_of("diagnosis score is 0.5 or more").test,
        Test::AtLeast(serde_json::from_str("0.5").unwrap())
    );
    assert!(problem("diagnosis severity is high").contains("number"));
    assert!(problem("diagnosis severity is 4 or less").contains("number"));
}

#[test]
fn a_flag_is_compared_with_yes_and_no() {
    assert_eq!(test_of("diagnosis urgent is yes").test, Test::Flag(true));
    assert_eq!(test_of("diagnosis urgent is no").test, Test::Flag(false));
    assert!(problem("diagnosis urgent is true").contains("yes or no"));
}

#[test]
fn a_text_and_an_option_are_compared_with_a_word() {
    assert_eq!(
        test_of("diagnosis cause is unknown").test,
        Test::Word("unknown".to_owned())
    );
    assert_eq!(
        test_of("diagnosis kind is bug").test,
        Test::Word("bug".to_owned())
    );
    assert!(problem("diagnosis kind is bugs").contains("bug or feature"));
    assert!(problem("diagnosis cause is not known").contains("single word"));
}

#[test]
fn a_text_cannot_be_compared_with_a_number() {
    for condition in ["diagnosis cause is 4", "t is 4 or more"] {
        let message = problem(condition);
        assert!(message.contains("`as`"), "{message}");
    }
}

#[test]
fn an_unknown_field_lists_the_fields() {
    assert_eq!(
        problem("diagnosis level is 4"),
        "diagnosis has no field \"level\"; it has cause, severity, score, urgent, kind and tags"
    );
}

#[test]
fn a_record_needs_a_field() {
    let message = problem("diagnosis is bad");
    assert!(message.contains("one of its fields"), "{message}");
}

#[test]
fn a_list_cannot_be_compared() {
    assert_eq!(
        problem("diagnosis tags is urgent"),
        "a list cannot be compared"
    );
}

#[test]
fn a_condition_round_trips_as_json() {
    let exe = with("If diagnosis severity is 4 or more:\n  Say it\nIf diagnosis score is 1.5:\n  Say it\nIf diagnosis urgent is yes:\n  Say it\n").unwrap();
    let json = serde_json::to_string(&exe).unwrap();
    assert!(
        json.contains(r#""test":{"kind":"at_least","value":4}"#),
        "{json}"
    );
    assert_eq!(Executable::from_json(&json).unwrap(), exe);
}

#[test]
fn otherwise_nests_its_block() {
    let exe = with("If diagnosis urgent is yes:\n  If t is a:\n    Say a\n  Otherwise:\n    Say b\nOtherwise:\n  Say c\n  Say d\nSay e\n").unwrap();
    assert_eq!(exe.body.len(), 3);
    let Step::If {
        then, otherwise, ..
    } = &exe.body[1]
    else {
        panic!("not an if")
    };
    assert_eq!(otherwise.len(), 2);
    assert!(matches!(&then[..], [Step::If { otherwise, .. }] if otherwise.len() == 1));
}

#[test]
fn otherwise_without_if_is_rejected() {
    for (source, line) in [
        ("Otherwise:\n  Say it\n", 5),
        ("If t is a:\n  Say a\nSay b\nOtherwise:\n  Say c\n", 8),
        (
            "If t is a:\n  Say a\nOtherwise:\n  Say b\nOtherwise:\n  Say c\n",
            9,
        ),
    ] {
        let error = with(source).unwrap_err();
        assert_eq!(error.line, line);
        assert!(error.message.contains("right after the block of an If"));
    }
}

#[test]
fn otherwise_needs_a_colon() {
    let error = with("If t is a:\n  Say a\nOtherwise\n  Say b\n").unwrap_err();
    assert_eq!(
        (error.line, error.message.as_str()),
        (7, "Otherwise must read Otherwise:")
    );
    assert!(with("Otherwise say it\n").is_err());
    let comma = with("If t is a:\n  Say a\nOtherwise, say b\n").unwrap_err();
    assert_eq!(comma.message, "Otherwise must read Otherwise:");
    assert!(with("Otherwiseness is a word about {diagnosis}\n").is_ok());
    assert!(with("If t is a:\n  Say a\nOtherwise:\nSay b\n").is_err());
}

#[test]
fn otherwise_cannot_run_in_parallel() {
    let error = with("In parallel:\n  Say a\n  Otherwise:\n").unwrap_err();
    assert_eq!(error.line, 7);
}

#[test]
fn a_branch_cannot_change_the_type_of_an_outer_variable() {
    for branch in [
        "If t is a:\n  Look again, into n\n",
        "If t is a:\n  Say a\nOtherwise:\n  Look again, into n\n",
        "If t is a:\n  Decide it: a or b, into n\n",
        "If t is a:\n  If t is b:\n    Look again, into n\n",
        "If t is a:\n  In parallel:\n    Look again, into n\n",
    ] {
        let source = format!("Count, as an integer, into n\n{branch}Return n\n");
        let error = with(&source).unwrap_err();
        assert!(
            error.message.contains("an integer outside this branch"),
            "{error}"
        );
    }
}

#[test]
fn a_branch_can_rewrite_an_outer_variable_of_the_same_type() {
    let exe = with("Count {diagnosis}, as an integer, into n\nIf t is a:\n  Count again, as an integer, into n\n  Look, into extra\n  Count that using {extra}, as an integer, into extra\nReturn n\n").unwrap();
    assert_eq!(exe.output, Schema::Integer(Range::default()));
    assert!(with("Look at {diagnosis}, into n\nCount, as an integer, into n\nReturn n\n").is_ok());
}

#[test]
fn returning_in_both_branches_always_returns() {
    let exe = with(
        "Count, as an integer, into n\nIf n is 4 or more:\n  Return n\nOtherwise:\n  Return diagnosis severity\n",
    );
    assert!(
        exe.unwrap_err()
            .message
            .contains("this Return gives an integer from 1 to 5")
    );
    let exe = with("Count {diagnosis}, as an integer, into n\nCount, as an integer, into m\nIf n is 4 or more:\n  Return n\nOtherwise:\n  Return m\n").unwrap();
    assert_eq!(exe.output, Schema::Integer(Range::default()));
}
