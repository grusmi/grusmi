use std::fs;
use std::path::Path;

use grusmi_package::Project;

fn read(file: &str) -> String {
    let template = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contrib/driver-template");
    fs::read_to_string(template.join(file)).unwrap()
}

#[test]
fn the_template_uses_the_version_of_this_repository() {
    let version = env!("CARGO_PKG_VERSION");
    let manifest = read("Cargo.toml");
    let dependencies = manifest.matches("github.com/grusmi/grusmi").count();
    let tagged = format!("tag = \"v{version}\"");
    assert_eq!(manifest.matches(&tagged).count(), dependencies);
    let release = read(".github/workflows/release.yml");
    assert!(release.contains(&format!("GRUSMI_VERSION: {version}\n")));
}

#[test]
fn the_template_is_a_package_that_waits_for_its_owner() {
    let project = Project::read(&read("package.toml")).unwrap();
    for file in ["node.toml", "src/lib.rs", "README.md"] {
        assert!(read(file).contains(&project.name), "{file}");
    }
}
