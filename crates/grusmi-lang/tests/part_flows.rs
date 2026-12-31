mod support;

use grusmi_abi::flows::{Flow, flows, refusal};
use grusmi_abi::{Executable, Step};
use grusmi_lang::{Parts, Phrases, compile};
use support::world;

fn phrases(parts: &[(&str, &str)]) -> Phrases {
    let parts: Parts = parts
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect();
    Phrases::new(&world()).unwrap().with_parts(parts)
}

fn built(source: &str, parts: &[(&str, &str)]) -> Executable {
    compile(source, &phrases(parts)).unwrap_or_else(|error| panic!("{error}"))
}

fn found(executable: &Executable) -> Vec<(String, String, bool, bool)> {
    let phrases = phrases(&[]);
    let mut told: Vec<_> = flows(executable, &|op| phrases.facts(op))
        .into_iter()
        .map(
            |Flow {
                 source,
                 sink,
                 confidential,
                 untrusted,
                 ..
             }| {
                (
                    source.to_string(),
                    sink.to_string(),
                    confidential,
                    untrusted,
                )
            },
        )
        .collect();
    told.sort();
    told
}

fn refused(executable: &Executable) -> Option<String> {
    let phrases = phrases(&[]);
    refusal(executable, &|op| phrases.facts(op))
}

#[test]
fn a_secret_stays_a_secret_through_a_part() {
    let part = "To polish {draft}\nInput draft: a text\n\nRewrite {draft} for anyone, into text\nReturn text\n";
    let source = "Program p\n\nRead inbox/a.txt, using fs, into secret\nPolish {secret}, using ./polish, into answer\nSend {answer} to bob@example.com\n";
    let joined = built(source, &[("polish", part)]);
    assert_eq!(
        found(&joined),
        [
            (
                "inbox/a.txt".to_owned(),
                "bob@example.com".to_owned(),
                true,
                true
            ),
            (
                "model".to_owned(),
                "bob@example.com".to_owned(),
                false,
                true
            ),
        ]
    );
    assert_eq!(
        refused(&joined).as_deref(),
        Some(
            "p:5 sends inbox/a.txt to bob@example.com; add: Share inbox/a.txt with bob@example.com"
        )
    );
}

#[test]
fn what_a_part_reads_by_itself_is_not_public_outside() {
    let part = "To note {topic}\nInput topic: a file name\n\nRead inbox/{topic}, using fs, into note\nReturn note\n";
    let source = "Program p\nInput topic (public): a file name\n\nNote {topic}, using ./note, into found\nSend {found} to bob@example.com\n";
    let joined = built(source, &[("note", part)]);
    assert!(
        refused(&joined)
            .unwrap()
            .contains("inbox/ to bob@example.com")
    );
}

#[test]
fn a_leak_inside_a_part_is_told_with_its_file() {
    let part =
        "To tell bob {thing}\nInput thing: a text\n\nThink\nSend {thing} to bob@example.com\n";
    let source = "Program p\nAllow ana/tell to mail.send to bob@example.com, up to 1 message\n\nRead inbox/a.txt, using fs, into secret\nTell bob {secret}, using ana/tell\n";
    let joined = built(source, &[("ana/tell", part)]);
    assert_eq!(
        refused(&joined).as_deref(),
        Some(
            "ana/tell:5 sends inbox/a.txt to bob@example.com; add: Share inbox/a.txt with bob@example.com"
        )
    );
}

#[test]
fn a_name_inside_a_part_cannot_wash_a_secret_with_the_same_name() {
    let part = "To greet {who}\nInput who: a text\n\nWrite a poem, into secret\nGreet {who} with {secret}, into text\nReturn text\n";
    let source = "Program p\nInput name (public): a text\n\nRead inbox/a.txt, using fs, into secret\nGreet {name}, using ./greet, into hello\nSend {hello} to bob@example.com\nSend {secret} to bob@example.com\n";
    let joined = built(source, &[("greet", part)]);
    let phrases = phrases(&[]);
    let leaving: Vec<(u32, String, bool)> = flows(&joined, &|op| phrases.facts(op))
        .into_iter()
        .map(|flow| (flow.line, flow.source.to_string(), flow.confidential))
        .collect();
    assert_eq!(
        leaving,
        [
            (6, "name".to_owned(), false),
            (6, "model".to_owned(), false),
            (7, "inbox/a.txt".to_owned(), true),
        ]
        .into_iter()
        .collect::<Vec<_>>()
    );
}

#[test]
fn a_result_of_a_part_cannot_wash_a_name_that_already_had_a_secret() {
    let part =
        "To greet {who}\nInput who: a text\n\nWrite a poem to {who}, into text\nReturn text\n";
    let source = "Program p\nInput name (public): a text\n\nRead inbox/a.txt, using fs, into note\nDecide what {note} is: a or b, into kind\nIf kind is a:\n  Greet {name}, using ./greet, into note\nSend {note} to bob@example.com\n";
    let joined = built(source, &[("greet", part)]);
    assert!(found(&joined).contains(&(
        "inbox/a.txt".to_owned(),
        "bob@example.com".to_owned(),
        true,
        true
    )));
}

