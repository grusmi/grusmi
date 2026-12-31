mod support;

use grusmi_abi::{Executable, Step};
use support::compile;

fn reads(exe: &Executable, index: usize) -> Vec<String> {
    match &exe.body[index] {
        Step::Instruct { reads, .. } | Step::Decide { reads, .. } => reads.clone(),
        other => panic!("not a step that reads: {other:?}"),
    }
}

fn refused(source: &str) -> String {
    compile(source).unwrap_err().to_string()
}

#[test]
fn a_brace_with_a_variable_name_is_a_read_and_the_text_keeps_its_braces() {
    let exe = compile(
        "Program p\nInput topic: a topic\n\nWrite about {topic}, into essay\nReturn essay\n",
    )
    .unwrap();
    assert_eq!(reads(&exe, 0), ["topic"]);
    let Step::Instruct { text, .. } = &exe.body[0] else {
        panic!("not an instruction");
    };
    assert_eq!(text, "Write about {topic}");
}

#[test]
fn reads_follow_the_order_of_appearance_without_repeats() {
    let exe = compile(
        "Program p\nInput a: first\nInput b: second\n\nCompare {b} with {a} and {b} again, into verdict\nReturn verdict\n",
    )
    .unwrap();
    assert_eq!(reads(&exe, 0), ["b", "a"]);
}

#[test]
fn a_decide_reads_the_variables_of_its_question() {
    let exe = compile(
        "Program p\nInput report: a report\n\nDecide whether {report} is urgent: urgent or calm, into tone\nReturn tone\n",
    )
    .unwrap();
    assert_eq!(reads(&exe, 0), ["report"]);
    let Step::Decide { question, .. } = &exe.body[0] else {
        panic!("not a decide");
    };
    assert_eq!(question, "whether {report} is urgent");
}

#[test]
fn a_variable_written_without_braces_is_not_a_read() {
    let source =
        "Program p\nInput who: a person\n\nGreet whoever is around about who\nReturn who\n";
    let exe = compile(source).unwrap();
    assert!(reads(&exe, 0).is_empty());
}

#[test]
fn other_braces_stay_as_text() {
    let exe = compile(
        "Program p\n\nAnswer with {\"a\": 1}, {Upper}, {two words} and {}, into text\nReturn text\n",
    )
    .unwrap();
    assert!(reads(&exe, 0).is_empty());
    let Step::Instruct { text, .. } = &exe.body[0] else {
        panic!("not an instruction");
    };
    assert_eq!(text, "Answer with {\"a\": 1}, {Upper}, {two words} and {}");
}

#[test]
fn a_variable_made_by_an_earlier_line_can_be_read() {
    let exe = compile(
        "Program p\n\nWrite a draft, into draft\nImprove {draft}, into final\nReturn final\n",
    )
    .unwrap();
    assert!(reads(&exe, 0).is_empty());
    assert_eq!(reads(&exe, 1), ["draft"]);
}

#[test]
fn a_reference_that_does_not_exist_at_that_point_is_refused() {
    for (source, line) in [
        (
            "Program p\n\nWrite about {ghost}, into essay\nReturn essay\n",
            3,
        ),
        (
            "Program p\n\nImprove {draft}, into final\nWrite a draft, into draft\nReturn final\n",
            3,
        ),
        (
            "Program p\n\nDecide whether {ghost} is urgent: urgent or calm, into tone\nReturn tone\n",
            3,
        ),
    ] {
        let message = refused(source);
        assert!(
            message.starts_with(&format!("line {line}: "))
                && message.ends_with("is not defined here"),
            "{message}"
        );
    }
    assert_eq!(
        refused("Program p\n\nWrite about {ghost}, into essay\nReturn essay\n"),
        "line 3: ghost is not defined here"
    );
}

#[test]
fn a_variable_of_another_branch_does_not_exist_outside_it() {
    let source = "Program p\nInput t: a ticket\n\nDecide what {t} is: bug or question, into kind\nIf kind is bug:\n  Describe the bug in {t}, into detail\nOtherwise:\n  Describe the question in {t}, into other\nSummarize {detail}, into summary\nReturn summary\n";
    assert_eq!(refused(source), "line 9: detail is not defined here");
}

