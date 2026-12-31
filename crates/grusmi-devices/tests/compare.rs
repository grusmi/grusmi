mod support;

use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use grusmi_devices::{CompareError, compare_folders};
use proptest::prelude::*;
use rustix::fs::{CWD, FileType, Mode, mknodat};
use support::ROOMY;
use support::trees::{Leaf, Tree, leaves};
use tempfile::TempDir;

const NOTE: &str = "Not included: ";
const GIT: Tool = ("git", &["apply", "-"]);
const PATCH: Tool = ("patch", &["-p1", "--force", "--silent"]);

type Tool = (&'static str, &'static [&'static str]);

struct Bench {
    dir: TempDir,
}

fn compare(original: &Path, copy: &Path) -> Result<String, CompareError> {
    compare_up_to(ROOMY.max_files, original, copy)
}

fn compare_up_to(max_files: u64, original: &Path, copy: &Path) -> Result<String, CompareError> {
    let open = |folder| File::open(folder).unwrap();
    compare_folders(open(original), open(copy), max_files)
}

fn notes(diff: &str) -> Vec<&str> {
    diff.lines()
        .filter_map(|line| line.strip_prefix(NOTE))
        .collect()
}

fn subject(note: &str) -> &str {
    let subject = note.split(" changed from ").next().unwrap_or(note);
    subject.split(" are ").next().unwrap_or(subject)
}

impl Bench {
    fn new() -> Bench {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("old")).unwrap();
        fs::create_dir(dir.path().join("new")).unwrap();
        Bench { dir }
    }

    fn before(&self, path: impl AsRef<Path>) -> PathBuf {
        self.dir.path().join("old").join(path)
    }

    fn after(&self, path: impl AsRef<Path>) -> PathBuf {
        self.dir.path().join("new").join(path)
    }

    fn both(&self, path: &str, old: &str, new: &str) {
        write(&self.before(path), old);
        write(&self.after(path), new);
    }

    fn compare(&self) -> Result<String, CompareError> {
        compare(&self.before(""), &self.after(""))
    }

    fn applied(&self, tool: &str, arguments: &[&str], diff: &str) -> PathBuf {
        let folder = self.dir.path().join(format!("by-{tool}"));
        let copied = Command::new("cp")
            .arg("-a")
            .args([&self.before(""), &folder])
            .status();
        assert!(copied.unwrap().success());
        let mut child = Command::new(tool)
            .args(arguments)
            .current_dir(&folder)
            .env("GIT_CEILING_DIRECTORIES", self.dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(diff.as_bytes()).unwrap();
        drop(input);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{tool}: {}{}\n{diff}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        folder
    }

    fn applies(&self) -> String {
        self.applies_with(&[GIT, PATCH])
    }

    fn applies_with(&self, tools: &[Tool]) -> String {
        let diff = self.compare().unwrap();
        assert_eq!(notes(&diff), Vec::<&str>::new());
        for (tool, arguments) in tools {
            let folder = self.applied(tool, arguments, &diff);
            assert_eq!(leaves(&folder), leaves(&self.after("")), "{tool}\n{diff}");
        }
        diff
    }

    fn applies_but_for(&self, expected: &[&str]) -> String {
        let diff = self.compare().unwrap();
        assert_eq!(notes(&diff), expected);
        self.leaves_only_notes(&diff, &[GIT, PATCH]);
        diff
    }

    fn leaves_only_notes(&self, diff: &str, tools: &[Tool]) {
        let told: Vec<&str> = notes(diff).into_iter().map(subject).collect();
        for (tool, arguments) in tools {
            let folder = self.applied(tool, arguments, diff);
            let left = compare(&folder, &self.after("")).unwrap();
            assert!(!left.contains("diff --git"), "{tool}\n{diff}\n---\n{left}");
            assert!(
                notes(&left)
                    .iter()
                    .all(|note| told.contains(&subject(note))),
                "{tool}\n{diff}\n---\n{left}"
            );
        }
    }
}

fn write(path: &Path, content: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

#[test]
fn two_equal_folders_have_no_difference() {
    let bench = Bench::new();
    bench.both("a/b.txt", "same\n", "same\n");
    bench.both("bin", "\0\u{1}", "\0\u{1}");
    symlink("a", bench.before("link")).unwrap();
    symlink("a", bench.after("link")).unwrap();
    fs::create_dir(bench.before("bare")).unwrap();
    fs::create_dir(bench.after("bare")).unwrap();
    assert_eq!(bench.compare(), Ok(String::new()));
}

#[test]
fn a_changed_line_is_shown_with_what_surrounds_it() {
    let bench = Bench::new();
    let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
    bench.both("src/a.txt", old, &old.replace('5', "five"));
    assert_eq!(
        bench.applies(),
        "diff --git a/src/a.txt b/src/a.txt\n\
         --- a/src/a.txt\n\
         +++ b/src/a.txt\n\
         @@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n"
    );
}

#[test]
fn changes_far_apart_are_told_apart_and_near_ones_together() {
    let bench = Bench::new();
    let lines = |changed: &[u32]| -> String {
        (1..=60)
            .map(|line| {
                let mark = if changed.contains(&line) { "!" } else { "" };
                format!("line {line}{mark}\n")
            })
            .collect()
    };
    bench.both("a.txt", &lines(&[]), &lines(&[1, 5, 12, 19, 27, 60]));
    let diff = bench.applies();
    let headers: Vec<&str> = diff.lines().filter(|line| line.starts_with("@@")).collect();
    assert_eq!(
        headers,
        [
            "@@ -1,22 +1,22 @@",
            "@@ -24,7 +24,7 @@",
            "@@ -57,4 +57,4 @@"
        ]
    );
}

#[test]
fn files_come_in_the_order_of_their_paths() {
    let bench = Bench::new();
    for path in ["a/z.txt", "a.txt", "a-b.txt", "b.txt", "Z.txt", "é.txt"] {
        write(&bench.after(path), "x\n");
    }
    let diff = bench.applies();
    let paths: Vec<&str> = diff
        .lines()
        .filter_map(|line| line.strip_prefix("+++ b/"))
        .collect();
    assert_eq!(
        paths,
        ["Z.txt", "a-b.txt", "a.txt", "a/z.txt", "b.txt", "é.txt"]
    );
}

#[test]
fn a_file_without_a_last_line_end_keeps_it_that_way() {
    let bench = Bench::new();
    bench.both("both.txt", "a\nb", "a\nc");
    bench.both("gained.txt", "a\nb", "a\nb\n");
    bench.both("lost.txt", "a\nb\n", "a\nb");
    bench.both("kept.txt", "a\nb\nc", "z\nb\nc");
    write(&bench.before("removed.txt"), "a");
    write(&bench.after("added.txt"), "a");
    let diff = bench.applies();
    assert_eq!(diff.matches("\\ No newline at end of file\n").count(), 7);
}

#[test]
fn an_empty_file_comes_goes_fills_and_empties() {
    let bench = Bench::new();
    write(&bench.after("added"), "");
    write(&bench.before("removed"), "");
    bench.both("filled", "", "a\n");
    bench.both("emptied", "a\nb\n", "");
    bench.applies();
}

#[test]
fn whole_files_and_folders_come_and_go() {
    let bench = Bench::new();
    write(&bench.before("gone/deep/a.txt"), "a\nb\n");
    write(&bench.after("came/deep/a.txt"), "a\nb\n");
    write(&bench.after("run.sh"), "#!/bin/sh\n");
    set_mode(&bench.after("run.sh"), 0o755);
    let diff = bench.applies();
    assert!(diff.contains("new file mode 100755\n"));
    assert!(diff.contains("deleted file mode 100644\n"));
}

#[test]
fn a_change_of_permissions_alone_is_told() {
    let bench = Bench::new();
    for path in ["run.sh", "with space.sh", "empty", "changed.sh"] {
        bench.both(path, "", "");
        set_mode(&bench.after(path), 0o755);
    }
    write(&bench.before("changed.sh"), "a\n");
    write(&bench.after("changed.sh"), "b\n");
    let diff = bench.applies();
    assert!(diff.contains(
        "diff --git a/run.sh b/run.sh\n\
         old mode 100644\n\
         new mode 100755\n"
    ));
}

#[test]
fn permissions_a_diff_cannot_hold_are_named() {
    let bench = Bench::new();
    for (path, was, is) in [
        ("key", 0o600, 0o644),
        ("open", 0o600, 0o777),
        ("private", 0o644, 0o700),
        ("runs", 0o600, 0o700),
        ("setuid", 0o755, 0o4755),
        ("wide", 0o644, 0o777),
    ] {
        bench.both(path, "a\n", "b\n");
        set_mode(&bench.before(path), was);
        set_mode(&bench.after(path), is);
    }
    bench.both("folder/a", "", "");
    set_mode(&bench.after("folder"), 0o700);
    bench.both("sticky/a", "", "");
    set_mode(&bench.after("sticky"), 0o1755);
    let told = |path: &str, was: &str, is: &str| {
        format!("the permissions of {path} changed from {was} to {is}")
    };
    let expected = [
        told("folder", "755", "700"),
        told("key", "600", "644"),
        told("open", "600", "777"),
        told("private", "644", "700"),
        told("runs", "600", "700"),
        told("setuid", "755", "4755"),
        told("sticky", "755", "1755"),
        told("wide", "644", "777"),
    ];
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    bench.applies_but_for(&expected);
}

#[test]
fn what_is_added_with_permissions_a_diff_cannot_hold_says_them() {
    let bench = Bench::new();
    for (path, mode) in [("secret", 0o600), ("setgid", 0o2755), ("plain", 0o644)] {
        write(&bench.after(path), "a\n");
        set_mode(&bench.after(path), mode);
    }
    write(&bench.after("shared/a"), "a\n");
    set_mode(&bench.after("shared"), 0o1777);
    bench.applies_but_for(&[
        "the permissions of secret are 600",
        "the permissions of setgid are 2755",
        "the permissions of shared are 1777",
    ]);
}

#[test]
fn what_a_copy_cannot_keep_of_the_permissions_is_not_a_change() {
    let bench = Bench::new();
    bench.both("setuid", "a\n", "a\n");
    set_mode(&bench.before("setuid"), 0o4755);
    set_mode(&bench.after("setuid"), 0o755);
    bench.both("shared/a", "a\n", "a\n");
    set_mode(&bench.before("shared"), 0o2775);
    set_mode(&bench.after("shared"), 0o775);
    assert_eq!(bench.compare(), Ok(String::new()));
}

#[test]
fn a_strange_name_is_written_so_that_it_can_be_read_back() {
    let names: [&[u8]; 14] = [
        b"tab\there",
        b"\"quoted\"",
        b"it's",
        b"back\\slash",
        b"\\101",
        b"-dash",
        b"--- a",
        b"with space",
        b" around ",
        b"return\r",
        b"latin\xf1",
        "año 字".as_bytes(),
        "turned\u{202e}txt".as_bytes(),
        b"bell\x07\x7f",
    ];
    let bench = Bench::new();
    for name in names {
        let name = Path::new(OsStr::from_bytes(name));
        write(&bench.after("added").join(name).join("inner"), "x\n");
        write(&bench.after("added-empty").join(name), "");
        write(&bench.before("removed").join(name), "a\n");
        write(&bench.before("removed-empty").join(name), "");
        write(&bench.before("changed").join(name), "a\n");
        write(&bench.after("changed").join(name), "b\n");
        write(&bench.before("mode").join(name), "a\n");
        write(&bench.after("mode").join(name), "a\n");
        set_mode(&bench.after("mode").join(name), 0o755);
    }
    let diff = bench.applies();
    assert!(diff.contains("--- \"a/changed/tab\\there\"\n"));
    assert!(diff.contains("--- a/changed/-dash\n"));
    assert!(diff.contains("\"b/changed/latin\\361\""));
    assert!(!diff.contains('\u{202e}'));
}

#[test]
fn content_that_looks_like_a_diff_is_only_content() {
    let bench = Bench::new();
    bench.both(
        "a.txt",
        "-- a/x\n++ b/x\n@@ -1 +1 @@\ndiff --git a/x b/x\n\\ No newline\n",
        "-- a/y\n++ b/y\n@@ -1 +1 @@\n\ndiff --git a/x b/x\nBinary files a and b differ\n",
    );
    bench.both("crlf.txt", "a\r\nb\r\nc\n", "a\r\nB\r\nc\r\n");
    bench.both("return.txt", "a\rb\rc", "a\rB\rc");
    bench.both("spaces.txt", "a \n\t\n \n", "a\n \t\n\n\n\n");
    bench.applies();
}

#[test]
fn a_binary_file_is_named_and_left_out() {
    let bench = Bench::new();
    bench.both("a.txt", "a\n", "b\n");
    write(&bench.after("b-empty"), "");
    bench.both("changed.png", "\0a", "\0b");
    write(&bench.after("d-empty"), "");
    write(&bench.after("latin.txt"), b"espa\xf1a\n");
    write(&bench.before("old\nlogo.png"), "\0");
    bench.both("turned", "text\n", "\0");
    bench.both("z.txt", "a\n", "b\n");
    let diff = bench.applies_but_for(&[
        "the binary file changed.png was changed",
        "the binary file latin.txt was added",
        "the binary file \"old\\nlogo.png\" was removed",
        "the binary file turned was changed",
    ]);
    assert!(!diff.contains('\0'));
}

#[test]
fn an_empty_folder_is_named_and_left_out() {
    let bench = Bench::new();
    write(&bench.after("a.txt"), "a\n");
    fs::create_dir_all(bench.after("came/inner")).unwrap();
    fs::create_dir(bench.before("gone")).unwrap();
    fs::create_dir(bench.before("filled")).unwrap();
    write(&bench.after("filled/a"), "a\n");
    write(&bench.before("emptied/a"), "a\n");
    fs::create_dir(bench.after("emptied")).unwrap();
    bench.applies_but_for(&[
        "the empty folder came/inner was added",
        "the empty folder emptied was added",
        "the empty folder gone was removed",
    ]);
}

#[test]
fn a_link_is_told_by_its_target_and_never_followed() {
    let bench = Bench::new();
    let secret = bench.dir.path().join("secret");
    write(&secret.join("key.txt"), "TOPSECRET\n");
    let link = |target: &Path, path: PathBuf| symlink(target, path).unwrap();
    link(&secret.join("key.txt"), bench.after("added"));
    link(&secret, bench.after("folder"));
    link(Path::new("/etc/passwd"), bench.before("removed"));
    link(Path::new("a"), bench.before("turned"));
    link(Path::new("/etc/passwd"), bench.after("turned"));
    link(Path::new("two\nlines\n"), bench.after("lines"));
    let diff = bench.applies();
    assert!(diff.contains("new file mode 120000\n"));
    assert!(diff.contains("+/etc/passwd\n\\ No newline at end of file\n"));
    assert!(!diff.contains("TOPSECRET"));
    assert!(!diff.contains("root:"));
}

#[test]
fn a_file_and_a_link_can_take_the_place_of_each_other() {
    let bench = Bench::new();
    write(&bench.before("file-to-link"), "a\n");
    symlink("x", bench.after("file-to-link")).unwrap();
    symlink("x", bench.before("link-to-file")).unwrap();
    write(&bench.after("link-to-file"), "a\n");
    bench.applies();
}

#[test]
fn a_folder_that_takes_or_gives_a_place_needs_git() {
    let bench = Bench::new();
    write(&bench.before("file-to-folder"), "a\n");
    write(&bench.after("file-to-folder/a"), "a\n");
    write(&bench.before("folder-to-file/a"), "a\n");
    write(&bench.before("folder-to-file/b/c"), "a\n");
    write(&bench.after("folder-to-file"), "a\n");
    write(&bench.before("folder-to-link/a"), "a\n");
    symlink("x", bench.after("folder-to-link")).unwrap();
    bench.applies_with(&[GIT]);
}

#[test]
fn a_name_of_several_lines_needs_git_unless_it_goes_away() {
    let bench = Bench::new();
    let name = "two\n--- a/x\n+++ b/y\n";
    write(&bench.before(name), "a\n");
    write(&bench.after("z"), "a\n");
    bench.applies();
    let bench = Bench::new();
    bench.both(name, "a\n", "b\n");
    write(&bench.after("added").join(name), "a\n");
    write(&bench.after("empty").join(name), "");
    let diff = bench.applies_with(&[GIT]);
    assert!(diff.contains("--- \"a/two\\n--- a/x\\n+++ b/y\\n\"\n"));
}

#[test]
fn a_change_of_kind_that_cannot_be_applied_is_named_whole() {
    let bench = Bench::new();
    write(&bench.after("a.txt"), "a\n");
    write(&bench.before("binary-to-link"), "\0");
    symlink("x", bench.after("binary-to-link")).unwrap();
    write(&bench.before("binary-to-folder"), "\0");
    write(&bench.after("binary-to-folder/a"), "a\n");
    write(&bench.before("folder/a.txt"), "a\n");
    write(&bench.before("folder/logo.png"), "\0");
    write(&bench.after("folder"), "a\n");
    fs::create_dir(bench.before("empty")).unwrap();
    write(&bench.after("empty"), "a\n");
    write(&bench.before("text-to-binary"), "a\n");
    fs::create_dir_all(bench.after("text-to-binary")).unwrap();
    write(&bench.after("text-to-binary/logo.png"), "\0");
    bench.applies_but_for(&[
        "binary-to-folder changed from a file to a folder",
        "binary-to-link changed from a file to a link",
        "empty changed from a folder to a file",
        "folder changed from a folder to a file",
        "the binary file text-to-binary/logo.png was added",
    ]);
}

#[test]
fn a_socket_or_a_pipe_left_in_a_copy_is_named() {
    let bench = Bench::new();
    write(&bench.after("a.txt"), "a\n");
    write(&bench.before("b.txt"), "a\n");
    mknodat(CWD, bench.after("b.txt"), FileType::Fifo, Mode::RUSR, 0).unwrap();
    mknodat(CWD, bench.after("s"), FileType::Socket, Mode::RUSR, 0).unwrap();
    let diff = bench.compare().unwrap();
    assert_eq!(
        notes(&diff),
        ["the pipe b.txt was added", "the socket s was added"]
    );
    assert!(diff.contains("deleted file mode 100644\n--- a/b.txt\n"));
}

#[test]
fn a_repository_that_changed_is_named_and_not_shown() {
    let bench = Bench::new();
    write(&bench.after("a.txt"), "a\n");
    bench.both("same/.git/index", "a", "a");
    bench.both(".git/refs/heads/main", "a", "b");
    bench.both("inner/.git/hooks/run", "a", "a");
    set_mode(&bench.after("inner/.git/hooks/run"), 0o755);
    bench.both("module/.git", "gitdir: a\n", "gitdir: b\n");
    bench.both("more/.git/index", "a", "a");
    write(&bench.after("more/.git/index.lock"), "");
    bench.applies_but_for(&[
        "the repository .git was changed",
        "the repository inner/.git was changed",
        "the repository module/.git was changed",
        "the repository more/.git was changed",
    ]);
}

#[test]
fn a_repository_that_comes_goes_or_turns_into_something_else_is_named() {
    let bench = Bench::new();
    write(&bench.after("cloned/.git/index"), "a");
    write(&bench.before("gone/.git/index"), "a");
    write(&bench.after("gone/a"), "a\n");
    write(&bench.before("linked/.git/index"), "a");
    fs::create_dir(bench.after("linked")).unwrap();
    symlink("/etc", bench.after("linked/.git")).unwrap();
    write(&bench.before("replaced/.git/index"), "a");
    write(&bench.after("replaced"), "a\n");
    write(&bench.before("turned/.git/index"), "a");
    write(&bench.after("turned/.git"), "gitdir: /etc\n");
    let diff = bench.compare().unwrap();
    assert_eq!(
        notes(&diff),
        [
            "the repository cloned/.git was added",
            "the repository gone/.git was removed",
            "linked/.git changed from a folder to a link",
            "replaced changed from a folder to a file",
            "turned/.git changed from a folder to a file",
        ]
    );
}

#[test]
fn a_link_that_became_a_folder_is_named_and_the_rest_applies() {
    let bench = Bench::new();
    for side in [bench.before(""), bench.after("")] {
        write(&side.join("dir/x.txt"), "a\n");
    }
    for link in ["alias", "other"] {
        symlink("dir", bench.before(link)).unwrap();
    }
    symlink("nowhere", bench.before("dangling")).unwrap();
    write(&bench.after("alias/x.txt"), "b\n");
    write(&bench.after("dangling/y.txt"), "b\n");
    write(&bench.after("other/logo.png"), "\0");
    bench.both("a.txt", "a\n", "b\n");
    let reason = "changed from a link to a folder, which git cannot always apply";
    bench.applies_but_for(&[
        &format!("alias {reason}"),
        &format!("dangling {reason}"),
        &format!("other {reason}"),
    ]);
}

#[test]
fn a_name_that_git_refuses_is_named_and_left_out() {
    let bench = Bench::new();
    write(&bench.after("a.txt"), "a\n");
    for path in [".GIT/config", "GIT~1", ".git .", "x\\.git", ".git:x"] {
        write(&bench.after(path), "a\n");
    }
    for name in ["git~2", "gitmod~1", "GI7EBA~12", "gi7eb~10"] {
        symlink("x", bench.after(format!("short/{name}"))).unwrap_or_else(|_| {
            fs::create_dir(bench.after("short")).unwrap();
            symlink("x", bench.after(format!("short/{name}"))).unwrap();
        });
    }
    write(&bench.after("short/git~x"), "a\n");
    write(&bench.after("short/git~3"), "a\n");
    symlink("x", bench.after(".gitmodules")).unwrap();
    write(&bench.after("z/.gitignore"), "a\n");
    let diff = bench.applies_but_for(&[
        "the file .GIT/config was added",
        "the file \".git .\" was added",
        "the file .git:x was added",
        "the link .gitmodules was added",
        "the file GIT~1 was added",
        "the link short/GI7EBA~12 was added",
        "the link short/gi7eb~10 was added",
        "the link short/gitmod~1 was added",
        "the link short/git~2 was added",
        "the file short/git~3 was added",
        "the file \"x\\\\.git\" was added",
    ]);
    assert!(diff.contains("+++ b/z/.gitignore\n"));
}

#[test]
fn a_difference_over_the_limit_fails() {
    let bench = Bench::new();
    let line = "0123456789abcde\n";
    write(&bench.after("a.txt"), line.repeat(60_000));
    assert!(bench.compare().unwrap().len() < 1 << 20);
    write(&bench.after("b.txt"), line.repeat(60_000));
    let error = bench.compare().unwrap_err();
    assert_eq!(error, CompareError::TooLong { limit: 1 << 20 });
    assert_eq!(
        error.to_string(),
        "the difference is over 1048576 bytes, the limit of a comparison"
    );
}

#[test]
fn a_small_change_in_a_long_text_is_small() {
    let bench = Bench::new();
    let text: String = (0..150_000).map(|line| format!("line {line}\n")).collect();
    bench.both("a.txt", &text, &text.replace("line 75000\n", "changed\n"));
    assert!(bench.applies().len() < 300);
}

#[test]
fn a_text_too_big_to_show_is_named_and_the_rest_applies() {
    let bench = Bench::new();
    let text = "é".repeat((1 << 20) + 1);
    let whole = "é".repeat(1 << 20);
    bench.both("a.txt", "a\n", "b\n");
    bench.both("binary", &format!("\0{text}"), &format!("\0{text}x"));
    bench.both("equal", &format!("{text}xyz"), &format!("{text}xyz"));
    bench.both("fits", &whole, "a\n");
    bench.both("long", &text, &format!("{text}x"));
    write(&bench.after("many-lines"), "\n".repeat(200_001));
    write(&bench.after("not-so-many-lines"), "\n".repeat(200_000));
    write(&bench.before("removed"), &text);
    bench.both("shrunk", &text, "a\n");
    let diff = bench.compare();
    assert_eq!(diff, Err(CompareError::TooLong { limit: 1 << 20 }));
    fs::remove_file(bench.before("fits")).unwrap();
    fs::remove_file(bench.after("fits")).unwrap();
    bench.applies_but_for(&[
        "the binary file binary was changed",
        "the file long was changed and is too big to show",
        "the file many-lines was added and is too big to show",
        "the file removed was removed and is too big to show",
        "the file shrunk was changed and is too big to show",
    ]);
}

#[test]
fn a_folder_with_more_files_than_a_copy_can_hold_is_not_compared() {
    let bench = Bench::new();
    for file in 0..4 {
        write(&bench.after(format!("a/{file}")), "");
        write(&bench.after(format!("b/.git/{file}")), "");
        write(&bench.before(format!("b/.git/{file}")), "");
    }
    let up_to = |max_files| compare_up_to(max_files, &bench.before(""), &bench.after(""));
    let error = up_to(10).unwrap_err();
    assert_eq!(error, CompareError::TooManyFiles { limit: 10 });
    assert_eq!(
        error.to_string(),
        "one of the folders holds more than 10 files, links and folders, the limit of a copy"
    );
    assert!(up_to(11).is_ok());
}

#[test]
fn two_long_texts_with_hardly_anything_in_common_apply() {
    let bench = Bench::new();
    let lines = |seed: u64| -> String {
        (0..20_000_u64)
            .map(|line| format!("{}\n", (line * seed) % 1009))
            .collect()
    };
    bench.both("a.txt", &lines(7), &lines(13));
    bench.applies();
}

#[test]
fn a_file_that_cannot_be_read_and_a_folder_too_deep_fail_by_name() {
    let bench = Bench::new();
    write(&bench.after("folder/closed"), "a");
    set_mode(&bench.after("folder/closed"), 0o000);
    assert_eq!(
        bench.compare().unwrap_err().to_string(),
        "cannot compare `folder/closed`: Permission denied (os error 13)"
    );
    let bench = Bench::new();
    let deep = vec!["d"; 129].join("/");
    fs::create_dir_all(bench.after(&deep)).unwrap();
    assert_eq!(bench.compare(), Err(CompareError::TooDeep { path: deep }));
}

#[derive(Clone, Debug)]
enum Thing {
    Nothing,
    Text(String, bool),
    Binary(u8),
    Link(String),
    Folder(Vec<(String, Thing)>),
}

impl Thing {
    fn place(&self, path: &Path) {
        match self {
            Thing::Nothing => {}
            Thing::Text(content, executable) => {
                fs::write(path, content).unwrap();
                set_mode(path, if *executable { 0o755 } else { 0o644 });
            }
            Thing::Binary(byte) => fs::write(path, [0, *byte]).unwrap(),
            Thing::Link(target) => symlink(target, path).unwrap(),
            Thing::Folder(inner) => {
                if !path.exists() {
                    fs::create_dir(path).unwrap();
                }
                for (name, thing) in inner {
                    let path = path.join(name);
                    if path.symlink_metadata().is_err() {
                        thing.place(&path);
                    }
                }
            }
        }
    }
}

fn givers<'a>(old: &'a Tree, new: &Tree) -> Vec<&'a Leaf> {
    new.keys()
        .flat_map(|path| path.ancestors().skip(1))
        .filter_map(|folder| old.get(folder))
        .filter(|leaf| **leaf != Leaf::EmptyFolder)
        .collect()
}

fn tools_for(old: &Path, new: &Path) -> Vec<Tool> {
    let (old, new) = (leaves(old), leaves(new));
    let to_folder = givers(&old, &new);
    let from_folder = givers(&new, &old);
    let named_in_lines = new
        .keys()
        .any(|path| path.as_os_str().as_bytes().contains(&b'\n'));
    if named_in_lines || !to_folder.is_empty() || !from_folder.is_empty() {
        vec![GIT]
    } else {
        vec![GIT, PATCH]
    }
}

fn name() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[abc]",
        1 => "[a\\-+ \"\\\\\n\t'ñ.]{1,4}".prop_filter("a name", |name| {
            !matches!(name.as_str(), "." | "..")
        }),
    ]
}

