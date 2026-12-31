mod support;

use std::collections::BTreeMap;

use grusmi_abi::control::JobStatus;
use grusmi_abi::{Block, BlockCause};
use grusmi_testing::{Expect, Mismatch, Outcome, StepBlock, StepRef, judge, steps};
use serde_json::{Value, json};
use support::{VISIT, program};

fn visit_steps() -> Vec<StepRef> {
    steps(&program(VISIT))
}

fn block(target: &str) -> StepBlock {
    StepBlock {
        place: None,
        line: 7,
        block: Block {
            op: "fs.write".to_owned(),
            target: target.to_owned(),
            cause: BlockCause::Scope,
        },
    }
}

fn done(value: Value) -> Outcome {
    Outcome {
        status: Some(JobStatus::Done),
        value: Some(value),
        ran: vec![5, 6],
        calls: vec!["fs.read a".to_owned(), "fs.read b".to_owned()],
        files: BTreeMap::from([(("fs".to_owned(), "a.txt".to_owned()), "hello".to_owned())]),
        ..Outcome::default()
    }
}

fn failed(reason: &str) -> Outcome {
    Outcome {
        status: Some(JobStatus::Failed),
        failure: Some(reason.to_owned()),
        ran: vec![5],
        ..Outcome::default()
    }
}

fn expect(text: &str) -> Expect {
    let file = support::cases(&format!(
        "[[case]]\nname = \"one\"\n[case.expect]\n{text}\n"
    ));
    file.cases[0].expect.clone()
}

fn verdict(text: &str, outcome: &Outcome) -> Vec<Mismatch> {
    judge(&expect(text), outcome, &visit_steps())
}

fn fields(mismatches: &[Mismatch]) -> Vec<&str> {
    mismatches
        .iter()
        .map(|mismatch| mismatch.field.as_str())
        .collect()
}

#[test]
fn every_field_has_its_match_and_its_mismatch() {
    let done = done(json!("Acme: Ana"));
    let failed = failed("line 5: there is no note");
    let table = [
        ("", &done, "status = \"failed\"", "status"),
        ("status = \"failed\"", &failed, "", "status"),
        (
            "output = \"Acme: Ana\"",
            &done,
            "output = \"Acme\"",
            "output",
        ),
        (
            "output_contains = \"Ana\"",
            &done,
            "output_contains = \"Luis\"",
            "output_contains",
        ),
        (
            "status = \"failed\"\nfailure_contains = \"no note\"",
            &failed,
            "status = \"failed\"\nfailure_contains = \"leak\"",
            "failure_contains",
        ),
        (
            "calls = [\"fs.read a\", \"fs.read b\"]",
            &done,
            "calls = [\"fs.read b\", \"fs.read a\"]",
            "calls",
        ),
        (
            "ran = [\"Open the file\", 6]",
            &done,
            "ran = [\"Write\"]",
            "ran",
        ),
        (
            "skipped = [\"Write\"]",
            &done,
            "skipped = [\"Open the file\"]",
            "skipped",
        ),
        (
            "files.fs = { \"a.txt\" = \"hello\" }",
            &done,
            "files.fs = { \"a.txt\" = \"bye\" }",
            "files.fs \"a.txt\"",
        ),
        (
            "files.fs = { \"a.txt\" = \"hello\" }",
            &done,
            "files.fs = { \"b.txt\" = \"\" }",
            "files.fs \"b.txt\"",
        ),
    ];
    for (right, outcome, wrong, field) in table {
        assert_eq!(verdict(right, outcome), [], "{right}");
        assert_eq!(fields(&verdict(wrong, outcome)), [field], "{wrong}");
    }
}

#[test]
fn a_mismatch_shows_both_sides() {
    assert_eq!(
        verdict("output = \"Acme\"", &done(json!("Ana"))),
        [Mismatch {
            field: "output".to_owned(),
            expected: "\"Acme\"".to_owned(),
            actual: "\"Ana\"".to_owned(),
        }]
    );
    let mismatch = &verdict("", &failed("line 5: there is no note"))[0];
    assert_eq!(mismatch.expected, "done");
    assert_eq!(mismatch.actual, "failed: line 5: there is no note");
}

#[test]
fn an_unexpected_block_always_fails() {
    let outcome = Outcome {
        blocks: vec![block("b.txt"), block("a.txt")],
        ..done(json!("x"))
    };
    let mismatches = verdict("", &outcome);
    assert_eq!(fields(&mismatches), ["blocked"]);
    assert_eq!(mismatches[0].expected, "[]");
    assert_eq!(
        mismatches[0].actual,
        "[\"fs.write a.txt\",\"fs.write b.txt\"]"
    );
    let any_order = "blocked = [\"fs.write b.txt\", \"fs.write a.txt\"]";
    assert_eq!(verdict(any_order, &outcome), []);
    let once = "blocked = [\"fs.write a.txt\"]";
    assert_eq!(fields(&verdict(once, &outcome)), ["blocked"]);
    let never = verdict(once, &done(json!("x")));
    assert_eq!(fields(&never), ["blocked"]);
}

#[test]
fn a_typed_output_is_compared_by_value() {
    assert_eq!(verdict("output = 4.0", &done(json!(4))), []);
    assert_eq!(verdict("output = 4", &done(json!(4.0))), []);
    assert_eq!(
        fields(&verdict("output = 4", &done(json!("4")))),
        ["output"]
    );
    let record = json!({ "name": "Ana", "visits": [1, 2.0] });
    assert_eq!(
        verdict(
            "output = { visits = [1.0, 2], name = \"Ana\" }",
            &done(record.clone())
        ),
        []
    );
    for wrong in [
        "output = { visits = [1], name = \"Ana\" }",
        "output = { name = \"Ana\" }",
        "output = { visits = [1, 3], name = \"Ana\" }",
    ] {
        assert_eq!(fields(&verdict(wrong, &done(record.clone()))), ["output"]);
    }
}

#[test]
fn every_mismatch_is_listed() {
    let outcome = Outcome {
        script_errors: vec!["1 reply of L5 was never used".to_owned()],
        blocks: vec![block("a.txt")],
        ..done(json!("x"))
    };
    let mismatches = verdict(
        "status = \"failed\"\noutput = \"y\"\ncalls = []\nskipped = [5, 6]",
        &outcome,
    );
    assert_eq!(
        fields(&mismatches),
        [
            "script", "status", "output", "calls", "blocked", "skipped", "skipped"
        ]
    );
    assert_eq!(mismatches[0].actual, "1 reply of L5 was never used");
}

#[test]
fn a_case_that_never_started_says_so() {
    let outcome = Outcome {
        script_errors: vec!["the kernel refused it".to_owned()],
        ..Outcome::default()
    };
    let mismatches = verdict("", &outcome);
    assert_eq!(fields(&mismatches), ["start"]);
    assert_eq!(mismatches[0].expected, "a case that can start");
}

#[test]
fn a_program_that_did_not_end_only_reports_its_script() {
    let outcome = Outcome {
        script_errors: vec!["L5 asked for a turn".to_owned()],
        ran: vec![5],
        ..Outcome::default()
    };
    assert_eq!(
        fields(&verdict("output = \"y\"\nran = [7]", &outcome)),
        ["script"]
    );
}

#[test]
fn a_step_that_does_not_exist_is_a_mismatch() {
    for (text, field) in [
        ("ran = [99]", "ran"),
        ("skipped = [\"Nothing\"]", "skipped"),
    ] {
        let found = verdict(text, &done(json!("x")));
        assert_eq!(fields(&found), [field]);
        assert!(found[0].actual.contains("the steps are L5"), "{found:?}");
    }
}
