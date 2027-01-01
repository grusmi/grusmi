use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use clap::Parser;
use grusmi_cli::{Cli, Context, Display, Environment, ErrorCode, Failure, execute, socket_for};
use serde_json::Value;
use tempfile::TempDir;

const HELLO: &str = "Program hello
Input name: who to greet

Greet {name}, into greeting
Return greeting
";

fn case(name: &str, result: &str, output: &str) -> String {
    format!(
        "[[case]]\nname = \"{name}\"\ninputs = {{ name = \"Ana\" }}\n[[case.reply]]\nstep = \"Greet\"\nresult = \"{result}\"\n[case.expect]\noutput = \"{output}\"\n"
    )
}

fn folder(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    dir
}

async fn test(json: bool, path: &Path, more: &[&str]) -> (Result<u8, Failure>, String) {
    let path = path.to_str().unwrap();
    let args = [&["grusmi", "test", path], more].concat();
    let mut out = Vec::new();
    let mut input = io::empty();
    let context = Context {
        environment: Environment::default(),
        answers: None,
        socket: PathBuf::new(),
        json,
        terminal: false,
        display: Display::default(),
        input: &mut input,
    };
    let command = Cli::try_parse_from(args).unwrap().command;
    let result = execute(command, context, &mut out, &mut io::sink()).await;
    (result, String::from_utf8(out).unwrap())
}

fn usage(result: Result<u8, Failure>) -> String {
    let failure = result.unwrap_err();
    assert_eq!(failure.code, ErrorCode::Usage);
    assert_eq!(failure.code.exit(), 2);
    failure.message
}

#[tokio::test]
async fn a_passing_file_exits_with_zero() {
    let dir = folder(&[
        ("hello.grus", HELLO),
        ("hello.test.toml", &case("greets", "Hi, Ana", "Hi, Ana")),
    ]);
    let (result, out) = test(false, dir.path(), &[]).await;
    assert_eq!(result, Ok(0));
    let program = dir.path().join("hello.grus");
    assert_eq!(
        out,
        format!("✓ {}: greets\n1 passed, 0 failed\n", program.display())
    );
    let (result, alone) = test(false, &program, &[]).await;
    assert_eq!((result, alone), (Ok(0), out));
}

