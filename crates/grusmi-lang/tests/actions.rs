mod support;

use std::collections::BTreeMap;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::{Capability, Piece, Scope};
use grusmi_abi::{Executable, Schema, Step};
use grusmi_lang::{CompileError, Phrases, compile};
use support::{fetching, file_ops, op};

const INPUTS: &str = "Input file: x, as a file name\nInput kind: x, as one of daily or weekly\nInput day: x, as an integer from 1 to 31\nInput note: x\nInput tags: x, as a list of text\n";

fn one_node() -> Vec<OpSpec> {
    let mut ops = file_ops("fs").to_vec();
    ops.push(fetching());
    ops
}

fn two_nodes() -> Vec<OpSpec> {
    [file_ops("fs"), file_ops("notes")].concat()
}

fn with(ops: &[OpSpec], line: &str) -> Result<Executable, CompileError> {
    let mut inputs = String::new();
    for input in INPUTS.lines() {
        let name = input["Input ".len()..].split(':').next().unwrap();
        if line.contains(&format!("{{{name}}}")) {
            inputs.push_str(input);
            inputs.push('\n');
        }
    }
    let ending = if line.ends_with(", into it") {
        "Return it\n"
    } else {
        "Return \"done\"\n"
    };
    let source = format!("Program p\n{inputs}\n{line}\n{ending}");
    compile(&source, &Phrases::new(ops).unwrap())
}

fn act(line: &str) -> Step {
    let exe = with(&one_node(), line).unwrap_or_else(|error| panic!("{line}: {error}"));
    exe.body[0].clone()
}

fn problem(line: &str) -> String {
    with(&one_node(), line).unwrap_err().message
}

fn arguments(line: &str) -> BTreeMap<String, Vec<Piece>> {
    match act(line) {
        Step::Act { arguments, .. } => arguments,
        other => panic!("not an action: {other:?}"),
    }
}

fn can(line: &str) -> Vec<String> {
    match act(line) {
        Step::Act { can, .. } => can.iter().map(ToString::to_string).collect(),
        other => panic!("not an action: {other:?}"),
    }
}

fn text(text: &str) -> Piece {
    Piece::Text(text.to_owned())
}

fn var(name: &str) -> Piece {
    Piece::Var(name.to_owned())
}

#[test]
fn a_line_with_the_phrase_of_a_driver_is_an_action() {
    assert_eq!(
        act("Save {note} to reports/today.md, into it"),
        Step::Act {
            line: 4,
            text: "Save {note} to reports/today.md".to_owned(),
            op: "fs.write".to_owned(),
            arguments: BTreeMap::from([
                ("content".to_owned(), vec![var("note")]),
                ("path".to_owned(), vec![text("reports/today.md")]),
            ]),
            can: vec![Capability {
                op: "fs.write".to_owned(),
                scope: Some(Scope::Path("reports/today.md".to_owned())),
            }],
            reads: vec!["note".to_owned()],
            schema: Schema::Text,
            into: Some("it".to_owned()),
        }
    );
}

#[test]
fn the_kernel_has_two_actions_of_its_own() {
    let Step::Act {
        op, arguments, can, ..
    } = act("Tell the operator {note}")
    else {
        panic!("not an action");
    };
    assert_eq!(op, "sys_tell");
    assert_eq!(arguments["text"], [var("note")]);
    assert_eq!(can[0].to_string(), "sys_tell");
    let Step::Act { op, arguments, .. } =
        act("Ask the operator \"Ship it?\", as yes or no, into it")
    else {
        panic!("not an action");
    };
    assert_eq!(op, "sys_request_human");
    assert_eq!(arguments["question"], [text("Ship it?")]);
}

#[test]
fn telling_gives_nothing_back() {
    assert_eq!(
        problem("Tell the operator {note}, into it"),
        "Tell gives nothing back: remove , into it"
    );
}

#[test]
fn a_known_verb_that_fits_no_phrase_does_not_compile() {
    for line in [
        "Read",
        "Read, into it",
        "Read the notes of today",
        "Read a.txt, then sum it up",
    ] {
        assert_eq!(
            problem(line),
            "Read is an action here and must be written as: Read <path>. To ask a model instead, start with another word."
        );
    }
    let error = with(&one_node(), "Read the notes").unwrap_err();
    assert_eq!(error.line, 3);
}

#[test]
fn an_action_starts_with_every_word_before_its_first_hole() {
    for line in [
        "List the decisions in {note}",
        "List every decision in {note}, into it",
        "List reports/, into it",
        "Tell who visits, according to {note}",
        "Tell the operators apart in {note}",
        "Ask the operator's opinion on {note}",
        "Ask yourself what {note} means",
    ] {
        let Step::Instruct { can, .. } = act(line) else {
            panic!("not an instruction: {line}");
        };
        assert!(can.is_empty(), "{line}");
    }
}

