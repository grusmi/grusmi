mod support;

use grusmi_abi::exe::Piece;
use grusmi_abi::{Executable, Schema, Step};
use grusmi_lang::{CompileError, Phrases};
use support::{copying, workshop};

fn compile(source: &str) -> Result<Executable, CompileError> {
    grusmi_lang::compile(source, &Phrases::new(&workshop()).unwrap())
}

fn with_a_copy(lines: &str) -> Result<Executable, CompileError> {
    compile(&format!(
        "Program fixer\nInput issue: what is failing\n\nCopy src/, into work\n{lines}\nReturn issue\n"
    ))
}

fn problem(lines: &str) -> (u32, String) {
    let error = with_a_copy(lines).unwrap_err();
    (error.line, error.message)
}

const NOT_A_TEXT: &str = "work is a copy of a folder, not a text: give it to an agent with Agent using work, to a command that runs on a copy, or to Compare";

#[test]
fn a_copy_names_its_folder_and_its_variable() {
    let program = with_a_copy("Compare {work} with src/, into patch\nTell the operator {patch}");
    let program = program.unwrap();
    let Step::Act {
        op,
        arguments,
        can,
        schema,
        into,
        ..
    } = &program.body[0]
    else {
        panic!("not an action")
    };
    assert_eq!(op, "fs.copy");
    assert_eq!(schema, &Schema::Resource);
    assert_eq!(into.as_deref(), Some("work"));
    assert_eq!(can[0].to_string(), "fs.copy in src/");
    assert_eq!(arguments["path"], [Piece::Text("src/".to_owned())]);
    assert_eq!(arguments["into"], [Piece::Text("work".to_owned())]);
}

#[test]
fn a_copy_needs_a_name_and_has_one_type() {
    for (line, expected) in [
        ("Copy lib/", "a copy needs a name: write , into <name>"),
        (
            "Copy lib/, as text, into other",
            "this action always gives a copy of a folder: remove , as text",
        ),
        (
            "Copy {issue}, into other",
            "issue is text and cannot choose a path: give it a type that cannot leave its place, such as a file name",
        ),
    ] {
        assert_eq!(problem(line), (5, expected.to_owned()), "{line}");
    }
}

#[test]
fn a_copy_is_not_a_text() {
    for line in [
        "Explain {work}, into words",
        "Decide what {work} is: big or small, into size",
        "Save {work} to notes/a.txt",
        "Tell the operator {work}",
        "Ask the operator {work}",
        "Return work",
        "If work is empty:\n  Tell the operator \"empty\"",
        "Agent using src/, up to 5 actions:\n  Look at {work}.",
    ] {
        let (line_number, message) = problem(line);
        assert_eq!(message, NOT_A_TEXT, "{line}");
        assert!((5..=6).contains(&line_number), "{line}: {line_number}");
    }
    assert_eq!(
        problem("Read notes/{work}, into note").1,
        "work is a copy of a folder and cannot choose a path: give it a type that cannot leave its place, such as a file name"
    );
}

#[test]
fn a_copy_is_not_a_list() {
    assert_eq!(
        problem("For each file in {work}:\n  Explain {file}").1,
        "work is a copy of a folder: For each goes through a list or through the parts of a text"
    );
    let source = "Program p\n\nList the files in src/, as a list of file names, into files\nFor each file in {files}, collecting work into copies:\n  Copy src/, into work\n  Tell the operator {file}\nTell the operator \"done\"\n";
    assert_eq!(
        compile(source).unwrap_err().message,
        "work is a copy of a folder, and a list cannot contain one"
    );
}

#[test]
fn a_name_belongs_to_one_copy() {
    for line in [
        "Copy lib/, into work",
        "Explain {issue}, into work",
        "If issue is big:\n  Copy lib/, into work",
        "In parallel:\n  Copy lib/, into issues\n  Copy lib/, into work",
    ] {
        assert_eq!(
            problem(line).1,
            "work already names a copy of a folder: use another name",
            "{line}"
        );
    }
    assert_eq!(
        problem("Explain {issue}, into words\nCopy lib/, into words").1,
        "words already exists: give the copy another name"
    );
}

#[test]
fn several_items_cannot_make_the_same_copy_at_once() {
    let looped = |limit: &str| {
        compile(&format!(
            "Program p\n\nList the files in src/, as a list of file names, into files\nFor each file in {{files}}{limit}:\n  Copy src/, into work\n  Compare {{work}} with src/, into patch\n  Explain {{patch}} and {{file}}\nReturn \"done\"\n"
        ))
    };
    assert!(looped("").is_ok());
    assert_eq!(
        looped(", up to 4 at once").unwrap_err().message,
        "several items at once would make the same copy: remove up to from the loop"
    );
}

#[test]
fn a_folder_of_two_nodes_is_chosen_by_name() {
    let mut ops = workshop();
    ops.extend(copying("docs"));
    let phrases = Phrases::new(&ops).unwrap();
    let source = |using: &str| {
        format!(
            "Program p\n\nCopy src/{using}, into work\nCompare {{work}} with src/{using}, into patch\nReturn patch\n"
        )
    };
    let error = grusmi_lang::compile(&source(""), &phrases).unwrap_err();
    assert_eq!(
        error.message,
        "fs and docs offer this action: choose one with , using fs or , using docs"
    );
    let program = grusmi_lang::compile(&source(", using docs"), &phrases).unwrap();
    assert_eq!(
        program.can_text(),
        ["docs.compare in src/", "docs.copy in src/"]
    );
}