#[tokio::test]
async fn a_failing_case_shows_expected_and_actual() {
    let cases = case("greets", "Hi, Ana", "Hi, Luis") + &case("works", "Hi", "Hi");
    let dir = folder(&[("hello.grus", HELLO), ("hello.test.toml", &cases)]);
    let (result, out) = test(false, dir.path(), &[]).await;
    assert_eq!(result, Ok(1));
    for line in [
        "hello.grus: greets",
        "  output",
        "    expected \"Hi, Luis\"",
        "    actual   \"Hi, Ana\"",
        "  ran L4 \"Greet {name}\"",
        "hello.grus: works",
        "1 passed, 1 failed",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    assert!(out.starts_with("✗ "), "{out}");
}

#[tokio::test]
async fn a_failing_case_names_its_blocks() {
    let source = "Program save\nInput day: x\n\nAgent using notes/, up to 2 actions, into page:\n  Find {day}.\nReturn page\n";
    let cases = "[[case]]\nname = \"saves\"\ninputs = { day = \"monday\" }\n[[case.reply]]\nstep = \"Find\"\ncalls = [{ op = \"fs.read\", path = \"other/a.txt\" }]\n";
    let dir = folder(&[("save.grus", source), ("save.test.toml", cases)]);
    let (result, out) = test(false, dir.path(), &[]).await;
    assert_eq!(result, Ok(1));
    assert!(
        out.contains("  blocked at L4: fs.read other/a.txt (out of scope)"),
        "{out}"
    );
}

#[tokio::test]
async fn a_program_that_does_not_compile_fails() {
    let dir = folder(&[("bad.grus", "Program bad\nCan\n\nDo it\n")]);
    let (result, out) = test(false, dir.path(), &[]).await;
    assert_eq!(result, Ok(1));
    assert!(out.contains("bad.grus: line 2: "), "{out}");
    assert!(out.contains("0 passed, 1 failed"), "{out}");
}

#[tokio::test]
async fn a_wrong_case_file_is_a_usage_error() {
    let wrong = case("greets", "Hi", "Hi").replace("step = \"Greet\"", "step = \"Send\"");
    let cases = wrong + &case("works", "Hi", "Hi");
    let dir = folder(&[("hello.grus", HELLO), ("hello.test.toml", &cases)]);
    let (result, out) = test(false, dir.path(), &[]).await;
    assert!(usage(result).contains("1 case file is wrong"));
    assert!(out.contains("no step starts with \"Send\""), "{out}");
    assert!(out.contains("1 passed, 1 failed"), "{out}");
    let dir = folder(&[("hello.grus", HELLO), ("hello.test.toml", "[[case]]\n")]);
    let (result, out) = test(false, dir.path(), &[]).await;
    usage(result);
    assert!(
        out.contains("hello.grus: line 1 of the case file: missing field `name`\n"),
        "{out}"
    );
}

#[tokio::test]
async fn a_program_without_cases_is_checked_and_named() {
    let dir = folder(&[("a/hello.grus", HELLO), ("b/hello.grus", HELLO)]);
    let (result, out) = test(false, dir.path(), &[]).await;
    assert_eq!(result, Ok(0));
    assert!(
        out.contains("a/hello.grus: it compiles and has no cases"),
        "{out}"
    );
    assert!(
        out.ends_with("0 passed, 0 failed, 2 programs without cases\n"),
        "{out}"
    );
}

#[tokio::test]
async fn an_empty_folder_is_a_usage_error() {
    let dir = folder(&[
        ("readme.md", ""),
        (".hidden/hello.grus", HELLO),
        ("target/hello.grus", HELLO),
    ]);
    symlink(
        dir.path().join(".hidden/hello.grus"),
        dir.path().join("link.grus"),
    )
    .unwrap();
    symlink(dir.path().join(".hidden"), dir.path().join("folder")).unwrap();
    let (result, _) = test(false, dir.path(), &[]).await;
    assert!(usage(result).contains("no program (.grus or .g)"));
    let (result, _) = test(false, &dir.path().join("missing"), &[]).await;
    assert!(usage(result).contains("missing"));
    let (result, _) = test(false, &dir.path().join("readme.md"), &[]).await;
    assert!(usage(result).contains("is not a program (.grus or .g)"));
}

#[tokio::test]
async fn cases_without_a_program_are_a_usage_error() {
    let dir = folder(&[
        ("hello.grus", HELLO),
        ("helo.test.toml", &case("greets", "Hi", "Hi")),
    ]);
    let (result, out) = test(false, dir.path(), &[]).await;
    let message = usage(result);
    assert!(message.contains("helo.test.toml"), "{message}");
    assert!(message.contains("helo.grus"), "{message}");
    assert_eq!(out, "");
}

#[tokio::test]
async fn cases_that_would_be_skipped_are_a_usage_error() {
    let cases = case("greets", "Hi", "no");
    let dir = folder(&[
        ("linked/hello.grus", HELLO),
        ("real/cases.toml", &cases),
        ("folder/hello.grus", HELLO),
        ("folder/hello.test.toml/keep", ""),
        ("program/hello.test.toml", &cases),
    ]);
    let root = dir.path();
    symlink(
        root.join("real/cases.toml"),
        root.join("linked/hello.test.toml"),
    )
    .unwrap();
    symlink(
        root.join("linked/hello.grus"),
        root.join("program/hello.grus"),
    )
    .unwrap();
    for (path, reason) in [
        ("linked", "is not a plain file"),
        ("linked/hello.grus", "is not a plain file"),
        ("folder", "is not a plain file"),
        ("folder/hello.grus", "is not a plain file"),
        ("program", "is a link"),
    ] {
        let (result, out) = test(false, &root.join(path), &[]).await;
        let message = usage(result);
        assert!(message.contains(reason), "{path}: {message}");
        assert_eq!(out, "", "{path}");
    }
    let (result, _) = test(false, &root.join("program/hello.grus"), &[]).await;
    assert_eq!(result, Ok(1));
}

#[tokio::test]
async fn a_case_is_chosen_by_its_name() {
    let cases = case("greets Ana", "Hi", "Hi") + &case("greets Luis", "Hi", "no");
    let dir = folder(&[
        ("hello.grus", HELLO),
        ("hello.test.toml", &cases),
        ("other.grus", HELLO),
    ]);
    let (result, out) = test(false, dir.path(), &["--case", "Ana"]).await;
    assert_eq!(result, Ok(0));
    assert!(out.ends_with("1 passed, 0 failed\n"), "{out}");
    assert!(!out.contains("other.grus"), "{out}");
    let (result, _) = test(false, dir.path(), &["--case", "Marta"]).await;
    assert!(usage(result).contains("no case has \"Marta\" in its name"));
}

#[tokio::test]
async fn the_report_is_the_same_twice() {
    let cases = case("b", "Hi", "no") + &case("a", "Hi", "Hi");
    let dir = folder(&[
        ("z.grus", HELLO),
        ("z.test.toml", &cases),
        ("a/b.grus", HELLO),
        ("a/b.test.toml", &cases),
        ("m.grus", "Program\n"),
    ]);
    for json in [false, true] {
        let (_, first) = test(json, dir.path(), &[]).await;
        let programs: Vec<usize> = ["a/b.grus", "m.grus", "z.grus"]
            .iter()
            .map(|name| first.find(name).unwrap())
            .collect();
        assert!(programs.is_sorted(), "{first}");
        for _ in 0..5 {
            assert_eq!(test(json, dir.path(), &[]).await.1, first);
        }
    }
}

#[test]
fn the_test_command_needs_no_socket() {
    let command = Cli::try_parse_from(["grusmi", "test"]).unwrap().command;
    let socket = socket_for(&command, None, &Environment::default(), |_| {
        panic!("no socket is probed")
    });
    assert_eq!(socket, Ok(PathBuf::new()));
}

#[tokio::test]
async fn json_is_one_object_per_line() {
    let cases = case("fails", "Hi", "no") + &case("works", "Hi", "Hi");
    let dir = folder(&[
        ("a.grus", HELLO),
        ("a.test.toml", &cases),
        ("b.grus", "Program b\nCan\n"),
        ("c.grus", HELLO),
    ]);
    let (result, out) = test(true, dir.path(), &[]).await;
    assert_eq!(result, Ok(1));
    let lines: Vec<Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 5);
    assert!(lines.iter().all(|line| line["schema"] == 1));
    let failing = &lines[0];
    assert_eq!(failing["event"], "case");
    assert_eq!(failing["case"], "fails");
    assert_eq!(failing["ok"], false);
    assert_eq!(failing["problems"][0]["field"], "output");
    assert_eq!(failing["problems"][0]["expected"], "\"no\"");
    assert_eq!(failing["problems"][0]["actual"], "\"Hi\"");
    assert_eq!(lines[1]["ok"], true);
    assert_eq!(lines[1]["problems"], Value::Array(Vec::new()));
    assert_eq!(lines[2]["case"], Value::Null);
    assert_eq!(lines[2]["problems"][0]["line"], 2);
    assert_eq!(lines[3]["ok"], true);
    assert_eq!(lines[4]["event"], "summary");
    assert_eq!(lines[4]["passed"], 1);
    assert_eq!(lines[4]["failed"], 2);
    assert_eq!(lines[4]["without_cases"], 1);
}

