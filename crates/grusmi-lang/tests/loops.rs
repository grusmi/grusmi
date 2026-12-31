mod support;

use grusmi_abi::device::OpSpec;
use grusmi_abi::{Collect, Executable, Loop, Over, Schema, Step};
use grusmi_lang::{CompileError, Phrases, compile};
use support::{fetching, file_ops, game, sending};

const FILES: &str = "Program p\n\nList the files in inbox/, as a list of file names, into files\n";
const EACH_FILE: &str = "For each file in {files}";
const REPORT: &str = "Program p\nInput report: a long text\n\n";

fn ops() -> Vec<OpSpec> {
    let mut ops = file_ops("fs").to_vec();
    ops.extend(game());
    ops.push(fetching());
    ops.push(sending());
    ops
}

fn of(source: &str) -> Result<Executable, CompileError> {
    compile(source, &Phrases::new(&ops()).unwrap())
}

fn over_files(header: &str, body: &str) -> Result<Executable, CompileError> {
    of(&format!("{FILES}{header}\n{body}Return \"done\"\n"))
}

fn problem(header: &str, body: &str) -> (u32, String) {
    let error = over_files(header, body).unwrap_err();
    (error.line, error.message)
}

fn header_problem(header: &str) -> String {
    let (line, message) = problem(header, "  Read inbox/{file}\n");
    assert_eq!(line, 4, "{message}");
    message
}

fn text_problem(header: &str, body: &str) -> (u32, String) {
    let error = of(&format!("{REPORT}{header}\n{body}Return report\n")).unwrap_err();
    (error.line, error.message)
}

fn first_loop(executable: &Executable) -> &Loop {
    executable
        .body
        .iter()
        .find_map(|step| match step {
            Step::ForEach(found) => Some(found),
            _ => None,
        })
        .expect("the program has a loop")
}

#[test]
fn a_loop_goes_through_a_list_one_item_at_a_time() {
    let exe = over_files("For each file in {files}:", "  Read inbox/{file}\n").unwrap();
    let found = first_loop(&exe);
    assert_eq!(found.line, 4);
    assert_eq!(found.each, "file");
    assert_eq!(found.over, Over::Items("files".to_owned()));
    assert_eq!(found.schema, Schema::FileName);
    assert_eq!(found.at_once.get(), 1);
    assert_eq!(found.collect, None);
    assert!(matches!(&found.body[..], [Step::Act { line: 5, .. }]));
    assert_eq!(found.to_string(), "For each file in {files}");
}

#[test]
fn a_loop_goes_through_the_parts_of_a_text_and_collects_in_a_list() {
    let source = format!(
        "{REPORT}For each part of {{report}}, up to 4 at once,\n  collecting found into decisions:\n  List the decisions in {{part}}, as a list of text, into found\nReturn decisions\n"
    );
    let exe = of(&source).unwrap();
    let found = first_loop(&exe);
    assert_eq!(found.over, Over::Parts("report".to_owned()));
    assert_eq!(found.schema, Schema::Text);
    assert_eq!(found.at_once.get(), 4);
    let texts = Schema::List(Box::new(Schema::Text));
    assert_eq!(
        found.collect,
        Some(Collect {
            var: "found".to_owned(),
            into: "decisions".to_owned(),
            schema: texts.clone(),
        })
    );
    assert_eq!(exe.output, texts);
    let json = serde_json::to_string(&exe).unwrap();
    assert_eq!(Executable::from_json(&json).unwrap(), exe);
}

#[test]
fn collecting_a_single_value_gives_a_list_of_them() {
    let body =
        "  Read inbox/{file}, into note\n  Decide what {note} is: bug or question, into kind\n";
    let exe = of(&format!(
        "{FILES}{EACH_FILE}, collecting kind into kinds:\n{body}Return kinds\n"
    ))
    .unwrap();
    let kinds = Schema::OneOf(vec!["bug".to_owned(), "question".to_owned()]);
    assert_eq!(exe.output, Schema::List(Box::new(kinds)));
}

