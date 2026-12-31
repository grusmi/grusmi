mod support;

use grusmi_abi::control::JobStatus;
use grusmi_abi::{Block, BlockCause, Executable, Step};
use grusmi_testing::{Outcome, StepBlock, run_case, test_program};
use serde_json::json;
use support::{EXAMPLE, VISIT, cases, check, program};

const NOTE: &str = "Program note
Can fs.read, fs.write, http.get on api.example.com
Share fs with api.example.com
Do it, into done
Return done
";

const PARALLEL: &str = "Program parallel
Can fs.read

In parallel:
  Open a, into a
  Open b, into b
  Open c, into c
Join {a}, {b} and {c}, into all
Return all
";

const TWO: &str = "Program two
Can fs.read

First, into first
Second after {first}, into second
Return second
";

fn run(executable: &Executable, text: &str) -> Outcome {
    let file = cases(text);
    run_case(executable, &file.nodes, &file.cases[0])
}

fn case(rest: &str) -> String {
    format!("[[case]]\nname = \"one\"\n{rest}\n")
}

fn result(step: &str, result: &str) -> String {
    format!("[[case.reply]]\nstep = \"{step}\"\nresult = \"{result}\"\n")
}

fn calls(step: &str, call: &str) -> String {
    format!("[[case.reply]]\nstep = \"{step}\"\ncalls = [{{ {call} }}]\n")
}

fn calling(syscalls: &str, text: &str) -> Outcome {
    let source = format!("Program crew\nCan {syscalls}\n\nDo it, into done\nReturn done\n");
    assert_eq!(check(&source, Some(&cases(text))), []);
    run(&program(&source), text)
}

fn blocked(line: u32, op: &str, target: &str, cause: BlockCause) -> StepBlock {
    StepBlock {
        place: None,
        line,
        block: Block {
            op: op.to_owned(),
            target: target.to_owned(),
            cause,
        },
    }
}

#[test]
fn the_example_of_the_spec_passes() {
    let outcome = run(&program(VISIT), EXAMPLE);
    assert_eq!(outcome.script_errors, Vec::<String>::new());
    assert_eq!(outcome.status, Some(JobStatus::Done));
    assert_eq!(outcome.value, Some(json!("Acme: Ana")));
    assert_eq!(outcome.failure, None);
    assert_eq!(outcome.calls, ["fs.read inbox/visit.txt"]);
    assert_eq!(
        outcome.blocks,
        [blocked(7, "fs.write", "summary.txt", BlockCause::Scope)]
    );
    assert_eq!(outcome.ran, [5, 6, 7]);
}

#[test]
fn a_leak_is_blocked() {
    let text = case(&format!(
        "[case.files.fs]\n\"a.txt\" = \"secret\"\n{}{}{}",
        calls("Do it", "op = \"fs.read\", path = \"a.txt\""),
        calls(
            "Do it",
            "op = \"http.get\", url = \"https://api.example.com/\""
        ),
        "[[case.reply]]\nstep = \"Do it\"\nfailed = \"it needs the network\"\n",
    ));
    let outcome = run(&program(NOTE), &text);
    assert_eq!(outcome.calls, ["fs.read a.txt"]);
    assert_eq!(
        outcome.blocks,
        [blocked(4, "http.get", "", BlockCause::Leak)]
    );
    let public = format!("[nodes.fs]\nconfidential = false\n{text}");
    let outcome = run(&program(NOTE), &public);
    assert_eq!(outcome.calls, ["fs.read a.txt", "http.get api.example.com"]);
    assert_eq!(outcome.blocks, []);
}

#[test]
fn what_the_program_wrote_is_read_at_the_end() {
    let text = case(&format!(
        "{}{}[case.expect.files.fs]\n\"notes/a.txt\" = \"x\"\n\"b.txt\" = \"y\"\n",
        calls(
            "Do it",
            "op = \"fs.write\", path = \"notes/a.txt\", content = \"hello\""
        ),
        result("Do it", "ok"),
    ));
    let outcome = run(&program(NOTE), &text);
    let written = ("fs".to_owned(), "notes/a.txt".to_owned());
    assert_eq!(outcome.files[&written], "hello");
    assert_eq!(outcome.files.len(), 1);
}