fn thing() -> impl Strategy<Value = Thing> {
    let text = prop::collection::vec(prop_oneof!["[ab]?", "[-+ @\\\\]{0,3}", "a\r"], 0..14);
    let leaf = prop_oneof![
        1 => Just(Thing::Nothing),
        6 => (text, any::<bool>(), any::<bool>()).prop_map(|(lines, ended, executable)| {
            let mut content = lines.join("\n");
            if ended {
                content.push('\n');
            }
            Thing::Text(content, executable)
        }),
        1 => any::<u8>().prop_map(Thing::Binary),
        1 => "[a-c/.\n]{1,6}".prop_map(Thing::Link),
    ];
    leaf.prop_recursive(3, 24, 5, |inner| {
        prop::collection::vec((name(), inner), 0..5).prop_map(Thing::Folder)
    })
}

fn folder() -> impl Strategy<Value = Thing> {
    prop::collection::vec((name(), thing()), 0..6).prop_map(Thing::Folder)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 150,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn whatever_changed_both_tools_can_apply_it(old in folder(), new in folder()) {
        let bench = Bench::new();
        old.place(&bench.before(""));
        new.place(&bench.after(""));
        let diff = bench.compare().unwrap();
        prop_assert_eq!(bench.compare().unwrap(), diff.as_str());
        prop_assert_eq!(compare(&bench.before(""), &bench.before("")), Ok(String::new()));
        if diff.is_empty() {
            prop_assert_eq!(leaves(&bench.before("")), leaves(&bench.after("")));
        }
        if !diff.contains("diff --git") {
            return Ok(());
        }
        let tools = tools_for(&bench.before(""), &bench.after(""));
        if notes(&diff).is_empty() {
            bench.applies_with(&tools);
        } else {
            bench.leaves_only_notes(&diff, &tools);
        }
    }
}
