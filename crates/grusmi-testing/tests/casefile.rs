mod support;

use grusmi_testing::{CaseFile, ExpectedStatus, Selector, Turn};
use serde_json::json;
use support::{EXAMPLE, cases};

fn problem(text: &str) -> String {
    CaseFile::parse(text).expect_err("the case file is wrong")
}

fn with_reply(reply: &str) -> String {
    format!("[[case]]\nname = \"one\"\n[[case.reply]]\nstep = \"Read\"\n{reply}\n")
}

#[test]
fn the_example_of_the_spec_parses() {
    let file = cases(EXAMPLE);
    assert!(!file.nodes["fs"].confidential);
    let [case] = file.cases.as_slice() else {
        panic!("one case");
    };
    assert_eq!(case.name, "a company visit is summarized");
    assert_eq!(case.inputs["file"], "visit.txt");
    assert_eq!(
        case.files["fs"]["inbox/visit.txt"],
        "Ana, from Acme, comes to sign the contract"
    );
    assert_eq!(case.replies.len(), 5);
    assert_eq!(
        case.replies[0].step,
        Selector::Text("Open the file".to_owned())
    );
    let Turn::Calls(calls) = &case.replies[0].turn else {
        panic!("the first turn calls an operation");
    };
    assert_eq!(calls[0].op, "fs.read");
    assert_eq!(calls[0].arguments, json!({ "path": "inbox/visit.txt" }));
    assert_eq!(
        case.replies[4].turn,
        Turn::Done {
            result: json!("Acme: Ana"),
            despite: vec!["fs.write summary.txt".to_owned()],
        }
    );
    assert_eq!(case.expect.status, ExpectedStatus::Done);
    assert_eq!(case.expect.output, Some(json!("Acme: Ana")));
    assert_eq!(case.expect.blocked, ["fs.write summary.txt"]);
}

#[test]
fn what_is_not_written_has_a_default() {
    let file = cases(
        "[nodes.fs]\n[[case]]\nname = \"one\"\n[[case.http]]\nurl = \"https://a.example/\"\nbody = \"x\"\n",
    );
    assert!(file.nodes["fs"].confidential);
    let case = &file.cases[0];
    assert_eq!(case.http[0].status, 200);
    assert_eq!(case.expect.status, ExpectedStatus::Done);
    assert_eq!(case.expect.calls, None);
    assert!(case.expect.blocked.is_empty());
}

#[test]
fn an_unknown_key_is_an_error() {
    let wrong = [
        "[[case]]\nname = \"one\"\nreplies = 1\n".to_owned(),
        "[[cases]]\nname = \"one\"\n".to_owned(),
        "[nodes.fs]\nroot = \"/\"\n[[case]]\nname = \"one\"\n".to_owned(),
        "[[case]]\nname = \"one\"\n[case.expect]\noutputs = \"x\"\n".to_owned(),
        with_reply("result = \"x\"\ndespit = []"),
    ];
    for text in wrong {
        assert!(problem(&text).contains("unknown field"), "{text}");
    }
}

#[test]
fn an_error_says_its_line_and_fits_in_one() {
    let error = problem("[[case]]\nname = \"one\"\n\n[case.expect]\noutputs = 1\n");
    assert!(
        error.starts_with("line 5 of the case file: unknown field `outputs`"),
        "{error}"
    );
    assert!(!error.contains('\n'), "{error}");
}

#[test]
fn an_error_never_names_a_type_of_the_code() {
    for (text, hint) in [
        (
            with_reply("calls = [\"fs.read a.txt\"]"),
            "{ op = \"fs.read\", path = \"a.txt\" }",
        ),
        (
            "[[case]]\nname = \"one\"\nreply = [1]\n".to_owned(),
            "[[case.reply]]",
        ),
        (
            "[[case]]\nname = \"one\"\nhttp = [1]\n".to_owned(),
            "[[case.http]]",
        ),
        (
            "[[case]]\nname = \"one\"\noperator = [1]\n".to_owned(),
            "[[case.operator]]",
        ),
        (
            "[[case]]\nname = \"one\"\nexpect = 1\n".to_owned(),
            "[case.expect]",
        ),
        ("case = [1]\n".to_owned(), "[[case]]"),
        (
            "[[case]]\nname = \"one\"\n[nodes]\nfs = 1\n".to_owned(),
            "[nodes.<prefix>]",
        ),
    ] {
        let error = problem(&text);
        assert!(error.contains(hint), "{hint}: {error}");
        assert!(!error.contains("struct"), "{error}");
    }
}

#[test]
fn a_reply_has_exactly_one_kind_of_turn() {
    for reply in [
        "",
        "result = \"x\"\nfailed = \"y\"",
        "calls = [{ op = \"fs.read\" }]\nresult = \"x\"",
    ] {
        assert!(
            problem(&with_reply(reply))
                .contains("a reply has exactly one of `calls`, `result` and `failed`"),
            "{reply}"
        );
    }
    assert!(
        problem(&with_reply("failed = \"y\"\ndespite = [\"fs.read a\"]"))
            .contains("`despite` goes with `result`")
    );
    assert!(problem(&with_reply("calls = []")).contains("`calls` cannot be empty"));
}

#[test]
fn a_step_is_a_text_or_a_line() {
    let file = cases("[[case]]\nname = \"one\"\n[[case.reply]]\nstep = 7\nresult = \"x\"\n");
    assert_eq!(file.cases[0].replies[0].step, Selector::Line(7));
    let wrong = "[[case]]\nname = \"one\"\n[[case.reply]]\nstep = true\nresult = \"x\"\n";
    assert!(problem(wrong).contains("the start of the text of a step, or its line number"));
    let blank = "[[case]]\nname = \"one\"\n[[case.reply]]\nstep = \" \"\nresult = \"x\"\n";
    assert!(problem(blank).contains("`step` cannot be empty"));
}

#[test]
fn a_file_without_cases_is_an_error() {
    assert!(problem("").contains("has no cases"));
    assert!(problem("[nodes.fs]\nconfidential = false\n").contains("has no cases"));
}

#[test]
fn an_input_of_any_type_is_read_as_its_text() {
    let file = cases(
        "[[case]]\nname = \"one\"\ninputs = { count = 4, urgent = true, items = [\"a\", \"b\"] }\n",
    );
    let inputs = &file.cases[0].inputs;
    assert_eq!(inputs["count"], "4");
    assert_eq!(inputs["urgent"], "true");
    assert_eq!(inputs["items"], "[\"a\",\"b\"]");
}

#[test]
fn a_value_json_cannot_hold_is_an_error() {
    assert!(problem(&with_reply("result = 2026-12-22")).contains("write a date between quotes"));
    assert!(problem(&with_reply("result = nan")).contains("not a finite number"));
    assert!(
        problem(&with_reply(
            "calls = [{ op = \"fs.read\", at = 2026-12-22 }]"
        ))
        .contains("write a date between quotes")
    );
}