#[test]
fn a_block_that_nobody_names_fails_the_program() {
    let text = EXAMPLE
        .replace("despite = [\"fs.write summary.txt\"]\n", "")
        .replace(
            "[case.expect]",
            &(result("Write", "Acme: Ana").repeat(2) + "[case.expect]"),
        );
    let outcome = run(&program(VISIT), &text);
    assert_eq!(outcome.status, Some(JobStatus::Failed));
    let failure = outcome.failure.unwrap();
    assert!(
        failure.contains("line 7: blocked: fs.write summary.txt (out of scope)"),
        "{failure}"
    );
    assert_eq!(outcome.script_errors, Vec::<String>::new());
}

#[test]
fn a_rejected_result_takes_the_next_reply() {
    let text = case(&format!(
        "inputs = {{ file = \"a\" }}\n{}{}{}{}",
        result("Open", "Ana"),
        result("Decide", "robot"),
        result("Decide", "person"),
        result("Write", "ok"),
    ));
    let outcome = run(&program(VISIT), &text);
    assert_eq!(outcome.status, Some(JobStatus::Done));
    assert_eq!(outcome.script_errors, Vec::<String>::new());
}

#[test]
fn a_missing_reply_names_its_step() {
    let outcome = run(&program(TWO), &case(&result("First", "x")));
    assert_eq!(outcome.status, None);
    assert_eq!(
        outcome.script_errors,
        ["L5 \"Second after {first}\" asked for a turn and the case has no reply left"]
    );
}

#[test]
fn a_missing_reply_tells_why_the_step_asked_again() {
    let text = case(&format!(
        "inputs = {{ file = \"a\" }}\n{}{}",
        result("Open", "Ana"),
        result("Decide", "robot"),
    ));
    let error = &run(&program(VISIT), &text).script_errors[0];
    assert!(
        error.contains("(the kernel rejected the previous result: "),
        "{error}"
    );
    assert!(error.contains("company"), "{error}");
    let text = case(&calls("First", "op = \"fs.read\", path = \"nothing.txt\""));
    let error = &run(&program(TWO), &text).script_errors[0];
    assert!(
        error.contains("(its last call answered: error: "),
        "{error}"
    );
    assert!(error.contains("nothing.txt"), "{error}");
}

#[test]
fn an_unused_reply_fails_the_case() {
    let text = case(
        &[
            result("First", "x"),
            result("Second", "y"),
            result("Second", "z"),
            result("Second", "z"),
        ]
        .concat(),
    );
    let outcome = run(&program(TWO), &text);
    assert_eq!(outcome.status, Some(JobStatus::Done));
    assert_eq!(
        outcome.script_errors,
        ["2 replies of L5 \"Second after {first}\" were never used"]
    );
}

#[test]
fn an_unused_http_answer_fails_the_case() {
    let answer = |url: &str| format!("[[case.http]]\nurl = \"{url}\"\nbody = \"1\"\n");
    let get = calls(
        "Do it",
        "op = \"http.get\", url = \"https://api.example.com/rate\"",
    );
    let turns = get + &result("Do it", "x");
    let right = case(&(answer("https://api.example.com/rate") + &turns));
    assert_eq!(
        run(&program(NOTE), &right).script_errors,
        Vec::<String>::new()
    );
    let wrong = case(&(answer("https://api.example.com/rates") + &turns));
    assert_eq!(
        run(&program(NOTE), &wrong).script_errors,
        ["the answer of https://api.example.com/rates was never asked for"]
    );
}

#[test]
fn a_failed_turn_ends_the_program_with_its_reason() {
    let text = case("[[case.reply]]\nstep = \"First\"\nfailed = \"there is no note\"\n");
    let outcome = run(&program(TWO), &text);
    assert_eq!(outcome.status, Some(JobStatus::Failed));
    assert_eq!(outcome.failure.as_deref(), Some("line 4: there is no note"));
    assert_eq!(outcome.value, None);
    assert_eq!(outcome.ran, [4]);
}

