mod support;

use std::os::unix::fs::PermissionsExt;

use grusmi_abi::Confidentiality;
use grusmi_abi::device::{DriverClass, Manifest};
use grusmi_abi::exe::EMPTY_FOLDER;
use grusmi_devices::{FileDriver, prefixed_files_manifest};
use grusmi_hal::{DeviceDriver, Driver, DriverError};
use serde_json::json;
use support::{Invoke, call, scoped_call};
use tempfile::TempDir;

fn driver(dir: &TempDir, confidential: bool) -> FileDriver {
    FileDriver::new(dir.path(), confidential).unwrap()
}

#[tokio::test]
async fn read_write_and_list_inside_the_root() {
    let dir = TempDir::new().unwrap();
    let files = driver(&dir, true);
    let written = files
        .invoke(
            "fs.write",
            &json!({ "path": "notes/a.txt", "content": "hello" }),
        )
        .await
        .unwrap();
    assert_eq!(written, "wrote 5 bytes to notes/a.txt");
    let read = files
        .invoke("fs.read", &json!({ "path": "notes/a.txt" }))
        .await
        .unwrap();
    assert_eq!(read, "hello");
    std::fs::write(dir.path().join("top.txt"), "x").unwrap();
    let root = files.invoke("fs.list", &json!({})).await.unwrap();
    assert_eq!(root, "notes/\ntop.txt");
    let nested = files
        .invoke("fs.list", &json!({ "path": "notes" }))
        .await
        .unwrap();
    assert_eq!(nested, "a.txt");
}

#[tokio::test]
async fn an_empty_folder_and_a_file_called_empty_are_told_apart() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir(dir.path().join("inbox")).unwrap();
    let files = driver(&dir, true);
    let list = || call("fs.list", &json!({ "path": "inbox" }));
    let nothing = files.call(&list()).await.unwrap();
    assert_eq!(nothing, EMPTY_FOLDER);
    for name in ["(empty)", "empty"] {
        std::fs::write(dir.path().join("inbox").join(name), "x").unwrap();
        let listed = files.call(&list()).await.unwrap();
        assert_eq!(listed, name);
        assert_ne!(listed, nothing);
        std::fs::remove_file(dir.path().join("inbox").join(name)).unwrap();
    }
}

#[tokio::test]
async fn a_name_with_a_line_break_cannot_be_listed() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a\nb.txt"), "x").unwrap();
    std::fs::write(dir.path().join("c.txt"), "x").unwrap();
    let listed = driver(&dir, true).call(&call("fs.list", &json!({}))).await;
    let reason = "the name \"a\\nb.txt\" has a line break and cannot be listed: rename the file";
    assert_eq!(
        listed,
        Err(DriverError::Permanent {
            reason: reason.to_owned()
        })
    );
}

#[tokio::test]
async fn bad_arguments_are_errors() {
    let dir = TempDir::new().unwrap();
    let files = driver(&dir, true);
    assert_eq!(
        files.invoke("fs.read", &json!({})).await.unwrap_err(),
        "missing argument `path`"
    );
    assert_eq!(
        files
            .invoke("fs.write", &json!({ "path": "a" }))
            .await
            .unwrap_err(),
        "missing argument `content`"
    );
    assert!(
        files
            .invoke("fs.read", &json!({ "_raw": "{oops" }))
            .await
            .unwrap_err()
            .contains("malformed")
    );
    assert!(
        files
            .invoke("fs.nope", &json!({}))
            .await
            .unwrap_err()
            .contains("fs.nope")
    );
}

fn flags(manifest: &Manifest) -> Vec<(String, bool, bool)> {
    manifest
        .ops
        .iter()
        .map(|op| {
            (
                op.name.clone(),
                op.confidentiality == Confidentiality::Confidential,
                op.exports,
            )
        })
        .collect()
}

#[test]
fn the_files_driver_can_be_public() {
    let dir = TempDir::new().unwrap();
    let secret = driver(&dir, true).describe();
    let public = driver(&dir, false).describe();
    assert_eq!(secret.driver, "files");
    assert_eq!(
        flags(&secret),
        vec![
            ("fs.read".to_owned(), true, false),
            ("fs.write".to_owned(), false, false),
            ("fs.list".to_owned(), true, false),
            ("fs.copy".to_owned(), true, false),
            ("fs.compare".to_owned(), true, false),
        ]
    );
    assert_eq!(
        flags(&public),
        vec![
            ("fs.read".to_owned(), false, false),
            ("fs.write".to_owned(), false, false),
            ("fs.list".to_owned(), false, false),
            ("fs.copy".to_owned(), false, false),
            ("fs.compare".to_owned(), false, false),
        ]
    );
    assert_ne!(secret.digest(), public.digest());
}

#[test]
fn only_writing_has_effects() {
    let dir = TempDir::new().unwrap();
    let manifest = driver(&dir, true).describe();
    let effects: Vec<(String, bool)> = manifest
        .ops
        .iter()
        .map(|op| (op.name.clone(), op.effects))
        .collect();
    assert_eq!(
        effects,
        vec![
            ("fs.read".to_owned(), false),
            ("fs.write".to_owned(), true),
            ("fs.list".to_owned(), false),
            ("fs.copy".to_owned(), false),
            ("fs.compare".to_owned(), false),
        ]
    );
}

