mod support;

use grusmi_testing::{CaseFile, Origin, Problem, steps};
use support::{EXAMPLE, VISIT, cases, check, program};

const TWICE: &str = "Program twice
Can fs.read

Look at the notes
Look at the notes, into second
Return second
";

const NESTED: &str = "Program nested
Input amount: how much, as number

Decide whether {amount} is high: yes or no, into high
If high is yes:
  In parallel:
    Narrate one person
    Narrate another person
Otherwise:
  Say nothing
Return \"done\"
";

fn problems(source: &str, text: &str) -> Vec<Problem> {
    check(source, Some(&cases(text)))
}

fn messages(source: &str, text: &str) -> String {
    problems(source, text)
        .into_iter()
        .map(|problem| problem.message)
        .collect::<Vec<_>>()
        .join("\n")
}

fn case(rest: &str) -> String {
    format!("[[case]]\nname = \"one\"\n{rest}\n")
}

fn visit(rest: &str) -> String {
    case(&format!("inputs = {{ file = \"visit.txt\" }}\n{rest}"))
}

#[test]
fn the_example_of_the_spec_is_coherent() {
    assert_eq!(problems(VISIT, EXAMPLE), []);
    assert_eq!(check(VISIT, None), []);
}

#[test]
fn a_program_that_does_not_compile_reports_its_line() {
    let problem = &check("Program visit\nCan\n", None)[0];
    assert_eq!(problem.line, Some(2));
    assert_eq!(problem.case, None);
}

#[test]
fn every_nested_step_is_listed() {
    let steps = steps(&program(NESTED));
    let texts: Vec<(u32, &str)> = steps
        .iter()
        .map(|step| (step.line, step.text.as_str()))
        .collect();
    assert_eq!(
        texts,
        [
            (4, "Decide whether {amount} is high"),
            (7, "Narrate one person"),
            (8, "Narrate another person"),
            (10, "Say nothing"),
        ]
    );
}

#[test]
fn a_step_that_matches_nothing_lists_the_steps() {
    let text = visit("[[case.reply]]\nstep = \"Send\"\nresult = \"x\"");
    let problem = &problems(VISIT, &text)[0];
    assert_eq!(problem.case.as_deref(), Some("one"));
    assert!(problem.message.contains("no step starts with \"Send\""));
    for step in ["L5 \"Open the file", "L6 \"Decide what", "L7 \"Write a"] {
        assert!(problem.message.contains(step), "{}", problem.message);
    }
}

#[test]
fn a_line_that_is_not_a_step_lists_the_steps() {
    let text = visit("[case.expect]\nran = [8]");
    let message = messages(VISIT, &text);
    assert!(message.contains("line 8 is not a step"), "{message}");
    assert!(message.contains("L5 \"Open the file"), "{message}");
}

#[test]
fn an_ambiguous_step_lists_its_matches() {
    let text = case("[[case.reply]]\nstep = \"Look\"\nresult = \"x\"");
    let message = messages(TWICE, &text);
    assert!(message.contains("\"Look\" matches"), "{message}");
    assert!(message.contains("L4"), "{message}");
    assert!(message.contains("L5"), "{message}");
    assert!(message.contains("line number"), "{message}");
}

#[test]
fn a_line_selects_one_of_two_equal_steps() {
    let text =
        case("[[case.reply]]\nstep = 4\nresult = \"x\"\n[[case.reply]]\nstep = 5\nresult = \"y\"");
    assert_eq!(problems(TWICE, &text), []);
}

#[test]
fn an_input_is_read_with_its_type() {
    let message = messages(NESTED, &case("inputs = { amount = \"a lot\" }"));
    assert!(message.contains("input `amount`"), "{message}");
    let message = messages(NESTED, &case(""));
    assert!(message.contains("missing input `amount`"), "{message}");
    assert_eq!(problems(NESTED, &case("inputs = { amount = 4 }")), []);
    let message = messages(
        NESTED,
        &case("inputs = { amount = 4 }\nconfidential = [\"amuont\"]"),
    );
    assert!(message.contains("`amuont` is not an input"), "{message}");
}