#[test]
fn a_whole_start_that_fits_no_phrase_does_not_compile() {
    for (line, start, phrase) in [
        (
            "List the files in the inbox, into it",
            "List the files in",
            "List the files in <path>",
        ),
        (
            "List the files in, into it",
            "List the files in",
            "List the files in <path>",
        ),
        (
            "Tell the operator",
            "Tell the operator",
            "Tell the operator <text>",
        ),
    ] {
        assert_eq!(
            problem(line),
            format!(
                "{start} is an action here and must be written as: {phrase}. To ask a model instead, start with another word."
            )
        );
    }
}

#[test]
fn a_phrase_without_holes_is_a_start_of_whole_words() {
    let ops = [op("game.refresh", "Refresh the board", &[])];
    let compiled = |line: &str| with(&ops, line).map(|exe| exe.body[0].clone());
    assert!(matches!(
        compiled("Refresh the board"),
        Ok(Step::Act { .. })
    ));
    assert!(matches!(
        compiled("Refresh the boards"),
        Ok(Step::Instruct { .. })
    ));
    assert!(compiled("Refresh the board now").is_err());
}

#[test]
fn every_phrase_of_the_verb_is_named() {
    let mut ops = one_node();
    ops.push(op("mail.save", "Save {content} as a draft", &["content"]));
    assert_eq!(
        with(&ops, "Save it").unwrap_err().message,
        "Save is an action here and must be written as: Save <content> to <path> or Save <content> as a draft. To ask a model instead, start with another word."
    );
}

#[test]
fn another_word_goes_to_a_model() {
    for line in [
        "Reader, sum it up",
        "read a.txt",
        "Read-only it is",
        "Please Read a.txt",
    ] {
        assert!(matches!(act(line), Step::Instruct { .. }), "{line}");
    }
}

#[test]
fn a_phrase_of_several_nodes_needs_one_of_them() {
    let of = |line: &str| with(&two_nodes(), line);
    assert_eq!(
        of("Read a.txt, into it").unwrap_err().message,
        "fs and notes offer this action: choose one with , using fs or , using notes"
    );
    assert_eq!(
        of("Read a.txt, using mail, into it").unwrap_err().message,
        "mail does not offer Read: it is offered by fs and notes"
    );
    let exe = of("Read a.txt, using notes, as a list of text, into it").unwrap();
    assert_eq!(exe.can_text(), ["notes.read in a.txt"]);
    assert_eq!(exe.output, Schema::List(Box::new(Schema::Text)));
}

#[test]
fn a_single_node_can_also_be_named() {
    assert_eq!(can("Read a.txt, using fs, into it"), ["fs.read in a.txt"]);
}

#[test]
fn free_text_cannot_choose_a_destination() {
    assert_eq!(
        problem("Read reports/{note}, into it"),
        "note is text and cannot choose a path: give it a type that cannot leave its place, such as a file name"
    );
    assert_eq!(
        problem("Fetch https://example.com/{note}, into it"),
        "note is text and cannot choose a url: give it a type with few values, such as one of a or b"
    );
    assert_eq!(
        problem("Read reports/{tags}, into it"),
        "tags is a list of text and cannot choose a path: give it a type that cannot leave its place, such as a file name"
    );
}

fn choosing(kind: &str, line: &str) -> Result<Executable, String> {
    let source = format!("Program p\nInput it: x, as {kind}\n\n{line}\nReturn \"done\"\n");
    let mut ops = going(OpClass::Change);
    ops.extend(one_node());
    compile(&source, &Phrases::new(&ops).unwrap()).map_err(|error| error.message)
}

const PLACED: [(&str, &str); 3] = [
    ("Save \"x\" to notes/{it}, using fs", "a path"),
    ("Fetch https://a.com/{it}", "a url"),
    ("Send \"x\" to team-{it}", "<to>"),
];

#[test]
fn a_number_chooses_a_destination_only_with_a_range() {
    for (kind, example) in [
        ("an integer", "an integer from 1 to 9"),
        ("a number", "a number from 0 to 1"),
    ] {
        for (line, place) in PLACED {
            assert_eq!(
                choosing(kind, line).unwrap_err(),
                format!(
                    "it is {kind} and cannot choose {place}: give it a range, such as {example}"
                )
            );
            assert!(choosing(example, line).is_ok(), "{example} | {line}");
        }
    }
}

