mod support;

use grusmi_abi::Step;
use support::compile;

#[test]
fn decide_has_closed_options() {
    let exe = compile(
        "Program p\nInput t: a ticket\n\nDecide what {t} is: bug, question or feature, into kind\nReturn kind\n",
    )
    .unwrap();
    assert_eq!(
        exe.body[0],
        Step::Decide {
            line: 4,
            question: "what {t} is".to_owned(),
            options: vec![
                "bug".to_owned(),
                "question".to_owned(),
                "feature".to_owned()
            ],
            into: "kind".to_owned(),
            reads: vec!["t".to_owned()],
        }
    );
}

#[test]
fn decide_splits_at_the_last_colon() {
    let exe = compile("Program p\n\nDecide what this means: a or b: yes or no, into x\nReturn x\n")
        .unwrap();
    let Step::Decide {
        question, options, ..
    } = &exe.body[0]
    else {
        panic!("not a decide")
    };
    assert_eq!(question, "what this means: a or b");
    assert_eq!(options, &vec!["yes".to_owned(), "no".to_owned()]);
}

#[test]
fn decide_needs_into() {
    let err = compile("Program p\n\nDecide what it is: a or b\n").unwrap_err();
    assert_eq!(err.line, 3);
}

#[test]
fn decide_needs_two_distinct_options() {
    assert!(compile("Program p\n\nDecide it: a, into x\n").is_err());
    assert!(compile("Program p\n\nDecide it: a or a, into x\n").is_err());
}