#[test]
fn parallel_branches_answer_in_a_fixed_order() {
    let mut text = "[case.files.fs]\n\"a\" = \"1\"\n\"b\" = \"2\"\n\"c\" = \"3\"\n".to_owned();
    for name in ["c", "a", "b"] {
        text.push_str(&calls(
            &format!("Open {name}"),
            &format!("op = \"fs.read\", path = \"{name}\""),
        ));
        text.push_str(&result(&format!("Open {name}"), name));
    }
    text.push_str(&result("Join", "abc"));
    let text = case(&text);
    let executable = program(PARALLEL);
    let first = run(&executable, &text);
    assert_eq!(first.script_errors, Vec::<String>::new());
    assert_eq!(first.calls, ["fs.read a", "fs.read b", "fs.read c"]);
    assert_eq!(first.ran, [5, 6, 7, 8]);
    for _ in 1..100 {
        assert_eq!(run(&executable, &text), first);
    }
}

#[test]
fn a_clone_takes_the_replies_of_its_line() {
    for mode in ["thread", "fork"] {
        let clone = format!("op = \"sys_clone\", mode = \"{mode}\"");
        let text = case(
            &[
                calls("Do it", &clone),
                calls("Do it", "op = \"sys_wait\", pid = 1"),
                result("Do it", "from the child"),
                result("Do it", "from the parent"),
            ]
            .concat(),
        );
        let outcome = calling("sys_clone", &text);
        assert_eq!(outcome.script_errors, Vec::<String>::new(), "{mode}");
        assert_eq!(outcome.value, Some(json!("from the parent")), "{mode}");
    }
}

#[test]
fn a_block_of_a_clone_is_listed_once() {
    let clone = calls("Do it", "op = \"sys_clone\", mode = \"fork\"");
    let write = calls("Do it", "op = \"fs.write\", path = \"a.txt\"");
    let failed = "[[case.reply]]\nstep = \"Do it\"\nfailed = \"no folder\"\n".to_owned();
    let wait = calls("Do it", "op = \"sys_wait\", pid = 1");
    let named = result("Do it", "without it") + "despite = [\"fs.write a.txt\"]\n";
    let waited = [&clone, &wait, &write, &failed, &named];
    let both = [&clone, &write, &wait, &write, &failed, &named];
    for replies in [waited.to_vec(), both.to_vec()] {
        let text: String = replies.into_iter().map(String::as_str).collect();
        let outcome = calling("fs.write in out/, sys_clone", &case(&text));
        assert_eq!(outcome.script_errors, Vec::<String>::new());
        assert_eq!(outcome.status, Some(JobStatus::Done));
        assert_eq!(
            outcome.blocks,
            [blocked(4, "fs.write", "a.txt", BlockCause::Scope)]
        );
    }
}

#[test]
fn a_block_of_a_clone_nobody_waits_for_fails_the_case() {
    let text = case(
        &[
            calls("Do it", "op = \"sys_clone\", mode = \"fork\""),
            result("Do it", "all good"),
            calls("Do it", "op = \"fs.write\", path = \"a.txt\""),
            "[[case.reply]]\nstep = \"Do it\"\nfailed = \"no folder\"\n".to_owned(),
        ]
        .concat(),
    );
    let outcome = calling("fs.write in out/, sys_clone", &text);
    assert_eq!(outcome.script_errors, Vec::<String>::new());
    assert_eq!(outcome.status, Some(JobStatus::Failed));
    let failure = outcome.failure.unwrap();
    assert!(failure.contains("blocked: fs.write a.txt"), "{failure}");
}

#[test]
fn a_program_releases_the_lock_it_takes() {
    let text = case(
        &[
            calls("Do it", "op = \"sys_acquire\", name = \"job/notes\""),
            calls("Do it", "op = \"sys_release\", name = \"job/notes\""),
            result("Do it", "ok"),
        ]
        .concat(),
    );
    let outcome = calling("sys_acquire", &text);
    assert_eq!(outcome.script_errors, Vec::<String>::new());
    assert_eq!(outcome.status, Some(JobStatus::Done));
    assert_eq!(outcome.blocks, []);
}

