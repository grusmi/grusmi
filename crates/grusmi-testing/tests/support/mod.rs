#![allow(dead_code)]

use grusmi_abi::Executable;
use grusmi_testing::{CaseFile, Problem, check_with};
use grusmi_testkit::{compile_granting, compile_with_tools};

pub const VISIT: &str = "Program visit
Can fs.read in inbox/, fs.write in notes/
Input file (public): name of the note to read

Open the file named {file} in inbox/ and tell who visits and why, into visit
Decide what visits, according to {visit}: company or person, into kind
Write a two-line summary of {visit}, with its {kind}, to notes/summary.txt and return it, into summary
Return summary
";

pub const EXAMPLE: &str = r#"[nodes.fs]
confidential = false

[[case]]
name = "a company visit is summarized"
inputs = { file = "visit.txt" }

[case.files.fs]
"inbox/visit.txt" = "Ana, from Acme, comes to sign the contract"

[[case.reply]]
step = "Open the file"
calls = [{ op = "fs.read", path = "inbox/visit.txt" }]

[[case.reply]]
step = "Open the file"
result = "Ana signs the contract"

[[case.reply]]
step = "Decide what visits"
result = "company"

[[case.reply]]
step = "Write a two-line summary"
calls = [{ op = "fs.write", path = "summary.txt", content = "Acme" }]

[[case.reply]]
step = "Write a two-line summary"
result = "Acme: Ana"
despite = ["fs.write summary.txt"]

[case.expect]
status = "done"
output = "Acme: Ana"
calls = ["fs.read inbox/visit.txt"]
blocked = ["fs.write summary.txt"]
"#;

pub fn program(source: &str) -> Executable {
    compile_with_tools(source)
}

pub fn check(source: &str, file: Option<&CaseFile>) -> Vec<Problem> {
    check_with(compile_granting, source, file)
}

pub fn cases(text: &str) -> CaseFile {
    CaseFile::parse(text).expect("the case file is correct")
}