#[test]
fn a_file_name_chooses_only_a_path_inside_a_folder() {
    let [path, others @ ..] = PLACED;
    assert!(choosing("a file name", path.0).is_ok());
    for (line, place) in others {
        assert_eq!(
            choosing("a file name", line).unwrap_err(),
            format!(
                "it is a file name and cannot choose {place}: give it a type with few values, such as one of a or b"
            )
        );
    }
    assert_eq!(
        choosing("a file name", "Save \"x\" to {it}, using fs").unwrap_err(),
        "write the folder before {it}: a variable cannot choose it"
    );
}

#[test]
fn a_variable_cannot_choose_the_folder_or_the_host() {
    for line in ["Read {file}, into it", "Read day-{day}.txt, into it"] {
        let name = if line.contains("{file}") {
            "file"
        } else {
            "day"
        };
        assert_eq!(
            problem(line),
            format!("write the folder before {{{name}}}: a variable cannot choose it")
        );
    }
    for line in [
        "Fetch {day}, into it",
        "Fetch https://{day}/a, into it",
        "Fetch https://example.com{day}, into it",
        "Fetch https://example.com:{day}/a, into it",
    ] {
        assert_eq!(
            problem(line),
            "write the scheme and the host before {day}: a variable cannot choose them"
        );
    }
}

#[test]
fn a_path_stays_inside_the_node() {
    for path in [
        "/etc/passwd",
        "../a",
        "a/../b",
        "a//b",
        "./a",
        "a/{file}/..",
    ] {
        assert_eq!(
            problem(&format!("Read {path}, into it")),
            format!("`{path}` must be a path inside the node, without empty, `.` or `..` segments")
        );
    }
    assert_eq!(
        problem("Read reports/, into it"),
        "`reports/` is a folder and Read needs a file"
    );
    assert_eq!(
        problem("Read reports/{File}, into it"),
        "`reports/{File}` has braces that name no variable"
    );
}

#[test]
fn a_url_names_a_web_site() {
    for url in [
        "ftp://example.com/a",
        "example.com/a",
        "https:///a",
        "https://user@example.com/a",
        "https://example.com\\@evil.com/a",
        "https://example.com:port/a",
    ] {
        assert_eq!(
            problem(&format!("Fetch {url}, into it")),
            format!("`{url}` must start with http:// or https:// and the name of a host")
        );
    }
}

#[test]
fn a_closed_type_can_choose_inside_the_written_place() {
    assert_eq!(
        arguments("Read reports/{kind}/{day}-{file}, into it")["path"],
        [
            text("reports/"),
            var("kind"),
            text("/"),
            var("day"),
            text("-"),
            var("file"),
        ]
    );
    assert_eq!(
        arguments("Fetch https://example.com/{kind}?day={day}, into it")["url"],
        [
            text("https://example.com/"),
            var("kind"),
            text("?day="),
            var("day"),
        ]
    );
}

#[test]
fn the_scope_is_what_the_line_writes() {
    for (line, scope) in [
        ("Read reports/a.txt, into it", "fs.read in reports/a.txt"),
        ("Read a.txt, into it", "fs.read in a.txt"),
        (
            "Read reports/2026/{file}, into it",
            "fs.read in reports/2026/",
        ),
        ("Read reports/{kind}/{file}, into it", "fs.read in reports/"),
        ("Read reports/day-{day}.txt, into it", "fs.read in reports/"),
        ("Save {note} to reports/{file}", "fs.write in reports/"),
        ("List the files in reports, into it", "fs.list in reports/"),
        ("List the files in reports/, into it", "fs.list in reports/"),
        (
            "List the files in reports/{kind}, into it",
            "fs.list in reports/",
        ),
        (
            "Fetch https://API.example.com:8443/a?b=c, into it",
            "http.get on api.example.com",
        ),
        (
            "Fetch http://example.com, into it",
            "http.get on example.com",
        ),
        (
            "Fetch https://example.com/{day}, into it",
            "http.get on example.com",
        ),
    ] {
        assert_eq!(can(line), [scope], "{line}");
    }
}

#[test]
fn a_content_hole_takes_a_quoted_text_or_one_variable() {
    assert_eq!(
        arguments("Save \"one, as two, into three to four\" to a.txt")["content"],
        [text("one, as two, into three to four")]
    );
    assert_eq!(arguments("Save \"\" to a.txt")["content"], [text("")]);
    assert_eq!(arguments("Save {tags} to a.txt")["content"], [var("tags")]);
    for line in ["Save hello to a.txt", "Save hello {note} to a.txt"] {
        assert_eq!(
            problem(line),
            "<content> must be a text between quotes or a single variable between braces"
        );
    }
    assert_eq!(
        problem("Save \"hello {note}\" to a.txt"),
        "a text between quotes cannot use variables: {note}"
    );
    for line in ["Save {note}{note} to a.txt", "Save \"a\" \"b\" to a.txt"] {
        assert!(
            problem(line).starts_with("Save is an action here"),
            "{line}"
        );
    }
}