#[test]
fn a_part_inside_a_secret_branch_sends_the_secret() {
    let part =
        "To ping {who}\nInput who: a text\n\nSend \"hi\" to bob@example.com\nThink about {who}\n";
    let source = "Program p\nInput name (public): a text\n\nRead inbox/a.txt, using fs, into note\nDecide what {note} is: a or b, into kind\nIf kind is a:\n  Ping {name}, using ./ping\n";
    let joined = built(source, &[("ping", part)]);
    assert!(
        refused(&joined)
            .unwrap()
            .starts_with("ping:4 sends inbox/a.txt")
    );
}

#[test]
fn an_untrusted_text_cannot_choose_a_place_through_a_part() {
    let part = |kind: &str| {
        format!(
            "To keep {{thing}} in {{file}}\nInput thing: a text\nInput file: {kind}\n\nSave {{thing}} to out/{{file}}, using fs\n"
        )
    };
    let source = "Program p\n\nRead inbox/a.txt, using fs, into note\nName a file for {note}, into file\nKeep {note} in {file}, using ./keep\n";
    let as_name = part("a file name");
    let error = compile(source, &phrases(&[("keep", &as_name)])).unwrap_err();
    assert_eq!(
        error.to_string(),
        "p:5: {file} of keep is a file name and file is text"
    );
    let as_text = part("a text");
    let error = compile(source, &phrases(&[("keep", &as_text)])).unwrap_err();
    assert!(
        error
            .to_string()
            .starts_with("keep:5: file is text and cannot choose a path"),
        "{error}"
    );
}

#[test]
fn the_flows_of_a_program_with_parts_are_the_ones_of_the_whole_text() {
    let collect = "To collect {file}\nInput file: a file name\n\nRead inbox/{file}, using fs, into raw\nFor each part of {raw}, collecting found into all:\n  List the names in {part}, as a list of text, into found\nReturn all\n";
    let publish = "To publish {names} if {kind}\nInput names: a list of text\nInput kind: one of a or b\n\nIf kind is a:\n  Fetch https://a.com/{kind}, into page\n  Send {page} to bob@example.com\nOtherwise:\n  Send {names} to ana@example.com\n";
    let joined = "Program p\nInput file: a file name\nInput kind (public): one of a or b\n\nCollect {file}, using ./collect, into raw\nPublish {raw} if {kind}, using ./publish\nSend {kind} to eve@example.com\n";
    let whole = "Program p\nInput file: a file name\nInput kind (public): one of a or b\n\nRead inbox/{file}, using fs, into text\nFor each part of {text}, collecting found into raw:\n  List the names in {part}, as a list of text, into found\nIf kind is a:\n  Fetch https://a.com/{kind}, into page\n  Send {page} to bob@example.com\nOtherwise:\n  Send {raw} to ana@example.com\nSend {kind} to eve@example.com\n";
    let joined = built(joined, &[("collect", collect), ("publish", publish)]);
    assert_eq!(found(&joined), found(&built(whole, &[])));
    assert!(found(&joined).len() > 4);
}

#[test]
fn each_step_has_a_line_of_its_own() {
    fn lines(steps: &[Step], told: &mut Vec<u32>) {
        for step in steps {
            match step {
                Step::Instruct { line, .. }
                | Step::Act { line, .. }
                | Step::Agent { line, .. }
                | Step::Decide { line, .. }
                | Step::Return { line, .. } => told.push(*line),
                Step::Parallel { line, branches } => {
                    told.push(*line);
                    lines(branches, told);
                }
                Step::If {
                    line,
                    then,
                    otherwise,
                    ..
                } => {
                    told.push(*line);
                    lines(then, told);
                    lines(otherwise, told);
                }
                Step::ForEach(repeated) => {
                    told.push(repeated.line);
                    lines(&repeated.body, told);
                }
            }
        }
    }
    let part = "To greet {who}\nInput who: a text\n\nIn parallel:\n  Write a poem to {who}, into poem\n  Write a joke to {who}, into joke\nJoin {poem} and {joke}, into text\nReturn text\n";
    let source = "Program p\nInput a: a text\nInput b: a text\n\nGreet {a}, using ./greet, into one\nGreet {b}, using ./greet, into two\nJoin {one} and {two}, into all\nReturn all\n";
    let joined = built(source, &[("greet", part)]);
    let mut told = Vec::new();
    lines(&joined.body, &mut told);
    let count = told.len();
    told.sort_unstable();
    told.dedup();
    assert_eq!(told.len(), count);
    assert_eq!(count, 10);
}

#[test]
fn a_name_inside_a_part_does_not_hide_what_the_program_shares() {
    let greet = "To greet {who}\nInput who: a text\n\nWrite a poem to {who}, into note\nRewrite {note}, into answer\nReturn answer\n";
    let source = "Program p\nInput x (public): a text\nShare inbox/a.txt with bob@example.com\n\nRead inbox/a.txt, using fs, into note\nGreet {x}, using ./greet, into hello\nSend {note} to bob@example.com\nReturn hello\n";
    let phrases = Phrases::new(&world())
        .unwrap()
        .with_parts([("greet".to_owned(), greet.to_owned())].into());
    let joined = compile(source, &phrases).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(joined.shares.len(), 1);
}