#[test]
fn a_loop_that_is_written_in_another_way_is_never_a_question_for_a_model() {
    let shape = "a loop must read For each <name> in {<list>}: or For each part of {<text>}:, with , up to <n> at once, up to <n> messages and , collecting <variable> into <name> before the colon; to ask a model instead, start with another word";
    for header in [
        "For each:",
        "For each file:",
        "For each file from {files}:",
        "For each file in files:",
        "For each file in {files} and more:",
        "For each file in {files}, collecting note:",
        "For each file in {files}, collecting a into b, up to 2 at once:",
    ] {
        assert_eq!(header_problem(header), shape, "{header}");
    }
    assert_eq!(
        header_problem("For each file in {files}"),
        "For each must end with a colon, and its lines go below with more indentation"
    );
}

#[test]
fn a_line_that_only_looks_like_a_loop_is_for_a_model() {
    let exe = of("Program p\n\nForeach is a word of other languages: explain it\n").unwrap();
    assert!(matches!(exe.body[0], Step::Instruct { .. }));
}

#[test]
fn a_loop_runs_from_one_to_sixteen_items_at_once() {
    for (written, expected) in [("1", 1), ("16", 16)] {
        let header = format!("{EACH_FILE}, up to {written} at once:");
        let exe = over_files(&header, "  Read inbox/{file}\n").unwrap();
        assert_eq!(first_loop(&exe).at_once.get(), expected);
    }
    for written in ["0", "17", "+4", "four", "99999999999", ""] {
        assert_eq!(
            header_problem(&format!("{EACH_FILE}, up to {written} at once:")),
            format!("`{written}` items at once is not possible: write a number from 1 to 16")
        );
    }
    let message = header_problem(&format!("{EACH_FILE}, up to 4:"));
    assert!(message.starts_with("a loop must read"), "{message}");
}

#[test]
fn only_a_list_has_items_and_only_a_text_has_parts() {
    assert_eq!(
        text_problem("For each line in {report}:", "  Sum up {line}\n"),
        (
            4,
            "report is text and has no items: write For each part of {report}".to_owned()
        )
    );
    assert_eq!(
        text_problem("For each page of {report}:", "  Sum up {page}\n"),
        (
            4,
            "a text only has parts: write For each part of {report}".to_owned()
        )
    );
    assert_eq!(
        header_problem("For each part of {files}:"),
        "files is a list of file name and has no parts: write For each <name> in {files}"
    );
    let source = "Program p\nInput n: a number, as an integer from 1 to 9\n\nFor each x in {n}:\n  Think about {x}\n";
    assert_eq!(
        of(source).unwrap_err().message,
        "n is an integer from 1 to 9: For each goes through a list or through the parts of a text"
    );
    assert_eq!(
        header_problem("For each file in {nothing}:"),
        "nothing is not defined here"
    );
}

#[test]
fn the_body_takes_actions_thoughts_decisions_conditions_and_agents() {
    let body = "  Read inbox/{file}, into note\n  Sum up {note}, into summary\n  Decide what {summary} is: bug or question, into kind\n  If kind is bug:\n    Save {summary} to bugs/{file}\n  Otherwise:\n    Agent using inbox/, up to 3 actions:\n      Look for another note like {summary}.\n";
    let exe = over_files("For each file in {files}:", body).unwrap();
    assert_eq!(first_loop(&exe).body.len(), 4);
    let can: Vec<String> = exe.can.iter().map(ToString::to_string).collect();
    assert_eq!(
        can,
        [
            "fs.list in inbox/",
            "fs.read in inbox/",
            "fs.write in bugs/"
        ]
    );
}

#[test]
fn a_loop_holds_no_return_no_parallel_block_and_no_other_loop() {
    for (body, line, word) in [
        ("  Return file\n", 5, "Return"),
        ("  In parallel:\n    Read inbox/{file}\n", 5, "In parallel"),
        (
            "  For each other in {files}:\n    Read inbox/{other}\n",
            5,
            "another loop",
        ),
        (
            "  Decide {file}: a or b, into kind\n  If kind is a:\n    Return kind\n",
            7,
            "Return",
        ),
    ] {
        assert_eq!(
            problem("For each file in {files}:", body),
            (line, format!("{word} cannot go inside a loop")),
            "{body}"
        );
    }
}

