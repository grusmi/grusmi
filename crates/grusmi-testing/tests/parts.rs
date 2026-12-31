use grusmi_lang::Parts;
use grusmi_testing::{Finding, ProgramReport, test_folder, test_part};

const CUSTOMERS: &str = "Program customers\nInput file (public): a file name\nShare inbox/ with ana@example.com\nAllow ana/brief to mail.send to ana@example.com, up to 1 message\n\nRead inbox/{file}, into message\nClassify {message}, using ./classify, into kind\nBrief ana about {message}, using ana/brief\nReturn kind\n";
const CLASSIFY: &str = "To classify {message}\nInput message: a message from a customer\n\nDecide what {message} is: order, question or complaint, into kind\nReturn kind\n";
const BRIEF: &str = "To brief ana about {message}\nInput message: a text\n\nSummarize {message}, into summary\nSend {summary} to ana@example.com\n";
const MAIL: &str = "[[nodes.mail.ops]]\nname = \"send\"\nclass = \"emit\"\nexports = true\ndestinations = [\"to\"]\nphrases = [\"Send {content} to {to}\"]\n";

fn parts() -> Parts {
    [("classify", CLASSIFY), ("ana/brief", BRIEF)]
        .map(|(name, text)| (name.to_owned(), text.to_owned()))
        .into()
}

fn told(report: &ProgramReport) -> Vec<String> {
    let findings = report.cases.iter().flat_map(|case| &case.findings);
    findings
        .map(|finding| match finding {
            Finding::Problem(problem) => {
                format!("{:?}:{:?}: {}", problem.file, problem.line, problem.message)
            }
            Finding::Mismatch(mismatch) => format!(
                "{}: {} but {}",
                mismatch.field, mismatch.expected, mismatch.actual
            ),
        })
        .collect()
}

fn cases(rest: &str) -> String {
    format!(
        "{MAIL}\n[[case]]\nname = \"a message\"\ninputs = {{ file = \"a.txt\" }}\n[case.files.fs]\n\"inbox/a.txt\" = \"wet flour\"\n{rest}"
    )
}

#[test]
fn a_program_with_parts_runs_its_cases() {
    let cases = cases(
        "[[case.reply]]\nstep = \"Decide what\"\nresult = \"complaint\"\n[[case.reply]]\nstep = \"Summarize\"\nresult = \"flour\"\n[[case.answer]]\nop = \"mail.send\"\ntext = \"sent\"\n[case.expect]\noutput = \"complaint\"\ncalls = [\"fs.read inbox/a.txt\", \"mail.send\"]\n",
    );
    let report = test_folder(CUSTOMERS, &parts(), Some(&cases), None);
    assert_eq!(told(&report), Vec::<String>::new());
    let ran: Vec<String> = report.cases[0]
        .ran
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        ran,
        [
            "customers:6 \"Read inbox/{file}\"",
            "classify:4 \"what {message} is\"",
            "ana/brief:4 \"Summarize {message}\"",
            "ana/brief:5 \"Send {summary} to ana@example.com\"",
        ]
        .map(|step| step.replace("\"what", "\"Decide what"))
    );
}

#[test]
fn a_failure_inside_a_part_says_its_file() {
    let cases = cases(
        "[[case.reply]]\nstep = \"Decide what\"\nfailed = \"it is empty\"\n[case.expect]\nstatus = \"failed\"\nfailure_contains = \"classify:4: it is empty\"\n",
    );
    let report = test_folder(CUSTOMERS, &parts(), Some(&cases), None);
    assert_eq!(told(&report), Vec::<String>::new());
}

#[test]
fn a_part_that_does_not_compile_says_its_file() {
    let mut parts = parts();
    parts.insert(
        "classify".to_owned(),
        CLASSIFY.replace("Return kind", "Return kinds"),
    );
    let report = test_folder(CUSTOMERS, &parts, None, None);
    assert_eq!(
        told(&report),
        ["Some(\"classify\"):Some(5): Return uses \"kinds\", which is not defined here"]
    );
}

#[test]
fn a_part_used_twice_is_told_apart_by_its_number() {
    let source = "Program p\nInput a: a text\nInput b: a text\n\nClassify {a}, using ./classify, into one\nClassify {b}, using ./classify, into two\nJoin {one} and {two}, into both\nReturn both\n";
    let cases = "[[case]]\nname = \"twice\"\ninputs = { a = \"x\", b = \"y\" }\n[[case.reply]]\nstep = 12\nresult = \"order\"\n[[case.reply]]\nstep = 17\nresult = \"question\"\n[[case.reply]]\nstep = \"Join\"\nresult = \"done\"\n[case.expect]\noutput = \"done\"\n";
    let report = test_folder(source, &parts(), Some(cases), None);
    assert_eq!(told(&report), Vec::<String>::new());
    let vague = cases.replace("step = 12", "step = \"Decide\"");
    let report = test_folder(source, &parts(), Some(&vague), None);
    let told = told(&report).join("\n");
    assert!(
        told.contains(
            "L12 classify:4 \"Decide what {a} is\", L17 classify:4 \"Decide what {b} is\""
        ),
        "{told}"
    );
}

#[test]
fn a_part_has_cases_of_its_own() {
    let cases = "[[case]]\nname = \"a complaint\"\ninputs = { message = \"wet flour\" }\n[[case.reply]]\nstep = \"Decide what\"\nresult = \"complaint\"\n[case.expect]\noutput = \"complaint\"\n";
    let report = test_part("classify", CLASSIFY, Some(cases), None);
    assert_eq!(told(&report), Vec::<String>::new());
    assert_eq!(
        report.cases[0].ran[0].to_string(),
        "L4 \"Decide what {message} is\""
    );
    let wrong = cases.replace("output = \"complaint\"", "output = \"order\"");
    assert_eq!(
        told(&test_part("classify", CLASSIFY, Some(&wrong), None)),
        ["output: \"order\" but \"complaint\""]
    );
}

#[test]
fn a_part_that_sends_is_tested_without_the_shares_of_its_program() {
    let cases = format!(
        "{MAIL}\n[[case]]\nname = \"a brief\"\ninputs = {{ message = \"wet flour\" }}\n[[case.reply]]\nstep = \"Summarize\"\nresult = \"flour\"\n[[case.answer]]\nop = \"mail.send\"\ntext = \"sent\"\n[case.expect]\ncalls = [\"mail.send\"]\n"
    );
    let report = test_part("ana/brief", BRIEF, Some(&cases), None);
    assert_eq!(told(&report), Vec::<String>::new());
}