#[test]
fn a_variable_of_an_action_must_exist_and_counts_as_used() {
    assert_eq!(
        problem("Save {nothing} to a.txt"),
        "nothing is not defined here"
    );
    assert_eq!(
        problem("Read reports/{nothing}, into it"),
        "nothing is not defined here"
    );
}

#[test]
fn a_typed_action_needs_a_name_and_reads_its_type() {
    assert_eq!(
        problem("Read a.txt, as an integer"),
        "a typed result needs a name: write , as <type>, into <name>"
    );
    let exe = with(
        &one_node(),
        "Read a.txt, as an entry with name and size (integer), into it",
    )
    .unwrap();
    assert_eq!(
        exe.output.describe(),
        "an object with name (text) and size (integer)"
    );
}

#[test]
fn the_program_can_do_what_its_steps_do_and_no_more() {
    let source = "Program p\nInput file: x, as a file name\n\nRead reports/{file}, into report\nSum up {report}, into summary\nIn parallel:\n  Save {summary} to briefs/a.md\n  Save {summary} to briefs/a.md\n  Say it is done\nIf file is a:\n  Tell the operator {summary}\nReturn summary\n";
    let exe = compile(source, &Phrases::new(&one_node()).unwrap()).unwrap();
    assert_eq!(
        exe.can_text(),
        ["fs.read in reports/", "fs.write in briefs/a.md", "sys_tell"]
    );
    let Step::Instruct { can, .. } = &exe.body[1] else {
        panic!("not an instruction");
    };
    assert!(can.is_empty());
    let Step::Parallel { branches, .. } = &exe.body[2] else {
        panic!("not parallel");
    };
    assert!(matches!(branches[0], Step::Act { .. }));
    assert!(matches!(branches[2], Step::Instruct { .. }));
    assert_eq!(exe.check(), Ok(()));
}

#[test]
fn two_actions_in_parallel_cannot_write_the_same_variable() {
    let source = "Program p\n\nIn parallel:\n  Read a, into x\n  Read b, into x\nReturn x\n";
    let error = compile(source, &Phrases::new(&one_node()).unwrap()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "line 5: two branches of In parallel write x"
    );
}

#[test]
fn a_quoted_mark_does_not_end_an_action() {
    let Step::Act { into, text, .. } = act("Tell the operator \"a, into b\"") else {
        panic!("not an action");
    };
    assert_eq!(into, None);
    assert_eq!(text, "Tell the operator \"a, into b\"");
}

fn going(class: OpClass) -> Vec<OpSpec> {
    let send = OpSpec {
        class,
        mode: None,
        destinations: vec!["to".to_owned()],
        ..op("mail.send", "Send {content} to {to}", &["content", "to"])
    };
    let post = OpSpec {
        class,
        mode: None,
        destinations: vec!["url".to_owned()],
        ..op("hook.post", "Post {content} on {url}", &["content", "url"])
    };
    vec![send, post]
}

fn going_problem(class: OpClass, line: &str) -> String {
    with(&going(class), line).unwrap_err().message
}

#[test]
fn a_declared_destination_is_written_without_quotes() {
    for class in [
        OpClass::Observe,
        OpClass::Change,
        OpClass::Emit,
        OpClass::Commit,
    ] {
        let exe = with(&going(class), "Send {note} to team@example.com").unwrap();
        let Step::Act { arguments, can, .. } = &exe.body[0] else {
            panic!("not an action: {:?}", exe.body[0]);
        };
        assert_eq!(arguments["to"], [text("team@example.com")]);
        assert_eq!(arguments["content"], [var("note")]);
        assert_eq!(can[0].to_string(), "mail.send");
    }
}

#[test]
fn free_text_cannot_choose_a_declared_destination() {
    for class in [OpClass::Observe, OpClass::Change, OpClass::Execute] {
        for to in ["{note}", "team-{note}"] {
            assert_eq!(
                going_problem(class, &format!("Send \"hi\" to {to}")),
                "note is text and cannot choose <to>: give it a type with few values, such as one of a or b"
            );
        }
    }
}