#[test]
fn the_folder_can_be_chosen_by_a_file_name() {
    let source = "Program p\nInput name: a file name\n\nCopy projects/{name}/, into work\nCompare {work} with projects/{name}/, into patch\nReturn patch\n";
    let program = compile(source).unwrap();
    assert_eq!(
        program.can_text(),
        ["fs.compare in projects/", "fs.copy in projects/"]
    );
}

#[test]
fn a_copy_that_only_an_agent_uses_is_used() {
    let program = "Program p\n\nCopy src/, into work\nAgent using work, up to 5 actions:\n  Look.\nReturn \"done\"\n";
    assert_eq!(compile(program).err(), None);
}

fn agent_on(resources: &str) -> Result<Vec<String>, CompileError> {
    let program = with_a_copy(&format!(
        "Copy lib/, into other\nAgent using {resources}, up to 5 actions, into notes:\n  Fix {{issue}}.\nCompare {{work}} with src/, into patch\nCompare {{other}} with lib/, into rest\nExplain {{notes}}, {{patch}} and {{rest}}"
    ))?;
    let Step::Agent { can, reads, .. } = &program.body[2] else {
        panic!("not an agent")
    };
    assert_eq!(reads, &["issue"]);
    Ok(can.iter().map(ToString::to_string).collect())
}

#[test]
fn an_agent_observes_or_changes_a_copy_and_nothing_else() {
    for (resources, expected) in [
        ("work", vec!["copy.list in work/", "copy.read in work/"]),
        (
            "work to change",
            vec![
                "copy.list in work/",
                "copy.read in work/",
                "copy.write in work/",
            ],
        ),
        (
            "work, other to change",
            vec![
                "copy.list in other/",
                "copy.list in work/",
                "copy.read in other/",
                "copy.read in work/",
                "copy.write in other/",
            ],
        ),
        ("src/", vec!["fs.list in src/", "fs.read in src/"]),
    ] {
        assert_eq!(agent_on(resources).unwrap(), expected, "{resources}");
    }
}

#[test]
fn a_copy_is_named_as_it_was_made() {
    for (resources, expected) in [
        ("work/", "work is a copy: write it without /"),
        ("work to run", "work has no mode run; it has change"),
        (
            "copy",
            "copy is not a node here; there are fs, http and mail, and a folder ends with /",
        ),
        (
            "{work}",
            "write the whole resource `{work}`: a variable cannot choose what an agent uses",
        ),
        ("work, work to change", "work is repeated"),
    ] {
        assert_eq!(agent_on(resources).unwrap_err().message, expected);
    }
}

#[test]
fn a_copy_that_shares_its_name_with_a_node_is_not_guessed() {
    let source = "Program p\n\nCopy src/, into mail\nAgent using mail, up to 5 actions:\n  Look.\nReturn \"done\"\n";
    assert_eq!(
        compile(source).unwrap_err().message,
        "mail is a copy and also a node: give the copy another name"
    );
}

#[test]
fn nobody_uses_a_copy_while_an_agent_changes_it() {
    let together = |first: &str, second: &str| {
        with_a_copy(&format!(
            "In parallel:\n  {first}\n  {second}\nTell the operator {{issue}}"
        ))
    };
    let changing = "Agent using work to change, up to 5 actions:\n    Fix it.";
    let looking = "Agent using work, up to 5 actions:\n    Look at it.";
    let comparing = "Compare {work} with src/";
    for (first, second) in [
        (changing, changing),
        (changing, looking),
        (looking, changing),
        (changing, comparing),
        (comparing, changing),
    ] {
        let error = together(first, second).unwrap_err();
        assert!(
            error.message.starts_with(
                "this branch and the one on line 6 use work, and one of them changes it"
            ),
            "{error}"
        );
    }
    assert!(together(looking, looking).is_ok());
    assert!(together(looking, comparing).is_ok());
}

#[test]
fn an_item_only_changes_its_own_copy() {
    let looped = |resources: &str| {
        compile(&format!(
            "Program p\n\nList the files in src/, as a list of file names, into files\nCopy src/, into work\nFor each file in {{files}}:\n  Agent using {resources}, up to 5 actions:\n    Fix {{file}}.\nReturn \"done\"\n"
        ))
    };
    assert_eq!(looped("work").err(), None);
    assert_eq!(
        looped("work to change").unwrap_err().message,
        "work already exists outside the loop and an item cannot change it: copy the folder inside the loop"
    );
}

#[test]
fn a_copy_is_compared_with_the_folder_it_comes_from() {
    let program = with_a_copy("Compare {work} with src, into patch\nTell the operator {patch}");
    assert!(program.is_ok(), "{program:?}");
    assert_eq!(
        problem("Compare {work} with lib/, into patch\nTell the operator {patch}"),
        (
            5,
            "work is a copy of src/ of fs, not of lib/ of fs: compare it with the folder it comes from"
                .to_owned()
        )
    );
}

#[test]
fn a_folder_chosen_while_running_is_checked_while_running() {
    let compared = |folder: &str| {
        compile(&format!(
            "Program fixer\nInput one: a file name\nInput two: a file name\n\nCopy apps/{{one}}/, into work\nCompare {{work}} with {folder}, into patch\nTell the operator {{patch}}\nReturn two\n"
        ))
    };
    for folder in ["apps/{one}/", "apps/{two}/"] {
        assert!(compared(folder).is_ok(), "{:?}", compared(folder));
    }
}

#[test]
fn comparing_texts_is_still_asked_to_a_model() {
    let program =
        with_a_copy("Compare {issue} with the last one, into view\nTell the operator {view}\nCompare {work} with src/, into patch\nTell the operator {patch}")
            .unwrap();
    assert!(matches!(program.body[1], Step::Instruct { .. }));
    assert!(matches!(program.body[3], Step::Act { .. }));
}