#[tokio::test]
async fn escape_sequences_of_a_case_are_not_printed() {
    let hostile = "\\u001b]0;owned\\u0007\\u202ex";
    let dir = folder(&[
        ("hello.grus", HELLO),
        (
            "hello.test.toml",
            &case(&format!("a{hostile}"), &format!("b{hostile}"), "no"),
        ),
    ]);
    for json in [false, true] {
        let (result, out) = test(json, dir.path(), &[]).await;
        assert_eq!(result, Ok(1));
        assert!(!out.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{out:?}");
    }
}

#[tokio::test]
async fn the_name_of_a_file_cannot_add_a_line() {
    let name = "a\nfake: line\u{202e}";
    let dir = folder(&[
        (&format!("{name}.grus"), HELLO),
        ("lost/b\nfake: line.test.toml", &case("greets", "Hi", "Hi")),
    ]);
    let (result, out) = test(false, &dir.path().join(format!("{name}.grus")), &[]).await;
    assert_eq!(result, Ok(0));
    assert_eq!(out.lines().count(), 2, "{out:?}");
    assert!(!out.contains('\u{202e}'), "{out:?}");
    for path in [
        dir.path().join("lost"),
        dir.path().join(format!("{name}.md")),
    ] {
        let failure = test(false, &path, &[]).await.0.unwrap_err();
        assert_eq!(failure.to_text().lines().count(), 1, "{failure:?}");
    }
}

#[tokio::test]
async fn cases_behind_a_link_or_a_folder_are_never_skipped() {
    let good = case("greets", "Hi", "Hi");
    let bad = case("greets", "Hi", "no");
    let dir = folder(&[
        ("real/hello.grus", HELLO),
        ("real/cases.toml", &bad),
        ("orphan/good.grus", HELLO),
        ("orphan/good.test.toml", &good),
        ("both/good.grus", HELLO),
        ("both/good.test.toml", &good),
        ("folder/good.grus", HELLO),
        ("folder/good.test.toml", &good),
        ("folder/lost.test.toml/keep", ""),
    ]);
    let root = dir.path();
    let cases = root.join("real/cases.toml");
    symlink(&cases, root.join("orphan/lost.test.toml")).unwrap();
    symlink(&cases, root.join("both/linked.test.toml")).unwrap();
    symlink(root.join("real/hello.grus"), root.join("both/linked.grus")).unwrap();
    for (path, name) in [
        ("orphan", "lost.test.toml"),
        ("both", "linked.test.toml"),
        ("folder", "lost.test.toml"),
    ] {
        let (result, out) = test(false, &root.join(path), &[]).await;
        let message = usage(result);
        assert!(message.contains(name), "{path}: {message}");
        assert!(message.contains("is not a plain file"), "{path}: {message}");
        assert_eq!(out, "", "{path}");
    }
}

#[tokio::test]
async fn cases_that_cannot_be_looked_at_are_a_usage_error() {
    let dir = folder(&[("closed/hello.grus", HELLO)]);
    let closed = dir.path().join("closed");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o400)).unwrap();
    let (result, _) = test(false, &closed, &[]).await;
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    let message = usage(result);
    assert!(message.contains("hello.test.toml"), "{message}");
}

