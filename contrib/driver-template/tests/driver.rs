use serde_json::json;
use words::{count, manifest};

#[test]
fn it_counts_words_and_says_what_is_missing() {
    assert_eq!(count(&json!({ "text": "two words" })).unwrap(), "2");
    assert_eq!(count(&json!({ "text": "" })).unwrap(), "0");
    assert!(count(&json!({})).is_err());
}

#[test]
fn the_package_and_its_node_are_of_this_driver() {
    let read = |file: &str| {
        let folder = env!("CARGO_MANIFEST_DIR");
        let text = std::fs::read_to_string(format!("{folder}/{file}")).unwrap();
        text.parse::<toml::Table>().unwrap()
    };
    let (package, node, manifest) = (read("package.toml"), read("node.toml"), manifest());
    assert_eq!(package["name"].as_str(), Some(manifest.driver.as_str()));
    assert_eq!(
        package["version"].as_integer(),
        Some(manifest.version.into())
    );
    assert_eq!(node["driver"].as_str(), Some(manifest.driver.as_str()));
    manifest.check().unwrap();
}