#[test]
fn an_unknown_operation_is_reported() {
    let message = check(
        "Program x\nCan jira.comment\n\nComment it, into note\nReturn note\n",
        None,
    );
    assert!(message[0].message.contains("`jira.comment`"));
    for (op, reason) in [
        ("fs.remove", "`fs.remove`"),
        ("docs.read", "the program uses no file node `docs`"),
        ("sys_clone", "`sys_clone`"),
        ("sys_exit", "`result` or `failed`"),
        ("sys_admin.notify", "is not an operation of a case"),
        ("sys_docs.read", "is not an operation of a case"),
    ] {
        let text = visit(&format!(
            "[[case.reply]]\nstep = \"Open\"\ncalls = [{{ op = \"{op}\" }}]"
        ));
        let message = messages(VISIT, &text);
        assert!(message.contains(reason), "{op}: {message}");
    }
    let undeclared = visit(
        "[[case.reply]]\nstep = \"Open\"\ncalls = [{ op = \"fs.list\" }, { op = \"http.get\", url = \"https://a.example\" }]",
    );
    assert_eq!(problems(VISIT, &undeclared), []);
}

#[test]
fn a_call_brings_the_one_that_closes_it() {
    for (declared, call, coherent) in [
        ("sys_clone", "sys_wait", true),
        ("sys_acquire", "sys_release", true),
        ("sys_acquire on deploy", "sys_release", true),
        ("sys_wait", "sys_clone", false),
        ("sys_clone", "sys_release", false),
        ("sys_pipe", "sys_close", false),
    ] {
        let source = format!("Program x\nCan {declared}\n\nDo it, into done\nReturn done\n");
        let text = case(&format!(
            "[[case.reply]]\nstep = \"Do it\"\ncalls = [{{ op = \"{call}\" }}]"
        ));
        let expected = if coherent {
            String::new()
        } else {
            format!("the program does not declare `{call}`")
        };
        assert_eq!(messages(&source, &text), expected, "{declared}: {call}");
    }
}

#[test]
fn a_result_of_another_type_is_reported() {
    let text = visit("[[case.reply]]\nstep = \"Decide\"\nresult = \"robot\"");
    let message = messages(VISIT, &text);
    assert!(message.contains("L6"), "{message}");
    assert!(message.contains("company"), "{message}");
}

#[test]
fn an_ill_typed_result_followed_by_another_is_a_repair_test() {
    let text = visit(
        "[[case.reply]]\nstep = \"Decide\"\nresult = \"robot\"\n[[case.reply]]\nstep = \"Decide\"\nresult = \"person\"",
    );
    assert_eq!(problems(VISIT, &text), []);
}

#[test]
fn a_program_with_a_false_system_call_does_not_compile() {
    for op in ["sys_admin.notify", "sys_docs.read"] {
        let source = format!("Program x\nCan {op}\n\nDo it, into note\nReturn note\n");
        let problem = &check(&source, None)[0];
        assert_eq!(problem.line, Some(2), "{op}");
        assert!(problem.message.contains(op), "{}", problem.message);
    }
}

#[test]
fn a_case_that_expects_a_failure_may_exhaust_the_repairs() {
    let robots = |count| "[[case.reply]]\nstep = \"Decide\"\nresult = \"robot\"\n".repeat(count);
    let failed = "[case.expect]\nstatus = \"failed\"";
    let text = visit(&format!("{}{failed}", robots(3)));
    assert_eq!(problems(VISIT, &text), []);
    let short = messages(VISIT, &visit(&format!("{}{failed}", robots(2))));
    assert!(short.contains("company"), "{short}");
    let done = messages(VISIT, &visit(&robots(3)));
    assert!(done.contains("company"), "{done}");
    let interrupted = format!(
        "{}[[case.reply]]\nstep = \"Decide\"\ncalls = [{{ op = \"fs.list\" }}]\n{}{failed}",
        robots(2),
        robots(1)
    );
    assert_eq!(problems(VISIT, &visit(&interrupted)), []);
}

#[test]
fn a_file_path_cannot_leave_its_node() {
    for path in ["../secret", "/etc/passwd", "a/../../b", "", "a//b", "./a"] {
        let text = visit(&format!("[case.files.fs]\n\"{path}\" = \"x\""));
        let message = messages(VISIT, &text);
        assert!(message.contains("relative path"), "{path}: {message}");
        let text = visit(&format!("[case.expect.files.fs]\n\"{path}\" = \"x\""));
        assert!(messages(VISIT, &text).contains("relative path"), "{path}");
    }
}

#[test]
fn two_files_cannot_need_the_same_name() {
    let text = visit("[case.files.fs]\n\"a\" = \"x\"\n\"a.b\" = \"x\"\n\"a/b/c\" = \"y\"");
    assert_eq!(
        messages(VISIT, &text),
        "\"a\" cannot be a file and the folder of \"a/b/c\""
    );
    let text = visit("[case.files.fs]\n\"a\\u0000b\" = \"x\"");
    assert!(messages(VISIT, &text).contains("relative path"));
}