#[tokio::test]
async fn a_program_named_twice_runs_once() {
    let dir = folder(&[
        ("a/hello.grus", HELLO),
        ("a/hello.test.toml", &case("greets", "Hi", "Hi")),
    ]);
    let program = dir.path().join("a/hello.grus");
    let again = dir.path().join("a/../a/./hello.grus");
    let folder = dir.path().join("a");
    let more = [again.to_str().unwrap(), folder.to_str().unwrap()];
    let (result, out) = test(false, &program, &more).await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        out,
        format!("✓ {}: greets\n1 passed, 0 failed\n", program.display())
    );
    let link = dir.path().join("a/link.grus");
    symlink(&program, &link).unwrap();
    fs::write(link.with_extension("test.toml"), case("greets", "Hi", "no")).unwrap();
    let (result, out) = test(false, &program, &[link.to_str().unwrap()]).await;
    assert_eq!(result, Ok(1));
    assert!(out.ends_with("1 passed, 1 failed\n"), "{out}");
}

#[tokio::test]
async fn the_demo_passes_its_cases() {
    let demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo");
    let (result, out) = test(false, &demo, &[]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.ends_with("3 passed, 0 failed\n"), "{out}");
}

#[tokio::test]
async fn the_brief_example_passes_its_cases() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/brief");
    let (result, out) = test(false, &example, &[]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.ends_with("3 passed, 0 failed\n"), "{out}");
}

#[tokio::test]
async fn the_rain_example_passes_its_cases() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/rain-alert");
    let (result, out) = test(false, &example, &[]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.ends_with("4 passed, 0 failed\n"), "{out}");
}

#[tokio::test]
async fn the_example_with_two_mailboxes_passes_its_cases() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/two-mailboxes");
    let (result, out) = test(false, &example, &[]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.ends_with("2 passed, 0 failed\n"), "{out}");
}

#[tokio::test]
async fn the_example_with_an_mcp_server_passes_its_cases() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/docs-search");
    let (result, out) = test(false, &example, &[]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.ends_with("2 passed, 0 failed\n"), "{out}");
}

#[tokio::test]
async fn the_inspect_example_passes_its_cases() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/inspect");
    let (result, out) = test(false, &example, &[]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.ends_with("3 passed, 0 failed\n"), "{out}");
}

#[tokio::test]
async fn the_fixer_example_passes_its_cases() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/fixer");
    let (result, out) = test(false, &example, &[]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.ends_with("3 passed, 0 failed\n"), "{out}");
}

#[tokio::test]
async fn the_customers_example_and_each_of_its_parts_pass_their_cases() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/customers");
    let (result, out) = test(false, &example, &[]).await;
    assert_eq!(result, Ok(0), "{out}");
    assert!(out.ends_with("5 passed, 0 failed\n"), "{out}");
}

