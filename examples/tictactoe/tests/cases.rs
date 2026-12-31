use std::fs;
use std::path::Path;

use grusmi_abi::device::OpClass;
use grusmi_testing::{CaseFile, test_program};
use tictactoe::game_manifest;

fn read(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(name)).unwrap()
}

#[test]
fn the_cases_of_the_program_pass_without_the_driver() {
    let report = test_program(
        &read("tictactoe.grus"),
        Some(&read("tictactoe.test.toml")),
        None,
    );
    assert_eq!(report.cases.len(), 2);
    for case in &report.cases {
        assert!(case.passed(), "{case:#?}");
    }
}

#[test]
fn the_cases_declare_the_operations_of_the_real_driver() {
    let file = CaseFile::parse(&read("tictactoe.test.toml")).unwrap();
    type Told = (String, OpClass, Option<String>, Vec<String>);
    let mut declared: Vec<Told> = file.nodes["game"]
        .ops
        .iter()
        .map(|op| {
            let name = format!("game.{}", op.name);
            (name, op.class, op.mode.clone(), op.phrases.clone())
        })
        .collect();
    let mut real: Vec<Told> = game_manifest()
        .ops
        .into_iter()
        .map(|op| (op.name, op.class, op.mode, op.phrases))
        .collect();
    declared.sort();
    real.sort();
    assert_eq!(declared, real);
}