#[test]
fn a_node_the_program_does_not_use_is_reported() {
    let sections = [
        format!("[nodes.docs]\nconfidential = false\n{}", visit("")),
        visit("[case.files.docs]\n\"a.txt\" = \"x\""),
        visit("[case.expect.files.docs]\n\"a.txt\" = \"x\""),
    ];
    for text in sections {
        let message = messages(VISIT, &text);
        assert!(
            message.contains("the program uses no file node `docs`"),
            "{message}"
        );
    }
}

#[test]
fn two_cases_cannot_share_a_name() {
    let text = format!("{}{}", visit(""), visit(""));
    assert!(messages(VISIT, &text).contains("two cases are named \"one\""));
}

#[test]
fn an_http_answer_needs_its_own_url() {
    let answer = |url: &str| format!("[[case.http]]\nurl = \"{url}\"\nbody = \"\"\n");
    for url in ["not a url", "ftp://a.example/", "file:///etc/passwd"] {
        let message = messages(VISIT, &visit(&answer(url)));
        assert!(message.contains("http or https"), "{url}: {message}");
    }
    let twice = answer("https://a.example") + &answer("https://A.example/");
    assert!(messages(VISIT, &visit(&twice)).contains("two answers"));
    let status = visit("[[case.http]]\nurl = \"https://a.example\"\nbody = \"\"\nstatus = 42");
    assert!(messages(VISIT, &status).contains("status"));
}

#[test]
fn an_operator_nobody_asks_is_reported() {
    let text = visit("[[case.operator]]\nreply = \"yes\"");
    assert!(messages(VISIT, &text).contains("never asks the operator"));
}

#[test]
fn an_action_is_read_with_the_nodes_of_the_case_file() {
    let source = "Program copy\n\nRead in/a.txt, into text\nSave {text} to out/a.txt\n";
    assert_eq!(check(source, None), []);
    assert_eq!(
        problems(source, &case("[case.files.notes]\n\"in/a.txt\" = \"x\"")),
        []
    );
    let two = "[nodes.fs]\n[nodes.notes]\n[[case]]\nname = \"one\"\n";
    assert_eq!(
        messages(source, two),
        "fs and notes offer this action: choose one with , using fs or , using notes"
    );
}

const WEATHER: &str = "Program weather
Input city: x, as one of lima or quito

Read notes/{city}.txt, into note
Fetch https://a.com/{city}, into page
If note is rain:
  Fetch https://b.com/rain
Return page
";
const NODES: &str = "[nodes.fs]\nconfidential = false\n\n";

#[test]
fn a_secret_saved_in_a_public_node_is_a_problem_of_the_program() {
    let source =
        "Program p\nInput city: a city\n\nSave {city} to notes/city.txt\nReturn \"done\"\n";
    let found = |nodes: &str| -> Vec<String> {
        let file = CaseFile::parse(&format!("{nodes}{}", case("inputs = { city = \"lima\" }")));
        let problems = grusmi_testing::check(source, Some(&file.unwrap()));
        problems
            .into_iter()
            .map(|problem| problem.message)
            .collect()
    };
    assert_eq!(found(""), Vec::<String>::new());
    assert_eq!(
        found(NODES),
        ["line 4 sends city to notes/city.txt and the node `fs` takes only public data"]
    );
}

#[test]
fn a_secret_that_leaves_without_a_share_is_a_problem_of_the_program() {
    let city = |line: u32, host: &str| {
        format!("line {line} sends city to {host}; add: Share city with {host}")
    };
    let notes = "line 7 sends notes/ to b.com; add: Share notes/ with b.com".to_owned();
    let found = |source: &str, cases: Option<&str>| -> Vec<String> {
        let file = cases.map(|cases| CaseFile::parse(cases).unwrap());
        grusmi_testing::check(source, file.as_ref())
            .into_iter()
            .map(|problem| {
                assert_eq!(problem.origin, Origin::Program);
                problem.message
            })
            .collect()
    };
    let one = case("inputs = { city = \"lima\" }");
    let all = [city(5, "a.com"), notes.clone(), city(7, "b.com")];
    assert_eq!(found(WEATHER, None), all);
    assert_eq!(found(WEATHER, Some(&one)), all);
    let open = WEATHER.replace("Input city:", "Input city (public):");
    assert_eq!(found(&open, Some(&one)), [notes]);
    assert_eq!(
        found(&open, Some(&format!("{NODES}{one}"))),
        Vec::<String>::new()
    );
    let shared = WEATHER.replace(
        "\n\nRead",
        "\nShare city with a.com\nShare city with b.com\nShare notes/ with b.com\n\nRead",
    );
    assert_eq!(found(&shared, Some(&one)), Vec::<String>::new());
}
