use std::collections::BTreeMap;

use grusmi_abi::Confidentiality;
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_lang::Phrases;
use serde_json::json;

fn reading(name: &str, phrase: &str) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        description: "Read a file".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: false,
        class: OpClass::Observe,
        mode: None,
        destinations: vec!["path".to_owned()],
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

#[test]
fn the_kernel_has_its_own_verbs() {
    assert_eq!(
        Phrases::builtin().verbs(),
        BTreeMap::from([
            ("Ask", vec!["sys_request_human"]),
            ("Tell", vec!["sys_tell"]),
        ])
    );
}

#[test]
fn the_operations_of_a_driver_add_their_verbs() {
    let ops = [
        reading("fs.read", "Read {path}"),
        reading("notes.read", "Read {path}"),
    ];
    assert_eq!(
        Phrases::new(&ops).unwrap().verbs()["Read"],
        ["fs.read", "notes.read"]
    );
}

#[test]
fn a_wrong_phrase_has_no_table() {
    assert_eq!(
        Phrases::new(&[reading("fs.read", "Read {file}")]).unwrap_err(),
        "the phrase `Read {file}` of `fs.read` has a hole {file} that is not a parameter"
    );
}
