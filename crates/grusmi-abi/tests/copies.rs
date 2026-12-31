use grusmi_abi::Schema;
use grusmi_abi::copies::{changed_copies, copy_scope, used_copies};
use grusmi_abi::exe::{Capability, Scope, is_file_op, takes_a_folder};
use serde_json::json;

fn capability(text: &str) -> Capability {
    text.parse().unwrap()
}

#[test]
fn a_copy_is_a_type_of_its_own() {
    assert_eq!(Schema::Resource.describe(), "a copy of a folder");
    let written = serde_json::to_value(Schema::Resource).unwrap();
    assert_eq!(written, json!({ "type": "string", "title": "resource" }));
    let read: Schema = serde_json::from_value(written.clone()).unwrap();
    assert_eq!(read, Schema::Resource);
    for schema in [
        json!({ "type": "array", "items": written }),
        json!({
            "type": "object",
            "title": "holder",
            "properties": { "inside": written },
            "required": ["inside"],
            "additionalProperties": false
        }),
    ] {
        assert!(
            serde_json::from_value::<Schema>(schema.clone()).is_err(),
            "{schema}"
        );
    }
}

#[test]
fn a_copy_is_only_known_by_its_name() {
    assert_eq!(Schema::Resource.accept(&json!("work")), Ok(json!("work")));
    for name in ["../other", "work/", "/etc", "", "Work", ".work", "a b"] {
        assert_eq!(
            Schema::Resource.accept(&json!(name)),
            Err("the result must be a copy of a folder".to_owned()),
            "{name}"
        );
    }
}

#[test]
fn a_folder_is_copied_and_compared_inside_a_scope() {
    for op in ["fs.copy", "docs.compare"] {
        assert!(is_file_op(op) && takes_a_folder(op), "{op}");
        assert_eq!(
            capability(&format!("{op} in src/")).to_string(),
            format!("{op} in src/")
        );
    }
    assert!(takes_a_folder("fs.list"));
    assert!(!takes_a_folder("fs.read"));
    assert!(!takes_a_folder("run.compare"));
    assert!(!is_file_op("run.compare"));
}

#[test]
fn a_capability_tells_which_copy_it_reaches() {
    let can = [
        "copy.read in work/",
        "copy.write in draft/",
        "fs.read in src/",
        "run.tests in work/",
        "run.compare",
    ]
    .map(capability);
    let used: Vec<&str> = used_copies(&can).collect();
    assert_eq!(used, ["work", "draft", "work"]);
    let changed: Vec<&str> = changed_copies(&can).collect();
    assert_eq!(changed, ["draft"]);
    assert_eq!(copy_scope("work"), Scope::Path("work/".to_owned()));
}
