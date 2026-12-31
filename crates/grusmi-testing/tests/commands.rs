use grusmi_testing::{Finding, ProgramReport, test_program};

const WATCH: &str = "Program watch\n\nFetch https://shop.example.com/daily, into data\nRun compare on {data}, into changes\nRun tests on {changes}, into check\nIf check passed is yes:\n  Return changes\nReturn \"unusable\"\n";

const HEAD: &str = r#"
[commands.compare]
confidential = false

[commands.tests]
result = "check"

[[case]]
name = "one"

[[case.http]]
url = "https://shop.example.com/daily"
body = "day,orders"
"#;

fn answer(name: &str, rest: &str) -> String {
    format!("\n[[case.command]]\nname = \"{name}\"\n{rest}\n")
}

fn tested(cases: &str) -> ProgramReport {
    test_program(WATCH, Some(cases), None)
}

fn findings(cases: &str) -> Vec<String> {
    let mut found = Vec::new();
    for case in tested(cases).cases {
        for finding in case.findings {
            found.push(match finding {
                Finding::Problem(problem) => problem.message,
                Finding::Mismatch(mismatch) => format!("{}: {}", mismatch.field, mismatch.actual),
            });
        }
    }
    found
}

fn case(answers: &str, expected: &str) -> String {
    format!("{HEAD}{answers}\n[case.expect]\n{expected}\n")
}

#[test]
fn a_case_says_what_each_command_answers() {
    let answers = format!(
        "{}{}",
        answer("compare", "output = \"orders fell\""),
        answer("tests", "")
    );
    let expected = "output = \"orders fell\"\ncalls = [\"http.get shop.example.com\", \"run.compare\", \"run.tests\"]";
    assert_eq!(findings(&case(&answers, expected)), Vec::<String>::new());
}

#[test]
fn a_check_that_does_not_pass_takes_the_other_way() {
    let answers = format!(
        "{}{}",
        answer("compare", "output = \"x\""),
        answer("tests", "code = 1\nerrors = \"bad\"")
    );
    let cases = case(&answers, "output = \"unusable\"");
    assert_eq!(findings(&cases), Vec::<String>::new());
}

#[test]
fn a_command_that_fails_fails_the_line_like_in_the_daemon() {
    let answers = answer("compare", "code = 2\nerrors = \"no column\"");
    let cases = case(
        &answers,
        "status = \"failed\"\nfailure_contains = \"`compare` ended with code 2: no column\"\nskipped = [\"Run tests\"]",
    );
    assert_eq!(findings(&cases), Vec::<String>::new());
}

#[test]
fn a_missing_answer_fails_the_line_and_a_spare_one_the_case() {
    let missing = case(
        "",
        "status = \"failed\"\nfailure_contains = \"the case has no answer left for `compare`\"",
    );
    assert_eq!(findings(&missing), Vec::<String>::new());
    let spare = format!(
        "{}{}{}",
        answer("compare", "output = \"x\""),
        answer("compare", "output = \"y\""),
        answer("tests", "")
    );
    let found = findings(&case(&spare, ""));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("1 answer of the command `compare` was never used"),
        "{found:?}"
    );
}

#[test]
fn a_wrong_section_of_commands_is_a_problem_of_the_file() {
    let phrased = HEAD.replace(
        "[commands.compare]\n",
        "[commands.compare]\nphrase = \"Compare {data}\"\n",
    );
    let report = tested(&phrased);
    assert!(report.wrong_file);
    assert_eq!(
        findings(&phrased),
        ["command `compare`: the phrase `Compare {data}` must start with `Run compare`"]
    );
    let unknown = case(&answer("other", ""), "");
    assert_eq!(
        findings(&unknown),
        ["the program never runs the command `other`"]
    );
}

#[test]
fn a_phrase_of_the_operator_is_the_one_of_the_case() {
    let source = "Program rain\nInput city: one of lima, quito\n\nRun forecast for {city}, as an integer from 0 to 100, into rain\nReturn rain\n";
    let cases = "[commands.forecast]\nphrase = \"Run forecast for {city}\"\n[[case]]\nname = \"it rains\"\ninputs = { city = \"lima\" }\n[[case.command]]\nname = \"forecast\"\noutput = \"70\"\n[case.expect]\noutput = 70\n";
    let report = test_program(source, Some(cases), None);
    assert_eq!(report.cases.len(), 1);
    assert!(report.cases[0].passed(), "{report:?}");
}
