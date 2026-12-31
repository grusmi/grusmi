mod support;

use grusmi_abi::{Executable, Schema, Step};
use grusmi_lang::{CompileError, Phrases};
use support::world;

const READ: &str = "Read site/{file}, using site, as an image, into photo";

fn compile(source: &str) -> Result<Executable, CompileError> {
    grusmi_lang::compile(source, &Phrases::new(&world()).unwrap())
}

fn inspect(lines: &str) -> Result<Executable, CompileError> {
    compile(&format!(
        "Program inspect\nInput file: a photo, as a file name\n\n{READ}\n{lines}\n"
    ))
}

fn problem(lines: &str) -> (u32, String) {
    let error = inspect(lines).unwrap_err();
    (error.line, error.message)
}

const ONLY_THINKING: &str =
    "photo is an image: only a step that asks a model, Decide or an agent can look at it";
const ONLY_READING: &str =
    "only Read and Fetch can bring an image: write Read <path>, as an image, into <name>";

#[test]
fn an_image_is_read_and_looked_at() {
    let program = inspect(
        "Describe {photo}, into text\nDecide what {photo} shows: box or bag, into kind\nReturn kind",
    );
    let error = program.unwrap_err();
    assert!(error.message.starts_with("text is never used"), "{error}");
    let program = inspect(
        "Describe {photo}, into words\nDecide what {photo} and {words} show: box or bag, into kind\nReturn kind",
    )
    .unwrap();
    let Step::Act { op, schema, .. } = &program.body[0] else {
        panic!("not an action")
    };
    assert_eq!((op.as_str(), schema), ("site.read", &Schema::Image));
}

#[test]
fn an_image_is_fetched() {
    let program = compile(
        "Program p\n\nFetch https://example.com/a.png, as an image, into photo\nDescribe {photo}\n",
    )
    .unwrap();
    let Step::Act { op, schema, .. } = &program.body[0] else {
        panic!("not an action")
    };
    assert_eq!((op.as_str(), schema), ("http.get", &Schema::Image));
}

#[test]
fn only_read_and_fetch_bring_an_image() {
    for line in [
        "Draw a box, as an image, into drawing",
        "List the files in site/, using site, as an image, into drawing",
        "Check the mail, as an image, into drawing",
        "Ask the operator \"a photo?\", as an image, into drawing",
    ] {
        let lines = format!("Describe {{photo}}\n{line}\nDescribe {{drawing}}");
        assert_eq!(problem(&lines), (6, ONLY_READING.to_owned()), "{line}");
    }
}

#[test]
fn an_image_cannot_leave_through_a_line_that_does_not_look() {
    for line in [
        "Save {photo} to site/copy.png, using site",
        "Tell the operator {photo}",
        "Ask the operator {photo}",
        "Return photo",
        "If photo is box:\n  Return \"yes\"",
    ] {
        assert_eq!(problem(line), (5, ONLY_THINKING.to_owned()), "{line}");
    }
}

#[test]
fn an_image_cannot_choose_a_place() {
    let (line, message) = problem("Read site/{photo}, using site, into other\nReturn other");
    assert_eq!(line, 5);
    assert!(
        message.starts_with("photo is an image and cannot choose a path"),
        "{message}"
    );
}

#[test]
fn an_input_cannot_be_an_image() {
    for input in ["a photo, as an image", "an image"] {
        let error = compile(&format!(
            "Program p\nInput photo: {input}\n\nDescribe {{photo}}\n"
        ))
        .unwrap_err();
        assert_eq!(
            (error.line, error.message.as_str()),
            (
                2,
                "input photo cannot be an image: take the name of the file and read it with Read <path>, as an image, into <name>"
            )
        );
    }
}

#[test]
fn an_image_does_not_go_inside_another_type() {
    for kind in [
        "a list of image",
        "a note with photo (image)",
        "a list of an image",
    ] {
        let error = inspect(&format!(
            "Describe {{photo}}, as {kind}, into notes\nReturn notes"
        ))
        .unwrap_err();
        assert!(error.message.contains("is not a type"), "{kind}: {error}");
    }
}

#[test]
fn an_agent_looks_at_an_image_and_brings_none() {
    let agent = |result: &str| {
        inspect(&format!(
            "Agent using https://example.com, up to 5 actions{result}, into notes:\n  Write what {{photo}} shows.\nReturn notes"
        ))
    };
    let program = agent("").unwrap();
    let Step::Agent { reads, .. } = &program.body[1] else {
        panic!("not an agent")
    };
    assert_eq!(reads, &["photo"]);
    let error = agent(", as an image").unwrap_err();
    assert_eq!((error.line, error.message.as_str()), (5, ONLY_READING));
}