#[test]
fn the_files_driver_declares_the_device_class_and_revision_one() {
    let dir = TempDir::new().unwrap();
    let manifest = driver(&dir, true).describe();
    assert_eq!(manifest.class, DriverClass::Device);
    assert_eq!(manifest.abi, vec![1]);
}

#[test]
fn a_missing_root_is_refused() {
    let dir = TempDir::new().unwrap();
    assert!(FileDriver::new(&dir.path().join("nope"), true).is_err());
}

#[tokio::test]
async fn an_unknown_operation_is_a_typed_error() {
    let dir = TempDir::new().unwrap();
    let error = driver(&dir, true)
        .call(&call("fs.nope", &json!({})))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        DriverError::UnknownOperation {
            op: "fs.nope".to_owned()
        }
    );
}

#[tokio::test]
async fn an_empty_scope_means_the_whole_root() {
    let dir = TempDir::new().unwrap();
    let files = driver(&dir, true);
    let sent = scoped_call(
        "fs.write",
        &json!({ "path": "anywhere/a.txt", "content": "x" }),
        &[],
    );
    assert_eq!(
        files.call(&sent).await,
        Ok("wrote 1 bytes to anywhere/a.txt".to_owned())
    );
}

#[test]
fn the_files_driver_announces_the_scope_and_images_flags() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        driver(&dir, true).describe().flags,
        ["scope".to_owned(), "images".to_owned()]
    );
}

fn set_acl(entries: &str, path: &std::path::Path) -> bool {
    let set = std::process::Command::new("setfacl")
        .args(["-m", entries])
        .arg(path)
        .status();
    let done = set.is_ok_and(|status| status.success());
    if !done {
        eprintln!("setfacl is not available: the ACL was not checked");
    }
    done
}

fn acl(path: &std::path::Path) -> String {
    let listed = std::process::Command::new("getfacl")
        .args(["-c", "-p", "-n"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8(listed.stdout).unwrap()
}

#[tokio::test]
async fn replacing_a_file_keeps_its_acl_and_not_the_one_of_the_folder() {
    let dir = TempDir::new().unwrap();
    let (named, private) = (dir.path().join("named.txt"), dir.path().join("private.txt"));
    for path in [&named, &private] {
        std::fs::write(path, "old").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    if !set_acl("u:4242:rw", &named) || !set_acl("d:u:4343:rwx,d:g::rwx,d:o::r", dir.path()) {
        return;
    }
    let before = (acl(&named), acl(&private));
    let files = driver(&dir, true);
    for path in ["named.txt", "private.txt"] {
        let sent = json!({ "path": path, "content": "new" });
        files.invoke("fs.write", &sent).await.unwrap();
    }
    assert_eq!((acl(&named), acl(&private)), before);
    assert!(before.0.contains("user:4242:rw-") && before.0.contains("group::---"));
}

#[tokio::test]
async fn replacing_an_own_file_keeps_its_mode() {
    let dir = TempDir::new().unwrap();
    let note = dir.path().join("note.txt");
    std::fs::write(&note, "old").unwrap();
    std::fs::set_permissions(&note, std::fs::Permissions::from_mode(0o600)).unwrap();
    driver(&dir, true)
        .invoke("fs.write", &json!({ "path": "note.txt", "content": "new" }))
        .await
        .unwrap();
    let mode = std::fs::metadata(&note).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn a_file_is_read_whole_or_not_at_all() {
    let dir = TempDir::new().unwrap();
    let limit = 1024 * 1024;
    let read = async |size: usize| {
        std::fs::write(dir.path().join("big.txt"), "x".repeat(size)).unwrap();
        driver(&dir, true)
            .invoke("fs.read", &json!({ "path": "big.txt" }))
            .await
    };
    assert_eq!(read(limit).await.unwrap().len(), limit);
    assert_eq!(
        read(limit + 1).await.unwrap_err(),
        "`big.txt` is larger than 1 MiB"
    );
}

#[test]
fn the_files_driver_declares_its_phrases() {
    let manifest = prefixed_files_manifest("notes", true);
    assert_eq!(manifest.check(), Ok(()));
    let phrases: Vec<(&str, &[String])> = manifest
        .ops
        .iter()
        .map(|op| (op.name.as_str(), op.phrases.as_slice()))
        .collect();
    assert_eq!(
        phrases,
        [
            ("notes.read", ["Read {path}".to_owned()].as_slice()),
            (
                "notes.write",
                ["Save {content} to {path}".to_owned()].as_slice()
            ),
            (
                "notes.list",
                ["List the files in {path}".to_owned()].as_slice()
            ),
            ("notes.copy", ["Copy {path}".to_owned()].as_slice()),
            (
                "notes.compare",
                ["Compare {copy} with {path}".to_owned()].as_slice()
            ),
        ]
    );
}

#[test]
fn only_writing_a_file_needs_the_mode_that_changes() {
    let modes: Vec<(String, Option<String>)> = prefixed_files_manifest("notes", true)
        .ops
        .into_iter()
        .map(|op| (op.name, op.mode))
        .collect();
    assert_eq!(
        modes,
        [
            ("notes.read".to_owned(), None),
            ("notes.write".to_owned(), Some("change".to_owned())),
            ("notes.list".to_owned(), None),
            ("notes.copy".to_owned(), None),
            ("notes.compare".to_owned(), None),
        ]
    );
}