#[test]
fn a_loop_cannot_be_a_branch_of_a_parallel_block() {
    let source =
        format!("{FILES}In parallel:\n  For each file in {{files}}:\n    Read inbox/{{file}}\n");
    let error = of(&source).unwrap_err();
    assert_eq!(error.line, 5);
    assert_eq!(
        error.message,
        "In parallel can only contain instructions, actions and agents"
    );
}

#[test]
fn a_loop_can_go_inside_a_condition() {
    let source = format!(
        "{FILES}Decide whether to read them: yes or no, into wanted\nIf wanted is yes:\n  For each file in {{files}}:\n    Read inbox/{{file}}\n"
    );
    assert!(of(&source).is_ok());
}

#[test]
fn an_empty_loop_does_not_compile() {
    assert_eq!(
        problem("For each file in {files}:", ""),
        (4, "the block is empty".to_owned())
    );
}

#[test]
fn what_an_item_creates_ends_with_it() {
    let source = format!(
        "{FILES}{EACH_FILE}:\n  Read inbox/{{file}}, into note\n  Sum up {{note}}\nReturn note\n"
    );
    let error = of(&source).unwrap_err();
    assert_eq!(error.line, 7);
    assert!(error.message.contains("not defined here"), "{error}");
    let again = format!(
        "{FILES}{EACH_FILE}:\n  Read inbox/{{file}}, into note\n  Sum up {{note}}\n{EACH_FILE}:\n  Read inbox/{{file}}, as a list of text, into note\n  Sum up {{note}}\n"
    );
    assert!(of(&again).is_ok(), "{:?}", of(&again));
}

#[test]
fn an_item_cannot_change_what_exists_outside_the_loop() {
    let source = format!(
        "{FILES}Think of a title, into title\n{EACH_FILE}:\n  Improve {{title}} with {{file}}, into title\nReturn title\n"
    );
    let error = of(&source).unwrap_err();
    assert_eq!(error.line, 6);
    assert_eq!(
        error.message,
        "title already exists outside the loop and an item cannot change it: use another name, or collecting"
    );
    assert_eq!(
        problem(
            "For each file in {files}:",
            "  Name something, as a file name, into file\n"
        ),
        (
            5,
            "file already exists outside the loop and an item cannot change it: use another name, or collecting"
                .to_owned()
        )
    );
}

#[test]
fn the_items_need_a_new_name_that_the_loop_uses() {
    assert_eq!(
        header_problem("For each files in {files}:"),
        "files already exists here: give the items another name"
    );
    assert_eq!(
        header_problem("For each File in {files}:"),
        "invalid variable name: \"File\""
    );
    let (line, message) = problem("For each file in {files}:", "  Think\n");
    assert_eq!(line, 4);
    assert!(message.starts_with("file is never used"), "{message}");
}

#[test]
fn every_path_of_an_item_must_create_what_the_loop_collects() {
    let header = "For each file in {files}, collecting note into notes:";
    let branch = "  Decide {file}: a or b, into kind\n  If kind is a:\n    Read inbox/{file}, into note\n    Sum up {note}\n";
    let missing =
        "collecting needs a variable that every item creates, and not every path creates note";
    assert_eq!(problem(header, branch), (4, missing.to_owned()));
    assert_eq!(
        problem(header, "  Read inbox/{file}\n"),
        (4, missing.to_owned())
    );
    let (line, message) = problem(
        "For each file in {files}, collecting file into names:",
        "  Read inbox/{file}\n",
    );
    assert_eq!(line, 4);
    assert!(message.ends_with("creates file"), "{message}");
}

#[test]
fn an_object_cannot_be_collected() {
    assert_eq!(
        problem(
            "For each file in {files}, collecting bug into bugs:",
            "  Read {file}, as a bug with cause and severity from 1 to 5, into bug\n"
                .replace("Read {file}", "Name the bug of {file}")
                .as_str()
        ),
        (
            4,
            "bug is an object with cause (text) and severity (integer from 1 to 5), and a list cannot contain an object: collect a text or a simple value"
                .to_owned()
        )
    );
}

#[test]
fn what_a_loop_collects_must_be_used() {
    let source = format!(
        "{FILES}{EACH_FILE}, collecting note into notes:\n  Read inbox/{{file}}, into note\nReturn \"done\"\n"
    );
    let error = of(&source).unwrap_err();
    assert_eq!(error.line, 4);
    assert!(error.message.starts_with("notes is never used"), "{error}");
}