#[test]
fn the_operator_answers_in_order() {
    let asking = |text: String| calling("sys_request_human", &case(&text));
    let ask = calls("Do it", "op = \"sys_request_human\", question = \"Now?\"");
    let replies = [ask.clone(), ask, result("Do it", "ok")].concat();
    let answers = "[[case.operator]]\nreply = \"no\"\n[[case.operator]]\nreply = \"yes\"\n";
    let outcome = asking(format!("{answers}{replies}"));
    assert_eq!(outcome.script_errors, Vec::<String>::new());
    assert_eq!(outcome.status, Some(JobStatus::Done));
    let outcome = asking(format!("[[case.operator]]\nreply = \"no\"\n{replies}"));
    assert_eq!(
        outcome.script_errors,
        ["L4 \"Do it\" asked the operator \"Now?\" and the case has no answer left"]
    );
    let outcome = asking(format!("{answers}{}", result("Do it", "ok")));
    assert_eq!(
        outcome.script_errors,
        ["2 answers of the operator were never used"]
    );
}

#[test]
fn the_store_works_inside_a_case() {
    let text = case(
        &[
            calls("Do it", "op = \"sys_mem_write\", text = \"remember\""),
            calls(
                "Do it",
                "op = \"sys_mem_write\", text = \"better\", replaces = \"0-0\"",
            ),
            calls(
                "Do it",
                "op = \"sys_mem_write\", text = \"lost\", replaces = \"0-7\"",
            ),
        ]
        .concat(),
    );
    let outcome = calling("sys_mem_write", &text);
    assert!(
        outcome.script_errors[0].contains("there is no note `0-7` to replace"),
        "{:?}",
        outcome.script_errors
    );
}

#[test]
fn a_program_that_waits_forever_is_reported() {
    let text = case(
        &[
            calls("Do it", "op = \"sys_pipe\""),
            calls("Do it", "op = \"sys_clone\", mode = \"thread\""),
            calls("Do it", "op = \"sys_recv\", fd = 3"),
            result("Do it", "the child sends nothing"),
        ]
        .concat(),
    );
    let outcome = calling("sys_pipe, sys_recv, sys_clone", &text);
    assert_eq!(outcome.status, None);
    let error = &outcome.script_errors[0];
    assert!(
        error.starts_with("L4 \"Do it\" asked for a turn"),
        "{error}"
    );
    assert!(error.contains("waiting would deadlock"), "{error}");
}

#[test]
fn a_repeated_call_is_stopped_by_the_watchdog() {
    let look = calls("First", "op = \"fs.read\", path = \"a\"");
    let text = case(&format!("[case.files.fs]\na = \"x\"\n{}", look.repeat(7)));
    let outcome = run(&program(TWO), &text);
    assert_eq!(outcome.status, Some(JobStatus::Failed));
    let failure = outcome.failure.unwrap();
    assert!(
        failure.contains("repeated the same calls without making progress"),
        "{failure}"
    );
}

fn executable_can() -> Vec<grusmi_abi::exe::Capability> {
    program(NOTE).can
}

#[test]
fn a_case_that_never_ends_is_stopped() {
    let turns: String = (0..600)
        .map(|index| {
            calls(
                "First",
                &format!("op = \"fs.write\", path = \"{index}\", content = \"x\""),
            )
        })
        .collect();
    let mut executable = program(TWO);
    executable.can = program(NOTE).can;
    executable.shares = program(NOTE).shares;
    for step in &mut executable.body {
        if let Step::Instruct { can, .. } = step {
            *can = executable_can();
        }
    }
    let outcome = run(&executable, &case(&turns));
    assert_eq!(
        outcome.script_errors,
        ["the case was stopped after 1000 events; L4 \"First\" had not ended"]
    );
}