#[test]
fn a_closed_type_completes_a_declared_destination_that_stays_inside() {
    for class in [OpClass::Observe, OpClass::Change, OpClass::Execute] {
        let exe = with(&going(class), "Send {note} to team-{kind}").unwrap();
        let Step::Act { arguments, .. } = &exe.body[0] else {
            panic!("not an action: {:?}", exe.body[0]);
        };
        assert_eq!(arguments["to"], [text("team-"), var("kind")]);
        assert_eq!(
            going_problem(class, "Send {note} to {kind}"),
            "write the start of <to> before {kind}: a variable cannot choose it"
        );
    }
}

#[test]
fn where_something_leaves_or_commits_is_written_whole() {
    for class in [OpClass::Emit, OpClass::Commit] {
        for (line, hole) in [
            ("Send \"hi\" to team-{kind}", "to"),
            ("Send \"hi\" to {kind}", "to"),
            ("Post \"hi\" on https://example.com/{kind}", "url"),
        ] {
            assert_eq!(
                going_problem(class, line),
                format!("write the whole <{hole}>: {{kind}} cannot choose who receives this")
            );
        }
        assert_eq!(
            going_problem(class, "Send \"hi\" to {note}"),
            "write the whole <to>: {note} cannot choose who receives this"
        );
        let exe = with(&going(class), "Post {note} on https://example.com/x").unwrap();
        assert_eq!(exe.can[0].scope, Some(Scope::host("example.com").unwrap()));
    }
}

#[test]
fn what_is_left_over_after_an_action_does_not_compile() {
    for (line, left) in [
        (
            "Read docs/a.txt, using fs, using notes, as an integer, into it",
            ", using notes, as an integer, into it",
        ),
        ("Read docs/a.txt, using fs, using notes", ", using notes"),
        (
            "Tell the operator \"hi\", using the kernel, using bogus, into it",
            ", using bogus, into it",
        ),
    ] {
        assert_eq!(
            problem(line),
            format!(
                "`{left}` is left over: an action ends with , using <node>, as <type>, into <name>, once each and in that order"
            )
        );
    }
    for (line, left) in [
        (
            "Read docs/a.txt, as an integer, using fs, into it",
            "an integer, using fs",
        ),
        (
            "Read docs/a.txt, as an integer, as text, into it",
            "an integer, as text",
        ),
        (
            "Read docs/a.txt, as an integer, into other, into it",
            "an integer, into other",
        ),
        ("Read docs/a.txt, into other, into it", "other, into it"),
        ("Read docs/a.txt, into other, using fs", "other, using fs"),
        (
            "Read docs/a.txt, into other, as an integer",
            "other, as an integer",
        ),
    ] {
        let message = problem(line);
        assert!(message.contains(&format!("{left:?}")), "{line}: {message}");
    }
}

#[test]
fn every_ending_of_an_action_fits_in_one_line() {
    let line = "Read docs/a.txt, using fs, as an entry with name and size (integer), into it";
    let Step::Act { into, schema, .. } = act(line) else {
        panic!("not an action");
    };
    assert_eq!(into.as_deref(), Some("it"));
    assert_eq!(
        schema.describe(),
        "an object with name (text) and size (integer)"
    );
}

#[test]
fn a_path_is_written_without_quotes() {
    for path in [
        "\"notes/a.txt\"",
        "'notes/a.txt'",
        "`notes/a.txt`",
        "\u{201c}notes/a.txt\u{201d}",
        "notes/\"a\".txt",
        "\"notes/{file}\"",
        "\u{2018}notes/a.txt\u{2019}",
        "notes/\u{201c}a\u{201d}.txt",
    ] {
        assert_eq!(
            problem(&format!("Save \"hello\" to {path}")),
            format!("write the path `{path}` without quotes")
        );
    }
}

#[test]
fn a_path_can_have_an_apostrophe() {
    for path in [
        "notes/ana's.txt",
        "notes/ana\u{2019}s.txt",
        "'tis/late.txt",
        "notes/boys'",
    ] {
        assert_eq!(
            arguments(&format!("Save \"hello\" to {path}"))["path"],
            [text(path)]
        );
    }
}

#[test]
fn an_ipv6_address_is_not_a_site() {
    for url in [
        "http://[2001:db8::1]/status",
        "https://[::1]:8080/{day}",
        "http://[::1]",
    ] {
        assert_eq!(
            problem(&format!("Fetch {url}, into it")),
            format!(
                "`{url}` names an IPv6 address, which is not supported: write the name of a host or an IPv4 address"
            )
        );
    }
    assert_eq!(
        can("Fetch http://127.0.0.1:8080/status, into it"),
        ["http.get on 127.0.0.1"]
    );
}
