use grusmi_testing::{CaseFile, Finding, ProgramReport, test_program};

const LAMP: &str = "Program lamp\n\nTurn on the lamp of \"hall\", into answer\nAgent using house to touch, up to 3 actions, into seen:\n  Watch the hall.\nTell the operator {answer}\nReturn seen\n";

const NODE: &str = r#"
[nodes.house]
confidential = false
[[nodes.house.ops]]
name = "turn_on"
class = "change"
mode = "touch"
phrases = ["Turn on the lamp of {room}"]
[[nodes.house.ops]]
name = "house.watch"
class = "observe"
[[nodes.house.ops]]
name = "burn"
class = "change"
"#;

fn case(rest: &str) -> String {
    format!("[[case]]\nname = \"one\"\n{rest}\n")
}

fn answer(op: &str, rest: &str) -> String {
    format!("[[case.answer]]\nop = \"{op}\"\n{rest}\n")
}

fn calls(op: &str) -> String {
    format!("[[case.reply]]\nstep = \"Watch\"\ncalls = [{{ op = \"{op}\" }}]\n")
}

fn result(rest: &str) -> String {
    format!("[[case.reply]]\nstep = \"Watch\"\nresult = \"lit\"\n{rest}\n")
}

fn test(node: &str, source: &str, rest: &str) -> ProgramReport {
    test_program(source, Some(&format!("{node}{}", case(rest))), None)
}