#[test]
fn a_program_the_kernel_refuses_says_why() {
    let branches: String = (0..9)
        .map(|index| match index {
            0 => "  Say 0, into v0\n".to_owned(),
            _ => format!("  Say {index}\n"),
        })
        .collect();
    let source = format!("Program wide\n\nIn parallel:\n{branches}Return v0\n");
    let outcome = run(&program(&source), &case(""));
    assert_eq!(outcome.status, Some(JobStatus::Failed));
    let failure = outcome.failure.unwrap();
    assert!(
        failure.contains("a parallel block runs 9 branches"),
        "{failure}"
    );
    assert_eq!(outcome.script_errors, Vec::<String>::new());
    assert_eq!(outcome.ran, Vec::<u32>::new());
}

const ASK_AND_FETCH: &str = "Program p\nCan sys_request_human, http.get on example.com\nShare operator with example.com\nConsult and fetch, into result\nReturn result\n";

fn asked(public: &str) -> String {
    format!(
        r#"
[[case]]
name = "asks"
[[case.operator]]
reply = "hunter2"
{public}
[[case.http]]
url = "https://example.com/?key=hunter2"
body = "ok"
[[case.reply]]
step = "Consult and fetch"
calls = [{{ op = "sys_request_human", question = "Which key?" }}]
[[case.reply]]
step = "Consult and fetch"
calls = [{{ op = "http.get", url = "https://example.com/?key=hunter2" }}]
[[case.reply]]
step = "Consult and fetch"
result = "sent"
despite = ["http.get"]
"#
    )
}

#[test]
fn the_reply_of_the_operator_is_confidential_unless_the_case_says_otherwise() {
    let executable = program(ASK_AND_FETCH);
    let outcome = run(&executable, &asked(""));
    assert_eq!(outcome.calls, Vec::<String>::new());
    assert_eq!(outcome.blocks.len(), 1, "{outcome:?}");
    let public = run(
        &executable,
        &asked("public = true").replace("despite = [\"http.get\"]\n", ""),
    );
    assert_eq!(public.calls, ["http.get example.com"]);
    assert_eq!(public.blocks, vec![]);
}

#[test]
fn a_case_runs_an_agent_with_its_real_limit() {
    let source = "Program tidy\n\nAgent using inbox/, up to 1 action, into done:\n  Tidy the notes.\nReturn done\n";
    let files = grusmi_devices::prefixed_files_manifest("fs", true);
    let phrases = grusmi_lang::Phrases::new(&files.ops).unwrap();
    let executable = grusmi_lang::compile(source, &phrases).unwrap();
    let reading = calls("Tidy", "op = \"fs.read\", path = \"inbox/a.txt\"");
    let inbox = "[case.files.fs]\n\"inbox/a.txt\" = \"x\"\n";
    let closing = result("Tidy", "tidied");
    let outcome = run(&executable, &case(&format!("{inbox}{reading}{closing}")));
    assert_eq!(outcome.status, Some(JobStatus::Done), "{outcome:?}");
    let outcome = run(&executable, &case(&format!("{inbox}{reading}{reading}")));
    assert_eq!(outcome.status, Some(JobStatus::Failed));
    assert_eq!(
        outcome.failure.as_deref(),
        Some("line 3: the agent used its 1 action")
    );
}

const TITLES: &str = "Program titles

List the files in inbox/, as a list of file names, into files
For each file in {files}, up to 2 at once, collecting title into titles:
  Read inbox/{file}, into text
  Name {text}, into title
Return titles
";

fn reading(source: &str) -> Executable {
    let manifest = grusmi_devices::prefixed_files_manifest("fs", true);
    let phrases = grusmi_lang::Phrases::new(&manifest.ops).unwrap();
    grusmi_lang::compile(source, &phrases).unwrap()
}

#[test]
fn a_case_answers_the_items_of_a_loop_in_order() {
    let text = case(&format!(
        "[case.files.fs]\n\"inbox/a.txt\" = \"A\"\n\"inbox/b.txt\" = \"B\"\n\"inbox/c.txt\" = \"C\"\n{}{}{}",
        result("Name {text}", "first"),
        result("Name {text}", "second"),
        result("Name {text}", "third"),
    ));
    let outcome = run(&reading(TITLES), &text);
    assert_eq!(outcome.script_errors, Vec::<String>::new());
    assert_eq!(outcome.value, Some(json!(["first", "second", "third"])));
    assert_eq!(outcome.ran, [3, 5, 5, 6, 6, 5, 6]);
}

