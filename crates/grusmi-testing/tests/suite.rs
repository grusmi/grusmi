mod support;

use grusmi_testing::{Finding, ProgramReport, test_program_with};
use grusmi_testkit::compile_granting;
use support::{EXAMPLE, VISIT};

fn report(source: &str, text: &str) -> ProgramReport {
    test_program_with(compile_granting, source, Some(text), None)
}

fn message(finding: &Finding) -> &str {
    match finding {
        Finding::Problem(problem) => &problem.message,
        Finding::Mismatch(mismatch) => &mismatch.field,
    }
}

fn two_cases() -> String {
    let second = EXAMPLE
        .split_once("[[case]]")
        .unwrap()
        .1
        .replace("a company visit is summarized", "another visit")
        .replace("output = \"Acme: Ana\"", "output = \"Luis\"");
    format!("{EXAMPLE}\n[[case]]{second}")
}

#[test]
fn every_case_has_its_report() {
    let report = report(VISIT, &two_cases());
    assert!(!report.wrong_file);
    let [first, second] = report.cases.as_slice() else {
        panic!("two cases");
    };
    assert_eq!(first.case.as_deref(), Some("a company visit is summarized"));
    assert!(first.passed());
    assert!(!second.passed());
    assert_eq!(message(&second.findings[0]), "output");
    assert_eq!(second.ran.len(), 3);
    assert_eq!(second.blocks[0].line, 7);
}

#[test]
fn a_filter_keeps_the_cases_with_its_text() {
    let report = test_program_with(compile_granting, VISIT, Some(&two_cases()), Some("company"));
    assert_eq!(report.cases.len(), 1);
    assert!(report.cases[0].passed());
    let none = test_program_with(compile_granting, VISIT, Some(&two_cases()), Some("nobody"));
    assert_eq!(none.cases, []);
}

#[test]
fn a_program_without_cases_is_only_checked() {
    let report = test_program_with(compile_granting, VISIT, None, None);
    assert_eq!(report.cases, []);
    assert!(!report.wrong_file);
}

#[test]
fn a_program_that_does_not_compile_runs_no_case() {
    let report = report("Program visit\nCan\n", EXAMPLE);
    assert!(!report.wrong_file);
    assert_eq!(report.cases.len(), 1);
    assert_eq!(report.cases[0].case, None);
    let Finding::Problem(problem) = &report.cases[0].findings[0] else {
        panic!("a static problem");
    };
    assert_eq!(problem.line, Some(2));
}

#[test]
fn a_wrong_case_does_not_stop_the_others() {
    let text = two_cases().replacen("step = \"Decide what visits\"", "step = \"Send\"", 1);
    let report = report(VISIT, &text);
    assert!(report.wrong_file);
    assert_eq!(report.cases.len(), 2);
    assert!(message(&report.cases[0].findings[0]).contains("no step starts with"));
    assert_eq!(message(&report.cases[1].findings[0]), "output");
}

#[test]
fn a_file_that_does_not_parse_is_wrong() {
    let report = report(VISIT, "[[case]]\nnam = \"x\"\n");
    assert!(report.wrong_file);
    assert_eq!(report.cases.len(), 1);
    assert!(message(&report.cases[0].findings[0]).contains("unknown field"));
}

#[test]
fn a_case_answers_the_questions_of_its_program() {
    let source = "Program ask\nCan sys_request_human\n\nConsult whether to go on, into answer\nReturn answer\n";
    let text = r#"[[case]]
name = "the operator says yes"
[[case.operator]]
reply = "yes"
[[case.reply]]
step = "Consult"
calls = [{ op = "sys_request_human", question = "Go on?" }]
[[case.reply]]
step = "Consult"
result = "yes"
[case.expect]
output = "yes"
"#;
    let asked = report(source, text);
    assert!(asked.cases[0].passed(), "{asked:?}");
    let silent = report(&source.replace("Can sys_request_human\n", ""), text);
    assert!(silent.wrong_file, "{silent:?}");
}

#[test]
fn the_repairs_of_a_step_can_be_exhausted_on_purpose() {
    let reply = |step: &str, result: &str| {
        format!("[[case.reply]]\nstep = \"{step}\"\nresult = \"{result}\"\n")
    };
    let text = format!(
        "[[case]]\nname = \"nobody decides\"\ninputs = {{ file = \"a\" }}\n{}{}{}{}[case.expect]\nstatus = \"failed\"\nfailure_contains = \"company\"\n",
        reply("Open", "Ana"),
        reply("Decide", "robot"),
        reply("Decide", "alien"),
        reply("Decide", "ghost"),
    );
    let report = report(VISIT, &text);
    assert!(!report.wrong_file, "{report:?}");
    assert!(report.cases[0].passed(), "{report:?}");
}

const COPY: &str = "Program copy
Input file (public): name of the note to copy, as a file name

Read inbox/{file}, into note
Save {note} to copies/{file}
Return note
";

fn copied(note: &str) -> String {
    format!(
        "[[case]]\nname = \"a note is copied\"\ninputs = {{ file = \"a.txt\" }}\n\n{note}\n[case.expect]\nstatus = \"done\"\noutput = \"hello\"\ncalls = [\"fs.read inbox/a.txt\", \"fs.write copies/a.txt\"]\n\n[case.expect.files.fs]\n\"copies/a.txt\" = \"hello\"\n"
    )
}

#[test]
fn a_program_of_actions_needs_no_replies() {
    let there = copied("[case.files.fs]\n\"inbox/a.txt\" = \"hello\"\n");
    let report = report(COPY, &there);
    assert_eq!(report.cases[0].findings, []);
    assert_eq!(report.cases[0].ran.len(), 2);
}

#[test]
fn an_action_that_fails_ends_the_case() {
    let report = report(COPY, &copied(""));
    let fields: Vec<&str> = report.cases[0].findings.iter().map(message).collect();
    assert!(fields.contains(&"status"), "{fields:?}");
}

const NOTICE: &str = "Program notice
Input who: a person

Ask the operator \"Is it urgent?\", as yes or no, into urgent
If urgent is yes:
  Tell the operator {who}
Tell the operator \"done\"
Return who
";

fn notice(expect: &str) -> String {
    format!(
        "[[case]]\nname = \"a visit\"\ninputs = {{ who = \"Ana\" }}\n[[case.operator]]\nreply = \"yes\"\n[case.expect]\n{expect}\n"
    )
}

#[test]
fn a_case_says_what_the_operator_is_told() {
    let right = report(NOTICE, &notice("told = [\"Ana\", \"done\"]"));
    assert_eq!(right.cases[0].findings, []);
    let unsaid = report(NOTICE, &notice("output = \"Ana\""));
    assert_eq!(unsaid.cases[0].findings, []);
    for wrong in ["[]", "[\"done\", \"Ana\"]", "[\"Ana\"]"] {
        let report = report(NOTICE, &notice(&format!("told = {wrong}")));
        let [Finding::Mismatch(mismatch)] = report.cases[0].findings.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!(mismatch.field, "told");
        assert_eq!(mismatch.actual, "[\"Ana\",\"done\"]");
    }
}
