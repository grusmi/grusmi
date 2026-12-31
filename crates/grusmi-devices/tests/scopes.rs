mod support;

use std::os::unix::fs::{PermissionsExt, symlink};

use grusmi_hal::DriverError;
use serde_json::json;
use support::{Invoke, Place, call, scoped_call};
use tempfile::TempDir;

macro_rules! in_every_place {
    ($($name:ident)*) => {
        mod in_a_node {
            $(#[tokio::test]
            async fn $name() {
                super::$name(super::Place::node()).await;
            })*
        }

        mod in_a_copy {
            $(#[tokio::test]
            async fn $name() {
                super::$name(super::Place::copy()).await;
            })*
        }
    };
}

in_every_place! {
    a_write_inside_the_scope_succeeds
    a_write_outside_the_scope_is_out_of_scope
    a_symlink_inside_the_scope_pointing_outside_it_is_out_of_scope
    parent_segments_cannot_leave_the_scope
    a_folder_scope_does_not_match_a_sibling_with_the_same_prefix
    a_file_scope_matches_only_that_file
    any_of_several_scopes_admits_a_path
    resolve_names_the_path_inside_the_root_without_touching_it
    a_hard_link_inside_the_scope_is_refused
    a_write_replaces_the_file_instead_of_writing_through_a_hard_link
    a_symlink_that_leaves_the_root_is_out_of_scope_with_and_without_a_scope
    a_path_that_leaves_the_node_is_rejected
    the_git_folder_is_rejected
    a_dangling_symlink_never_creates_a_file_outside
    paths_cannot_escape_the_root
    a_missing_file_is_an_error_and_not_a_refusal
    a_file_that_is_not_text_is_not_read
    a_write_keeps_the_permissions_of_the_file_it_replaces
}

fn out_of_scope(op: &str, target: &str) -> Result<String, DriverError> {
    Err(DriverError::OutOfScope {
        op: op.to_owned(),
        target: target.to_owned(),
    })
}

fn hard_link_a_secret(place: &Place) {
    std::fs::create_dir_all(place.path().join("reports")).unwrap();
    std::fs::create_dir_all(place.path().join("secret")).unwrap();
    std::fs::write(place.path().join("secret/key.txt"), "TOPSECRET").unwrap();
    std::fs::hard_link(
        place.path().join("secret/key.txt"),
        place.path().join("reports/key.txt"),
    )
    .unwrap();
}