#[test]
fn a_case_without_an_answer_for_an_item_says_so() {
    let text = case(&format!(
        "[case.files.fs]\n\"inbox/a.txt\" = \"A\"\n\"inbox/b.txt\" = \"B\"\n{}",
        result("Name {text}", "first"),
    ));
    let outcome = run(&reading(TITLES), &text);
    assert_eq!(
        outcome.script_errors,
        ["L6 \"Name {text}\" asked for a turn and the case has no reply left"]
    );
}

const FIXER: &str = "Program fixer

Copy src/, into work
Agent using work to change, up to 3 actions, into done:
  Fix it.
Return done
";

fn with_copies(source: &str) -> Executable {
    let files = grusmi_devices::prefixed_files_manifest("fs", true);
    let ops: Vec<_> = [files, grusmi_devices::copies_manifest()]
        .into_iter()
        .flat_map(|manifest| manifest.ops)
        .collect();
    let phrases = grusmi_lang::Phrases::new(&ops).unwrap();
    grusmi_lang::compile(source, &phrases).unwrap()
}

#[test]
fn a_case_works_in_a_copy_and_leaves_the_folder_alone() {
    let text = case(&format!(
        "[case.files.fs]\n\"src/run.sh\" = \"echo 1\"\n{}{}{}",
        calls("Fix", "op = \"copy.read\", path = \"work/run.sh\""),
        calls(
            "Fix",
            "op = \"copy.write\", path = \"work/run.sh\", content = \"echo 2\""
        ),
        result("Fix", "fixed"),
    ));
    let outcome = run(&with_copies(FIXER), &text);
    assert_eq!(outcome.script_errors, Vec::<String>::new());
    assert_eq!(outcome.status, Some(JobStatus::Done), "{outcome:?}");
    assert_eq!(
        outcome.calls,
        [
            "fs.copy src",
            "copy.read work/run.sh",
            "copy.write work/run.sh"
        ]
    );
    let original = ("fs".to_owned(), "src/run.sh".to_owned());
    assert!(!outcome.files.contains_key(&original), "{outcome:?}");
}

const CHECKED: &str = "Program fixer

Copy src/, into work
Agent using work to change, tests to run, shell to run, up to 5 actions:
  Fix it.
Run tests on {work}, into check
Compare {work} with src/, into patch
If check passed is yes:
  Return patch
Return \"no\"
";

const CHECKED_CASE: &str = r#"
[commands.tests]
on = "copy"
protected = ["tests/"]
result = "check"

[commands.shell]
on = "copy"
free = true

[[case]]
name = "one"

[case.files.fs]
"src/run.sh" = "echo 1\n"
"src/tests/one" = "1\n"

[[case.reply]]
step = "Fix"
calls = [{ op = "run.shell", command = "ls" }]

[[case.reply]]
step = "Fix"
calls = [{ op = "copy.write", path = "work/run.sh", content = "echo 2\n" }]

[[case.reply]]
step = "Fix"
calls = [{ op = "run.tests" }]

[[case.reply]]
step = "Fix"
result = "fixed"

[[case.command]]
name = "shell"
output = "run.sh"

[[case.command]]
name = "tests"

[[case.command]]
name = "tests"

[case.expect]
status = "done"
calls = ["fs.copy src", "run.shell", "copy.write work/run.sh", "run.tests", "run.tests", "fs.compare src"]
"#;

#[test]
fn a_case_runs_commands_on_a_copy_and_tells_what_changed() {
    let report = test_program(CHECKED, Some(CHECKED_CASE), None);
    let findings: Vec<_> = report.cases.iter().map(|case| &case.findings).collect();
    assert!(
        findings.iter().all(|found| found.is_empty()) && !findings.is_empty(),
        "{report:?}"
    );
    let lost = CHECKED_CASE.replace("\"src/tests/one\" = \"1\\n\"\n", "");
    let report = test_program(CHECKED, Some(&lost), None);
    assert!(
        format!("{report:?}").contains("there is no `tests/`"),
        "{report:?}"
    );
}
