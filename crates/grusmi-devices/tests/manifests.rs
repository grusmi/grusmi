use std::collections::BTreeMap;
use std::num::NonZeroU64;

use grusmi_abi::Confidentiality;
use grusmi_abi::command::{Command, CommandOn, CommandResult};
use grusmi_abi::device::OpClass;
use grusmi_devices::{
    commands_manifest, copies_manifest, files_manifest, http_manifest, prefixed_files_manifest,
};

fn command(name: &str, on: CommandOn, free: bool, protected: &[&str]) -> (String, Command) {
    let run = if free {
        Vec::new()
    } else {
        vec!["true".to_owned()]
    };
    let command = Command {
        image: format!("sha256:{}", "a".repeat(64)),
        run,
        phrase: on.phrase(name, free),
        result: CommandResult::by_default(free),
        confidential: true,
        memory_mb: NonZeroU64::new(64).unwrap(),
        seconds: NonZeroU64::new(5).unwrap(),
        on,
        protected: protected.iter().map(|path| (*path).to_owned()).collect(),
        free,
    };
    command.check(name).unwrap();
    (name.to_owned(), command)
}

#[test]
fn every_manifest_of_the_kernel_follows_the_rules_of_a_driver() {
    let commands = BTreeMap::from([
        command("sum", CommandOn::Data, false, &[]),
        command("build", CommandOn::Copy, false, &[]),
        command("tests", CommandOn::Copy, false, &["tests/"]),
        command("shell", CommandOn::Copy, true, &[]),
    ]);
    for manifest in [
        files_manifest(true),
        files_manifest(false),
        prefixed_files_manifest("docs", true),
        copies_manifest(),
        commands_manifest(&commands),
        http_manifest(),
    ] {
        assert_eq!(manifest.check(), Ok(()), "{}", manifest.driver);
        for op in &manifest.ops {
            let changes = matches!(op.class, OpClass::Change | OpClass::Emit | OpClass::Commit);
            assert_eq!(op.effects, changes, "{}", op.name);
        }
    }
}

#[test]
fn a_copy_is_taken_and_compared_only_by_its_path() {
    let manifest = files_manifest(true);
    for name in ["fs.copy", "fs.compare"] {
        let op = manifest.ops.iter().find(|op| op.name == name).unwrap();
        assert_eq!(op.destinations, ["path"], "{name}");
        assert_eq!(op.confidentiality, Confidentiality::Confidential, "{name}");
    }
}