fn told(report: &ProgramReport) -> String {
    let findings = report.cases.iter().flat_map(|case| &case.findings);
    findings
        .map(|finding| match finding {
            Finding::Problem(problem) => problem.message.clone(),
            Finding::Mismatch(mismatch) => format!("{mismatch:?}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn passed(report: &ProgramReport) {
    assert!(!report.cases.is_empty());
    assert_eq!(told(report), "");
}

#[test]
fn a_line_and_an_agent_get_the_answers_that_the_case_declares() {
    let rest = [
        answer("house.turn_on", "text = \"it is on\""),
        answer("house.watch", "text = \"dark\""),
        answer("house.watch", "error = \"the camera is off\""),
        calls("house.watch"),
        calls("house.watch"),
        result(""),
        "[case.expect]\noutput = \"lit\"\ntold = [\"it is on\"]\ncalls = [\"house.turn_on\", \"house.watch\", \"house.watch\"]".to_owned(),
    ]
    .concat();
    passed(&test(NODE, LAMP, &rest));
}

#[test]
fn an_error_of_a_driver_fails_the_line_that_called_it() {
    let rest = [
        answer("house.turn_on", "error = \"no power\""),
        "[case.expect]\nstatus = \"failed\"\nfailure_contains = \"no power\"".to_owned(),
    ]
    .concat();
    passed(&test(NODE, LAMP, &rest));
}

#[test]
fn an_operation_that_the_agent_does_not_have_is_blocked() {
    let rest = [
        answer("house.turn_on", "text = \"on\""),
        calls("house.burn"),
        result("despite = [\"house.burn\"]"),
        "[case.expect]\nblocked = [\"house.burn\"]".to_owned(),
    ]
    .concat();
    passed(&test(NODE, LAMP, &rest));
}

#[test]
fn a_call_without_an_answer_fails_the_case_and_names_its_line() {
    let rest = [
        answer("house.turn_on", "text = \"on\""),
        calls("house.watch"),
        result(""),
    ]
    .concat();
    let problem = told(&test(NODE, LAMP, &rest));
    assert!(
        problem.contains("called house.watch and the case has no answer left for it")
            && problem.contains("L4 "),
        "{problem}"
    );
}

#[test]
fn an_answer_that_nobody_asked_for_fails_the_case() {
    let rest = [
        answer("house.turn_on", "text = \"on\""),
        answer("house.watch", "text = \"dark\""),
        answer("house.watch", "text = \"dark\""),
        result(""),
    ]
    .concat();
    let problem = told(&test(NODE, LAMP, &rest));
    assert!(
        problem.contains("2 answers of house.watch were never used"),
        "{problem}"
    );
}

#[test]
fn what_a_confidential_node_says_stays_inside() {
    let source = "Program p\n\nTurn on the lamp of \"hall\", into answer\nFetch https://a.com/x, into page\nSend {answer} to a.com\nReturn page\n";
    let node = |confidential: bool| {
        format!(
            "[nodes.house]\nconfidential = {confidential}\n[[nodes.house.ops]]\nname = \"turn_on\"\nclass = \"change\"\nphrases = [\"Turn on the lamp of {{room}}\"]\n[nodes.post]\n[[nodes.post.ops]]\nname = \"send\"\nclass = \"emit\"\nphrases = [\"Send {{content}} to {{to}}\"]\ndestinations = [\"to\"]\n"
        )
    };
    let rest = [
        "[[case.http]]\nurl = \"https://a.com/x\"\nbody = \"ok\"\n".to_owned(),
        answer("house.turn_on", "text = \"on\""),
        answer("post.send", "text = \"sent\""),
    ]
    .concat();
    passed(&test(&node(false), source, &rest));
    let problem = told(&test(&node(true), source, &rest));
    assert!(problem.contains("Share house with a.com"), "{problem}");
}

#[test]
fn an_operation_that_commits_is_allowed_by_its_case() {
    let source = "Program p\n\nPay \"5\" to ana, into receipt\nReturn receipt\n";
    let node = "[nodes.bank]\n[[nodes.bank.ops]]\nname = \"pay\"\nclass = \"commit\"\nphrases = [\"Pay {amount} to {to}\"]\ndestinations = [\"to\"]\n";
    passed(&test(node, source, &answer("bank.pay", "text = \"paid\"")));
}

#[test]
fn a_simulated_node_may_read_and_write_without_being_a_folder() {
    let source = "Program p\n\nRead the news, into news\nReturn news\n";
    let node = "[nodes.press]\n[[nodes.press.ops]]\nname = \"read\"\nclass = \"observe\"\nphrases = [\"Read the news\"]\n";
    passed(&test(
        node,
        source,
        &answer("press.read", "text = \"rain\""),
    ));
}

#[test]
fn a_node_that_is_badly_declared_is_a_wrong_file() {
    let node = |name: &str, op: &str| format!("[nodes.{name}]\n[[nodes.{name}.ops]]\n{op}\n");
    let look = "name = \"look\"\nclass = \"observe\"";
    for (node, wanted) in [
        (
            node("http", look),
            "a node of a case cannot be named `http`",
        ),
        (
            node("files", look),
            "a node of a case cannot be named `files`",
        ),
        (
            node("Home", look),
            "a node of a case cannot be named `Home`",
        ),
        (
            node("house", "name = \"other.look\"\nclass = \"observe\""),
            "`other.look` is not an operation of the node `house`",
        ),
        (
            node("house", "name = \"Look\"\nclass = \"observe\""),
            "`house.Look` is not an operation of the node `house`",
        ),
        (
            node("house", &format!("{look}\n[[nodes.house.ops]]\n{look}")),
            "the operation `house.look` is written twice",
        ),
        (
            node("house", "name = \"send\"\nclass = \"emit\""),
            "must declare its destinations",
        ),
    ] {
        let report = test(&node, LAMP, "");
        assert!(report.wrong_file, "{node}");
        assert!(told(&report).contains(wanted), "{node}\n{}", told(&report));
    }
}

#[test]
fn what_the_case_declares_and_the_program_does_not_use_is_told() {
    let rest = answer("house.fly", "text = \"x\"");
    let unused = format!(
        "{NODE}[nodes.garden]\n[[nodes.garden.ops]]\nname = \"look\"\nclass = \"observe\"\n"
    );
    let problem = told(&test(
        &unused,
        LAMP,
        &format!("{rest}{}", calls("house.fly")),
    ));
    for wanted in [
        "the program uses no node `garden`",
        "no [[nodes.<name>.ops]] declares `house.fly`, so it needs no answer",
        "the node `house` of the case has no operation `house.fly`",
    ] {
        assert!(problem.contains(wanted), "{wanted}\n{problem}");
    }
}

#[test]
fn an_answer_is_a_text_or_an_error() {
    for rest in ["", "text = \"x\"\nerror = \"y\""] {
        let problem = CaseFile::parse(&case(&answer("house.watch", rest))).unwrap_err();
        assert!(
            problem.contains("an answer has exactly one of `text` and `error`"),
            "{problem}"
        );
    }
    let problem = CaseFile::parse(&format!(
        "[[nodes.house.ops]]\nname = \"look\"\n{}",
        case("")
    ))
    .unwrap_err();
    assert!(problem.contains("missing field `class`"), "{problem}");
}
