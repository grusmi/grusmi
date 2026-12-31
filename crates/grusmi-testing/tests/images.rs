mod support;

use grusmi_abi::control::JobStatus;
use grusmi_testing::{Origin, Outcome, check, run_case};
use support::cases;

const LOOK: &str = "Program look
Input file: a photo, as a file name

Read photos/{file}, as an image, into photo
Decide what {photo} shows: box or bag, into kind
Return kind
";
const PIXEL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn case(rest: &str) -> String {
    format!("[[case]]\nname = \"one\"\ninputs = {{ file = \"a.png\" }}\n{rest}")
}

fn with_image(content: &str) -> String {
    case(&format!(
        "[case.images.fs]\n\"photos/a.png\" = \"{content}\"\n[[case.reply]]\nstep = \"Decide\"\nresult = \"box\"\n"
    ))
}

fn problems(text: &str) -> Vec<String> {
    check(LOOK, Some(&cases(text)))
        .into_iter()
        .map(|problem| {
            assert_eq!(problem.origin, Origin::CaseFile);
            problem.message
        })
        .collect()
}

fn run(text: &str) -> Outcome {
    let file = cases(text);
    let phrases = grusmi_lang::Phrases::new(&grusmi_devices::files_manifest(true).ops).unwrap();
    let program = grusmi_lang::compile(LOOK, &phrases).unwrap();
    run_case(&program, &file.nodes, &file.cases[0])
}

#[test]
fn a_case_gives_an_image_and_the_model_answers_about_it() {
    let text = with_image(PIXEL);
    assert_eq!(problems(&text), [""; 0]);
    let outcome = run(&text);
    assert_eq!(outcome.status, Some(JobStatus::Done), "{outcome:?}");
    assert_eq!(outcome.value, Some("box".into()));
    assert_eq!(outcome.calls, ["fs.read photos/a.png"]);
    assert_eq!(outcome.script_errors, [""; 0]);
}

#[test]
fn an_image_of_a_case_that_cannot_be_read_is_a_problem() {
    assert_eq!(
        problems(&with_image("not base64!")),
        ["\"photos/a.png\" is not base64"]
    );
    assert_eq!(
        problems(&with_image("aGVsbG8=")),
        ["\"photos/a.png\" is not a PNG, JPEG or WebP image"]
    );
}

#[test]
fn an_image_of_a_case_follows_the_rules_of_its_files() {
    let outside = with_image(PIXEL).replace("photos/a.png\" =", "../a.png\" =");
    assert_eq!(
        problems(&outside),
        ["\"../a.png\" must be a relative path without `.` or `..`"]
    );
    let twice = with_image(PIXEL) + "[case.files.fs]\n\"photos/a.png\" = \"text\"\n";
    assert_eq!(
        problems(&twice),
        ["\"photos/a.png\" is written as a file and as an image"]
    );
}

#[test]
fn an_image_names_the_node_of_a_program() {
    let program = LOOK.replace("Read photos/{file},", "Read photos/{file}, using docs,");
    let text = with_image(PIXEL).replace("images.fs", "images.docs");
    assert_eq!(check(&program, Some(&cases(&text))), []);
}