async fn a_write_inside_the_scope_succeeds(place: Place) {
    let files = &place.driver;
    let sent = scoped_call(
        &place.op("write"),
        &json!({ "path": "reports/2026/a.txt", "content": "hi" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&sent).await,
        Ok("wrote 2 bytes to reports/2026/a.txt".to_owned())
    );
    let listed = scoped_call(
        &place.op("list"),
        &json!({ "path": "reports" }),
        &["in reports/"],
    );
    assert_eq!(files.call(&listed).await, Ok("2026/".to_owned()));
}

async fn a_write_outside_the_scope_is_out_of_scope(place: Place) {
    let files = &place.driver;
    let sent = scoped_call(
        &place.op("write"),
        &json!({ "path": "secret.txt", "content": "x" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&sent).await,
        out_of_scope(&place.op("write"), "secret.txt")
    );
    assert!(!place.path().join("secret.txt").exists());
    let listed = scoped_call(&place.op("list"), &json!({}), &["in reports/"]);
    assert_eq!(
        files.call(&listed).await,
        out_of_scope(&place.op("list"), ".")
    );
}

async fn a_symlink_inside_the_scope_pointing_outside_it_is_out_of_scope(place: Place) {
    std::fs::create_dir_all(place.path().join("reports")).unwrap();
    std::fs::create_dir_all(place.path().join("private")).unwrap();
    std::fs::write(place.path().join("private/secret.txt"), "secret").unwrap();
    symlink("../private", place.path().join("reports/link")).unwrap();
    symlink("../private/secret.txt", place.path().join("reports/file")).unwrap();
    let files = &place.driver;
    let read = scoped_call(
        &place.op("read"),
        &json!({ "path": "reports/link/secret.txt" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&read).await,
        out_of_scope(&place.op("read"), "private/secret.txt")
    );
    let written = scoped_call(
        &place.op("write"),
        &json!({ "path": "reports/link/new.txt", "content": "x" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&written).await,
        out_of_scope(&place.op("write"), "private/new.txt")
    );
    assert!(!place.path().join("private/new.txt").exists());
    let overwritten = scoped_call(
        &place.op("write"),
        &json!({ "path": "reports/file", "content": "x" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&overwritten).await,
        out_of_scope(&place.op("write"), "private/secret.txt")
    );
    assert_eq!(
        std::fs::read_to_string(place.path().join("private/secret.txt")).unwrap(),
        "secret"
    );
}

async fn parent_segments_cannot_leave_the_scope(place: Place) {
    std::fs::create_dir_all(place.path().join("reports")).unwrap();
    let files = &place.driver;
    let sent = scoped_call(
        &place.op("write"),
        &json!({ "path": "reports/../secret.txt", "content": "x" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&sent).await,
        out_of_scope(&place.op("write"), "secret.txt")
    );
    let bare = scoped_call(
        &place.op("write"),
        &json!({ "path": "reports", "content": "x" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&bare).await,
        out_of_scope(&place.op("write"), "reports")
    );
    std::fs::remove_dir(place.path().join("reports")).unwrap();
    assert_eq!(
        files.call(&bare).await,
        out_of_scope(&place.op("write"), "reports")
    );
    assert!(!place.path().join("reports").exists());
}

async fn a_folder_scope_does_not_match_a_sibling_with_the_same_prefix(place: Place) {
    let files = &place.driver;
    let sent = scoped_call(
        &place.op("write"),
        &json!({ "path": "reportsX/a.txt", "content": "x" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&sent).await,
        out_of_scope(&place.op("write"), "reportsX/a.txt")
    );
    assert!(!place.path().join("reportsX").exists());
}

async fn a_file_scope_matches_only_that_file(place: Place) {
    std::fs::write(place.path().join("welcome.txt"), "hello").unwrap();
    std::fs::write(place.path().join("welcome.txt.bak"), "old").unwrap();
    let files = &place.driver;
    let read = scoped_call(
        &place.op("read"),
        &json!({ "path": "welcome.txt" }),
        &["in welcome.txt"],
    );
    assert_eq!(files.call(&read).await, Ok("hello".to_owned()));
    for path in ["welcome.txt.bak", "welcome.txt/x", "other.txt"] {
        let read = scoped_call(
            &place.op("read"),
            &json!({ "path": path }),
            &["in welcome.txt"],
        );
        assert_eq!(
            files.call(&read).await,
            out_of_scope(&place.op("read"), path),
            "{path}"
        );
    }
}

async fn any_of_several_scopes_admits_a_path(place: Place) {
    std::fs::create_dir_all(place.path().join("b")).unwrap();
    std::fs::write(place.path().join("b/x.txt"), "x").unwrap();
    let files = &place.driver;
    let read = scoped_call(
        &place.op("read"),
        &json!({ "path": "b/x.txt" }),
        &["in a/", "in b/"],
    );
    assert_eq!(files.call(&read).await, Ok("x".to_owned()));
}

async fn resolve_names_the_path_inside_the_root_without_touching_it(place: Place) {
    std::fs::create_dir_all(place.path().join("private")).unwrap();
    std::fs::create_dir_all(place.path().join(".git")).unwrap();
    symlink("private", place.path().join("link")).unwrap();
    symlink("/etc", place.path().join("escape")).unwrap();
    symlink(".git", place.path().join("repo")).unwrap();
    symlink("nowhere", place.path().join("dangling")).unwrap();
    let files = &place.driver;
    for (op, path, expected) in [
        (&place.op("read"), "link/a.txt", Some("private/a.txt")),
        (&place.op("write"), "./new/b.txt", Some("new/b.txt")),
        (&place.op("write"), "private/../b.txt", Some("b.txt")),
        (&place.op("list"), ".", Some("")),
        (&"http.get".to_owned(), "link/a.txt", None),
    ] {
        let resolved = files.resolve(op, &json!({ "path": path })).await;
        assert_eq!(resolved, Ok(expected.map(str::to_owned)), "{op} {path}");
    }
    assert!(!place.path().join("private/a.txt").exists());
    for (path, reason) in [
        ("missing/../b.txt", "cannot be resolved"),
        ("dangling/b.txt", "No such file"),
        ("../outside", "leaves the root"),
        ("/etc/passwd", "relative to the root"),
        ("escape/passwd", "leaves the root"),
        ("repo/config", "inside .git"),
    ] {
        let resolved = files
            .resolve(&place.op("read"), &json!({ "path": path }))
            .await;
        assert!(
            matches!(&resolved, Err(DriverError::Permanent { reason: said }) if said.contains(reason)),
            "{path}: {resolved:?}"
        );
    }
}

async fn a_hard_link_inside_the_scope_is_refused(place: Place) {
    hard_link_a_secret(&place);
    let files = &place.driver;
    let read = scoped_call(
        &place.op("read"),
        &json!({ "path": "reports/key.txt" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&read).await,
        out_of_scope(&place.op("read"), "reports/key.txt")
    );
    let written = scoped_call(
        &place.op("write"),
        &json!({ "path": "reports/key.txt", "content": "OWNED" }),
        &["in reports/"],
    );
    assert_eq!(
        files.call(&written).await,
        out_of_scope(&place.op("write"), "reports/key.txt")
    );
    assert_eq!(
        std::fs::read_to_string(place.path().join("secret/key.txt")).unwrap(),
        "TOPSECRET"
    );
}

async fn a_write_replaces_the_file_instead_of_writing_through_a_hard_link(place: Place) {
    hard_link_a_secret(&place);
    let files = &place.driver;
    let written = files
        .invoke(
            &place.op("write"),
            &json!({ "path": "reports/key.txt", "content": "OWNED" }),
        )
        .await;
    assert_eq!(written, Ok("wrote 5 bytes to reports/key.txt".to_owned()));
    assert_eq!(
        std::fs::read_to_string(place.path().join("reports/key.txt")).unwrap(),
        "OWNED"
    );
    assert_eq!(
        std::fs::read_to_string(place.path().join("secret/key.txt")).unwrap(),
        "TOPSECRET"
    );
    let listed = files
        .invoke(&place.op("list"), &json!({ "path": "reports" }))
        .await
        .unwrap();
    assert_eq!(listed, "key.txt");
}

async fn a_symlink_that_leaves_the_root_is_out_of_scope_with_and_without_a_scope(place: Place) {
    let outside = TempDir::new().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    std::fs::create_dir_all(place.path().join("notes")).unwrap();
    std::fs::create_dir_all(place.path().join(".git")).unwrap();
    std::fs::write(place.path().join(".git/config"), "x").unwrap();
    symlink(
        outside.path().join("secret.txt"),
        place.path().join("notes/escape"),
    )
    .unwrap();
    symlink(place.path().join(".git"), place.path().join("notes/repo")).unwrap();
    let files = &place.driver;
    for path in ["notes/escape", "notes/repo/config"] {
        for scope in [&["in notes/"][..], &[]] {
            let sent = scoped_call(&place.op("read"), &json!({ "path": path }), scope);
            assert_eq!(
                files.call(&sent).await,
                out_of_scope(&place.op("read"), path)
            );
        }
    }
}

async fn a_path_that_leaves_the_node_is_rejected(place: Place) {
    let outside = TempDir::new().unwrap();
    std::fs::create_dir(place.path().join("src")).unwrap();
    symlink(outside.path(), place.path().join("src/escape")).unwrap();
    let files = &place.driver;
    for path in [
        "../secret.txt",
        "/etc/passwd",
        "src/escape/secret.txt",
        "src/missing/../../../x",
    ] {
        let arguments = json!({ "path": path, "content": "pwned" });
        for op in [&place.op("read"), &place.op("write"), &place.op("list")] {
            let answer = files.call(&call(op, &arguments)).await;
            assert!(
                matches!(answer, Err(DriverError::OutOfScope { .. })),
                "{op} {path}: {answer:?}"
            );
            let resolved = files.resolve(op, &arguments).await;
            assert!(
                matches!(&resolved, Err(DriverError::Permanent { .. })),
                "{op} {path}: {resolved:?}"
            );
        }
    }
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

async fn the_git_folder_is_rejected(place: Place) {
    std::fs::create_dir(place.path().join(".git")).unwrap();
    std::fs::write(place.path().join(".git/config"), "[core]").unwrap();
    symlink(".git", place.path().join("alias")).unwrap();
    let files = &place.driver;
    for path in [".git/config", "alias/config", "./.git/config"] {
        let arguments = json!({ "path": path, "content": "pwned" });
        for op in [&place.op("read"), &place.op("write")] {
            let answer = files.call(&call(op, &arguments)).await;
            assert!(
                matches!(answer, Err(DriverError::OutOfScope { .. })),
                "{op} {path}: {answer:?}"
            );
        }
    }
    let listed = files.invoke(&place.op("list"), &json!({})).await.unwrap();
    assert!(!listed.contains(".git"), "{listed}");
    let kept = std::fs::read_to_string(place.path().join(".git/config")).unwrap();
    assert_eq!(kept, "[core]");
}

async fn a_dangling_symlink_never_creates_a_file_outside(place: Place) {
    let outside = TempDir::new().unwrap();
    symlink(
        outside.path().join("new.txt"),
        place.path().join("note.txt"),
    )
    .unwrap();
    symlink(outside.path().join("folder"), place.path().join("linked")).unwrap();
    let files = &place.driver;
    for path in ["note.txt", "linked/new.txt"] {
        let arguments = json!({ "path": path, "content": "pwned" });
        let answer = files.call(&call(&place.op("write"), &arguments)).await;
        assert!(answer.is_err(), "{path}: {answer:?}");
    }
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

async fn paths_cannot_escape_the_root(place: Place) {
    let outside = TempDir::new().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    symlink(outside.path(), place.path().join("link")).unwrap();
    let files = &place.driver;
    for path in [
        "../x",
        "../secret.txt",
        "/etc/passwd",
        "link/secret.txt",
        ".git/config",
    ] {
        let read = files
            .call(&call(&place.op("read"), &json!({ "path": path })))
            .await;
        assert_eq!(read, out_of_scope(&place.op("read"), path), "{path}");
    }
    let sent = call(
        &place.op("write"),
        &json!({ "path": "./link/new.txt", "content": "x" }),
    );
    assert_eq!(
        files.call(&sent).await,
        out_of_scope(&place.op("write"), "link/new.txt")
    );
    assert!(!outside.path().join("new.txt").exists());
}

async fn a_missing_file_is_an_error_and_not_a_refusal(place: Place) {
    let read = place
        .driver
        .call(&call(&place.op("read"), &json!({ "path": "missing.txt" })))
        .await;
    assert!(
        matches!(read, Err(DriverError::Permanent { .. })),
        "{read:?}"
    );
}

async fn a_file_that_is_not_text_is_not_read(place: Place) {
    std::fs::write(
        place.path().join("blob.bin"),
        [0xff, 0xfe, b'o', b'k', 0x00],
    )
    .unwrap();
    let error = place
        .driver
        .invoke(&place.op("read"), &json!({ "path": "blob.bin" }))
        .await
        .unwrap_err();
    assert_eq!(error, "`blob.bin` is not UTF-8 text");
}

async fn a_write_keeps_the_permissions_of_the_file_it_replaces(place: Place) {
    let script = place.path().join("run.sh");
    std::fs::write(&script, "old").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
    let files = &place.driver;
    files
        .invoke(
            &place.op("write"),
            &json!({ "path": "run.sh", "content": "new" }),
        )
        .await
        .unwrap();
    let mode = std::fs::metadata(&script).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o750);
    assert_eq!(std::fs::read_to_string(&script).unwrap(), "new");
}