#[test]
fn a_branch_can_read_a_variable_of_the_outside() {
    let source = "Program p\nInput t: a ticket\n\nDecide what {t} is: bug or question, into kind\nIf kind is bug:\n  Describe the bug in {t}, into detail\n  Return detail\nReturn \"no bug\"\n";
    let exe = compile(source).unwrap();
    let Step::If { then, .. } = &exe.body[1] else {
        panic!("not an if");
    };
    let Step::Instruct { reads, .. } = &then[0] else {
        panic!("not an instruction");
    };
    assert_eq!(reads, &["t"]);
}

#[test]
fn a_parallel_branch_cannot_read_what_a_sibling_writes() {
    let source = "Program p\nInput t: a ticket\n\nIn parallel:\n  Open the logs about {t}, into logs\n  Compare {logs} with the code, into diagnosis\nReturn diagnosis\n";
    assert_eq!(refused(source), "line 6: logs is not defined here");
}

#[test]
fn a_parallel_branch_can_read_what_was_made_before_the_block() {
    let source = "Program p\nInput t: a ticket\n\nWrite a plan for {t}, into plan\nIn parallel:\n  Review {plan} for logs, into logs\n  Review {plan} for code, into code\nCompare {logs} and {code}, into diagnosis\nReturn diagnosis\n";
    let exe = compile(source).unwrap();
    let Step::Parallel { branches, .. } = &exe.body[1] else {
        panic!("not a parallel block");
    };
    assert_eq!(branches.len(), 2);
    assert_eq!(reads(&exe, 2), ["logs", "code"]);
}

#[test]
fn an_input_that_no_line_uses_is_refused_on_the_line_that_declares_it() {
    let source = "Program p\nInput topic: a topic\nInput note: a note\n\nWrite about {topic}, into essay\nReturn essay\n";
    assert_eq!(
        refused(source),
        "line 3: note is never used; to use it in an instruction write {note} between braces"
    );
}

#[test]
fn an_into_that_no_line_uses_is_refused_on_the_line_that_declares_it() {
    let source =
        "Program p\n\nWrite a draft, into draft\nWrite a title, into title\nReturn title\n";
    assert_eq!(
        refused(source),
        "line 3: draft is never used; to use it in an instruction write {draft} between braces"
    );
}

#[test]
fn a_typed_into_that_no_line_uses_is_refused_too() {
    let source = "Program p\n\nCount the words, as an integer, into count\nReturn \"done\"\n";
    assert_eq!(
        refused(source),
        "line 3: count is never used; to use it in an instruction write {count} between braces"
    );
}

#[test]
fn a_decide_that_nobody_reads_is_refused() {
    let source = "Program p\n\nDecide which is better: red or blue, into pick\nReturn \"done\"\n";
    assert_eq!(
        refused(source),
        "line 3: pick is never used; to use it in an instruction write {pick} between braces"
    );
}

#[test]
fn a_reference_a_condition_and_a_return_each_count_as_a_use() {
    for source in [
        "Program p\n\nWrite a draft, into draft\nImprove {draft}, into final\nReturn final\n",
        "Program p\n\nDecide which is better: red or blue, into pick\nIf pick is red:\n  Return \"red\"\nReturn \"blue\"\n",
        "Program p\nInput topic: a topic\n\nReturn topic\n",
    ] {
        assert!(compile(source).is_ok(), "{source}");
    }
}

#[test]
fn a_use_inside_a_branch_counts_for_a_variable_of_the_outside() {
    let source = "Program p\nInput t: a ticket\nInput extra: more detail\n\nDecide what {t} is: bug or question, into kind\nIf kind is bug:\n  Describe the bug using {extra}, into detail\n  Return detail\nReturn \"no bug\"\n";
    assert!(compile(source).is_ok());
}

#[test]
fn a_name_that_is_written_again_counts_as_used_when_one_of_its_lines_reads_it() {
    let source = "Program p\n\nWrite a draft, into draft\nWrite a better draft, into draft\nImprove {draft}, into final\nReturn final\n";
    assert!(compile(source).is_ok());
}

#[test]
fn the_first_unused_declaration_in_the_file_is_the_one_reported() {
    let source = "Program p\nInput a: first\nInput b: second\n\nWrite one, into x\nWrite two, into y\nReturn \"done\"\n";
    assert_eq!(
        refused(source),
        "line 2: a is never used; to use it in an instruction write {a} between braces"
    );
}