#[test]
fn several_items_at_once_cannot_change_the_same_place() {
    let several = "For each file in {files}, up to 2 at once:";
    let shared = "several items at once would change the same place: use {file} in its destination, or remove up to 2 at once from the loop";
    for body in [
        "  Save {file} to notes/last.txt\n",
        "  Look at the board\n  Start a new game\n  Tell the operator {file}\n",
    ] {
        let line = if body.contains("game") { 6 } else { 5 };
        assert_eq!(problem(several, body), (line, shared.to_owned()), "{body}");
        assert!(over_files("For each file in {files}:", body).is_ok());
        assert!(over_files("For each file in {files}, up to 1 at once:", body).is_ok());
    }
    let inside =
        "  Decide {file}: a or b, into kind\n  If kind is a:\n    Save {file} to notes/last.txt\n";
    assert_eq!(problem(several, inside), (7, shared.to_owned()));
    for body in [
        "  Save {file} to notes/{file}\n",
        "  Read notes/rules.txt, into rules\n  Judge {file} with {rules}\n",
        "  Tell the operator {file}\n",
    ] {
        assert!(over_files(several, body).is_ok(), "{body}");
    }
}

#[test]
fn a_destination_chosen_by_another_variable_can_still_be_shared() {
    let (line, message) = problem(
        "For each file in {files}, up to 2 at once:",
        "  Name a file for {file}, as a file name, into name\n  Save {file} to notes/{name}\n",
    );
    assert_eq!(line, 6);
    assert!(message.starts_with("several items at once"), "{message}");
}

#[test]
fn agents_that_change_something_go_one_at_a_time() {
    let changing = "  Agent using notes/ to change, up to 3 actions:\n    File {file}.\n";
    assert_eq!(
        problem("For each file in {files}, up to 2 at once:", changing),
        (
            5,
            "several items at once would change notes/ through this agent: remove up to 2 at once from the loop"
                .to_owned()
        )
    );
    assert!(over_files("For each file in {files}:", changing).is_ok());
    let reading = "  Agent using notes/, up to 3 actions:\n    Look for {file}.\n";
    assert!(over_files("For each file in {files}, up to 2 at once:", reading).is_ok());
}

#[test]
fn an_item_of_a_list_of_file_names_can_choose_a_file_and_one_of_text_cannot() {
    let source = FILES.replace("file names", "text");
    let error = of(&format!("{source}{EACH_FILE}:\n  Read inbox/{{file}}\n")).unwrap_err();
    assert_eq!(error.line, 5);
    assert!(
        error
            .message
            .contains("file is text and cannot choose a path"),
        "{error}"
    );
}

#[test]
fn an_objective_cannot_hold_a_loop() {
    let source =
        "Program p\n\nAgent using notes/, up to 3 actions:\n  For each note:\n    Read it.\n";
    let error = of(source).unwrap_err();
    assert_eq!(error.line, 4);
    assert!(
        error.message.starts_with("For each cannot start"),
        "{error}"
    );
    let prose = source.replace("For each note:\n    Read it.", "For each note, read it.");
    assert!(of(&prose).is_ok());
}

#[test]
fn each_item_may_bring_its_own_image() {
    let body = "  Read photos/{file}, as an image, into photo\n  Describe {photo}, into words\n";
    let header = "For each file in {files}, up to 4 at once, collecting words into all:";
    let exe = of(&format!("{FILES}{header}\n{body}Return all\n")).unwrap();
    let Step::Act { schema, .. } = &first_loop(&exe).body[0] else {
        panic!("{exe:?}");
    };
    assert_eq!(*schema, Schema::Image);
}

#[test]
fn images_cannot_be_collected_in_a_list() {
    let source = format!(
        "{FILES}For each file in {{files}}, collecting photo into photos:\n  Read photos/{{file}}, as an image, into photo\nReturn photos\n"
    );
    let error = of(&source).unwrap_err();
    assert_eq!(
        (error.line, error.message),
        (
            4,
            "photo is an image, and a list cannot contain one: ask a model about it and collect the answer"
                .to_owned()
        )
    );
}