#[tokio::test]
async fn the_short_extension_is_a_program_too() {
    let dir = folder(&[
        ("hello.g", HELLO),
        ("hello.test.toml", &case("greets", "Hi, Ana", "Hi, Ana")),
    ]);
    let (result, out) = test(false, dir.path(), &[]).await;
    assert_eq!(result, Ok(0));
    assert!(out.contains("hello.g: greets"), "{out}");
    let (result, alone) = test(false, &dir.path().join("hello.g"), &[]).await;
    assert_eq!((result, alone), (Ok(0), out));
}

#[tokio::test]
async fn cases_of_two_programs_with_one_name_are_a_usage_error() {
    let dir = folder(&[
        ("hello.g", HELLO),
        ("hello.grus", HELLO),
        ("hello.test.toml", &case("greets", "Hi", "Hi")),
    ]);
    let (result, out) = test(false, dir.path(), &[]).await;
    let message = usage(result);
    assert!(message.contains("hello.grus"), "{message}");
    assert!(message.contains("hello.g`"), "{message}");
    assert_eq!(out, "");
    for name in ["hello.g", "hello.grus"] {
        let (result, _) = test(false, &dir.path().join(name), &[]).await;
        assert!(result.is_ok(), "{name}");
    }
}

#[tokio::test]
async fn a_part_with_too_much_of_anything_is_refused() {
    let padded = format!("{}To pad\n\nThink\n", "\n".repeat(70_000));
    let long = format!("To pad\n\nThink\n{}", "\n".repeat(70_000));
    for text in [padded, long] {
        let dir = folder(&[("ana/padded.grus", &text)]);
        let (result, out) = test(false, dir.path(), &[]).await;
        assert_eq!(result, Ok(1), "{out}");
        assert!(out.contains("at most 65536 bytes"), "{out}");
    }
}

#[tokio::test]
async fn a_file_without_a_reasonable_end_is_never_read_whole() {
    let dir = folder(&[("hello.grus", HELLO), ("hello.test.toml", "")]);
    let grow = |name: &str, size: u64| {
        let file = fs::File::create(dir.path().join(name)).unwrap();
        file.set_len(size).unwrap();
    };
    grow("hello.test.toml", (64 << 20) + 1);
    let failure = usage(test(false, dir.path(), &[]).await.0);
    assert!(failure.contains("it has more than 64 MiB"), "{failure}");
    grow("hello.grus", (1 << 20) + 1);
    let failure = usage(test(false, dir.path(), &[]).await.0);
    assert!(failure.contains("it has more than 1 MiB"), "{failure}");
}

const ASKS: &str =
    "Program asks\n\nSummarize https://learn.microsoft.com/a, into pages\nReturn pages\n";

#[tokio::test]
async fn a_line_that_visits_nothing_is_told_and_fails_nothing() {
    let cases = "[nodes.docs]\nsettings = { site = \"learn.microsoft.com\" }\n[[nodes.docs.ops]]\nname = \"search\"\nclass = \"observe\"\nexports = true\ndestinations = [\"site\"]\nphrases = [\"Look up {question} in {site}\"]\n\n[[case]]\nname = \"one\"\n[[case.answer]]\nop = \"docs.search\"\ntext = \"a\"\n[[case.reply]]\nstep = \"Summarize\"\nresult = \"b\"\n";
    let source = ASKS.replace(
        "Return",
        "Look up {pages} in learn.microsoft.com, into more\nReturn",
    );
    let source = source.replace("Return pages", "Return more");
    let dir = folder(&[("asks.grus", &source), ("asks.test.toml", cases)]);
    let path = dir.path().join("asks.grus");
    let told = "a model does this line, and it does not go to https://learn.microsoft.com/a. docs goes there: write Look up <question> in learn.microsoft.com";
    let (result, text) = test(false, &path, &[]).await;
    assert_eq!(result.unwrap(), 0, "{text}");
    assert!(
        text.contains(&format!("! {}: line 3: {told}\n", path.display())),
        "{text}"
    );
    let (_, text) = test(true, &path, &[]).await;
    let warning: Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
    assert_eq!(warning["event"], "warning");
    assert_eq!(warning["line"], 3);
    assert_eq!(warning["message"], told);
}

#[tokio::test]
async fn a_program_without_cases_is_warned_too() {
    let dir = folder(&[("asks.grus", ASKS)]);
    let (result, text) = test(false, &dir.path().join("asks.grus"), &[]).await;
    assert_eq!(result.unwrap(), 0);
    assert!(
        text.contains("http goes there: write Fetch https://learn.microsoft.com/a"),
        "{text}"
    );
}
