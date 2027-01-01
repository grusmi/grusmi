use std::fs;
use std::path::Path;

use grusmi_testing::test_program;

fn read(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(name)).unwrap()
}

#[test]
fn the_cases_of_the_program_pass_without_the_server() {
    let cases = read("cake-order.test.toml");
    let report = test_program(&read("cake-order.grus"), Some(&cases), None);
    assert_eq!(report.cases.len(), 2);
    for case in &report.cases {
        assert!(case.passed(), "{case:#?}");
    }
}
