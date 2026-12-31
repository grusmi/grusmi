mod support;

use grusmi_abi::exe::Share;
use grusmi_abi::flows::{flows, leaks};
use grusmi_abi::{Executable, Schema};
use grusmi_lang::{CompileError, Phrases, compile};
use support::{wide_world, world};

const REPORTS: &str = "Program p\nInput file: x, as a file name\nShare reports/ with team@example.com\nShare file with team@example.com\n\nRead reports/{file}, using fs, into report\nSend {report} to team@example.com\nReturn report\n";

fn read(source: &str) -> Result<Executable, CompileError> {
    compile(source, &Phrases::new(&world()).unwrap())
}

fn problem(source: &str) -> (u32, String) {
    let error = read(source).unwrap_err();
    (error.line, error.message)
}

#[test]
fn a_share_names_what_leaves_and_where_it_goes() {
    let executable = read(REPORTS).unwrap();
    let share = |line: u32, source: &str, node: Option<&str>| Share {
        line,
        source: source.to_owned(),
        source_node: node.map(str::to_owned),
        destination: "team@example.com".to_owned(),
        destination_node: Some("mail".to_owned()),
    };
    assert_eq!(
        executable.shares,
        [share(3, "reports/", Some("fs")), share(4, "file", None)]
    );
    let phrases = Phrases::new(&world()).unwrap();
    let found = flows(&executable, &|op| phrases.facts(op));
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|flow| flow.shared && flow.confidential));
}

#[test]
fn a_program_without_shares_compiles_and_its_flows_are_open() {
    let source = REPORTS
        .replace("Share reports/ with team@example.com\n", "")
        .replace("Share file with team@example.com\n", "");
    let phrases = Phrases::new(&world()).unwrap();
    let executable = read(&source).unwrap();
    assert!(executable.shares.is_empty());
    assert!(
        flows(&executable, &|op| phrases.facts(op))
            .iter()
            .all(|flow| !flow.shared)
    );
}

#[test]
fn a_share_goes_anywhere_in_the_header() {
    let source = "Program p\nGoal: x\nShare note with a.com\nInput note: x, as one of a or b\nShare model with team@example.com\n\nFetch https://a.com/{note}\nWrite a poem, into poem\nSend {poem} to team@example.com\nReturn poem\n";
    let lines: Vec<u32> = read(source)
        .unwrap()
        .shares
        .iter()
        .map(|share| share.line)
        .collect();
    assert_eq!(lines, [3, 5]);
}

#[test]
fn every_kind_of_source_can_be_shared() {
    let source = "Program p\nInput note: x\nShare note with team@example.com\nShare a.com with team@example.com\nShare mail with team@example.com\nShare operator with team@example.com\nShare model with team@example.com\nShare docs/a.txt with team@example.com\n\nFetch https://a.com/x, into page\nCheck the mail, into mail\nAsk the operator \"What?\", into answer\nRead docs/a.txt, using fs, into doc\nWrite with {page}, {mail}, {answer}, {doc} and {note}, into text\nSend {text} to team@example.com\nReturn text\n";
    let phrases = Phrases::new(&world()).unwrap();
    let executable = read(source).unwrap();
    let found = flows(&executable, &|op| phrases.facts(op));
    assert_eq!(found.len(), 6);
    assert!(found.iter().all(|flow| flow.shared));
}

#[test]
fn a_share_that_matches_no_flow_does_not_compile() {
    for (written, wrong) in [
        (
            "Share reports/ with team@example.com",
            "Share briefs/ with team@example.com",
        ),
        (
            "Share reports/ with team@example.com",
            "Share reports/ with other@example.com",
        ),
        (
            "Share reports/ with team@example.com",
            "Share reports/a.txt with team@example.com",
        ),
        (
            "Share reports/ with team@example.com",
            "Share report with team@example.com",
        ),
    ] {
        let source = REPORTS.replace(written, wrong);
        let (from, to) = wrong["Share ".len()..].split_once(" with ").unwrap();
        assert_eq!(
            problem(&source),
            (
                3,
                format!("no data of {from} goes to {to} in this program: remove the Share")
            )
        );
    }
}

#[test]
fn a_share_reads_one_source_and_one_destination() {
    for wrong in [
        "Share",
        "Share reports/",
        "Share reports/ to team@example.com",
        "Share with team@example.com",
        "Share reports/ with",
        "Share the reports with team@example.com",
        "Share reports/ with team@example.com and ana@example.com",
        "Share reports/, file with team@example.com",
    ] {
        let source = REPORTS.replace("Share reports/ with team@example.com", wrong);
        assert_eq!(
            problem(&source),
            (
                3,
                "a share must read Share <source> with <destination>".to_owned()
            ),
            "{wrong}"
        );
    }
}

#[test]
fn a_share_written_twice_does_not_compile() {
    let line = "Share reports/ with team@example.com\n";
    assert_eq!(
        problem(&REPORTS.replace(line, &line.repeat(2))),
        (
            4,
            "this program already shares reports/ with team@example.com".to_owned()
        )
    );
}

#[test]
fn a_share_goes_before_the_first_step() {
    let late = "Program p\n\nThink, into thought\nShare thought with a.com\nReturn thought\n";
    let inside = "Program p\n\nIn parallel:\n  Think, into thought\n  Share thought with a.com\nReturn thought\n";
    let message = "Share goes in the header, before the first step; to ask a model instead, start with another word";
    assert_eq!(problem(late), (4, message.to_owned()));
    assert_eq!(problem(inside), (5, message.to_owned()));
    let indented = REPORTS.replace("Share file", "  Share file");
    assert_eq!(
        problem(&indented),
        (4, "header lines cannot be indented".to_owned())
    );
}

#[test]
fn a_word_that_starts_like_share_is_not_a_share() {
    assert!(read("Program p\n\nShares are up, into text\nReturn text\n").is_ok());
}

#[test]
fn a_name_that_means_two_sources_does_not_compile() {
    for (name, other) in [
        ("model", "what a model writes"),
        ("operator", "what the operator answers"),
        ("mail", "what the node mail gives"),
    ] {
        let source = format!(
            "Program p\nInput {name}: x\nShare {name} with team@example.com\n\nCheck the mail, into letters\nAsk the operator \"What?\", into answer\nWrite with {{{name}}}, {{answer}} and {{letters}}, into text\nSend {{text}} to team@example.com\nReturn text\n"
        );
        assert_eq!(
            problem(&source),
            (
                3,
                format!(
                    "{name} is an input and also {other}: rename the input to share one of them"
                )
            )
        );
    }
}

const TWO_NODES: &str = "Program p\nShare reports/ with team@example.com\n\nRead reports/a.txt, using fs, into one\nRead reports/b.txt, using vault, into two\nSummarize {one} and {two}, into both\nSend {both} to team@example.com\nReturn both\n";
const TWO_SENDERS: &str = "Program p\nInput note: x\nShare note with team\n\nSend {note} to team\nPost {note} to team\nReturn note\n";

fn widely(source: &str) -> Result<Executable, String> {
    compile(source, &Phrases::new(&wide_world()).unwrap()).map_err(|error| error.to_string())
}

fn open_flows(source: &str) -> Vec<String> {
    let phrases = Phrases::new(&wide_world()).unwrap();
    leaks(&widely(source).unwrap(), &|op| phrases.facts(op))
}

#[test]
fn a_share_that_names_a_folder_of_two_nodes_does_not_compile() {
    assert_eq!(
        widely(TWO_NODES).unwrap_err(),
        "line 2: reports/ is in fs and vault: choose one with Share reports/ in fs with team@example.com or Share reports/ in vault with team@example.com"
    );
    let quiet = TWO_NODES.replace(
        "Summarize {one} and {two}",
        "Tell the operator {two}\nSum up {one}",
    );
    assert!(widely(&quiet).unwrap_err().contains("is in fs and vault"));
}

#[test]
fn a_share_covers_only_the_node_it_chooses() {
    let of = |line: &str| TWO_NODES.replace("Share reports/ with team@example.com", line);
    assert_eq!(
        open_flows(&of("Share reports/ in fs with team@example.com")),
        [
            "line 7 sends reports/b.txt to team@example.com; add: Share reports/b.txt with team@example.com"
        ]
    );
    let both =
        "Share reports/ in fs with team@example.com\nShare reports/ in vault with team@example.com";
    assert_eq!(open_flows(&of(both)), Vec::<String>::new());
    for wrong in ["site", "mail"] {
        assert_eq!(
            widely(&of(&format!(
                "Share reports/ in {wrong} with team@example.com"
            )))
            .unwrap_err(),
            format!(
                "line 2: no data of reports/ in {wrong} goes to team@example.com in this program: remove the Share"
            )
        );
    }
}

#[test]
fn a_missing_share_names_the_node_when_two_have_the_place() {
    let source = TWO_NODES
        .replace("Share reports/ with team@example.com\n", "")
        .replace("reports/b.txt", "reports/a.txt");
    assert_eq!(
        open_flows(&source),
        [
            "line 6 sends reports/a.txt in fs to team@example.com; add: Share reports/a.txt in fs with team@example.com",
            "line 6 sends reports/a.txt in vault to team@example.com; add: Share reports/a.txt in vault with team@example.com",
        ]
    );
}

#[test]
fn a_share_with_an_address_of_two_nodes_does_not_compile() {
    assert_eq!(
        widely(TWO_SENDERS).unwrap_err(),
        "line 3: team is served by mail and social: choose one with Share note with team in mail or Share note with team in social"
    );
    let chosen = TWO_SENDERS.replace("with team", "with team in social");
    assert_eq!(
        open_flows(&chosen),
        ["line 5 sends note to team in mail; add: Share note with team in mail"]
    );
}

#[test]
fn a_host_is_the_same_place_for_every_node() {
    let source = "Program p\nInput note: x\nShare note with a.com\n\nDecide what {note} is: b or c, into kind\nFetch https://a.com/{kind}\nPublish {note} on https://a.com/x\nReturn note\n";
    let ops: Vec<_> = wide_world()
        .into_iter()
        .map(|op| grusmi_abi::device::OpSpec {
            class: if op.name == "hook.post" {
                grusmi_abi::device::OpClass::Emit
            } else {
                op.class
            },
            ..op
        })
        .collect();
    let phrases = Phrases::new(&ops).unwrap();
    let executable = compile(source, &phrases).unwrap();
    assert_eq!(
        leaks(&executable, &|op| phrases.facts(op)),
        Vec::<String>::new()
    );
}

#[test]
fn a_name_with_two_meanings_does_not_compile_even_if_only_one_leaves() {
    for (name, read, other) in [
        (
            "salary",
            "Read salary, using fs, into data",
            "a file or a folder",
        ),
        (
            "model",
            "Read a.txt, using fs, into data",
            "what a model writes",
        ),
        (
            "operator",
            "Read a.txt, using fs, into data",
            "what the operator answers",
        ),
        (
            "mail",
            "Check the mail, into data",
            "what the node mail gives",
        ),
    ] {
        let source = format!(
            "Program p\nInput {name}: x\nShare {name} with team@example.com\n\n{read}\nSend {{data}} to team@example.com\nTell the operator {{{name}}}\nReturn \"done\"\n"
        );
        assert_eq!(
            problem(&source),
            (
                3,
                format!(
                    "{name} is an input and also {other}: rename the input to share one of them"
                )
            )
        );
    }
    let file = "Program p\nShare model with team@example.com\n\nRead model, using fs, into data\nSend {data} to team@example.com\nReturn data\n";
    assert_eq!(
        problem(file),
        (
            2,
            "model is a file or a folder and also what a model writes: a Share names only one"
                .to_owned()
        )
    );
}

#[test]
fn a_share_of_the_same_host_in_other_letters_is_written_twice() {
    let source = "Program p\nInput kind: x, as one of a or b\nShare kind with A.com\nShare kind with a.com\n\nFetch https://a.com/{kind}, into page\nReturn page\n";
    assert_eq!(
        problem(source),
        (4, "this program already shares kind with a.com".to_owned())
    );
    let files = "Program p\nShare A.txt with team@example.com\nShare a.txt with team@example.com\n\nRead A.txt, using fs, into one\nRead a.txt, using fs, into two\nJoin {one} and {two}, into both\nSend {both} to team@example.com\nReturn both\n";
    assert!(read(files).is_ok());
}

#[test]
fn an_address_keeps_its_letters_next_to_a_site_with_the_same_name() {
    let source = "Program p\nInput note: x\nInput kind (public): x, as one of a or b\nShare note with TEAM in mail\n\nFetch https://team/{kind}, into page\nSend {note} to TEAM\nReturn page\n";
    let executable = read(source).unwrap();
    assert_eq!(executable.shares[0].destination, "TEAM");
}

#[test]
fn an_input_is_public_when_the_program_says_it() {
    let read = |line: &str| {
        read(&format!(
            "Program p\n{line}\n\nTell the operator {{city}}\nReturn city\n"
        ))
    };
    let open = read("Input city (public): where, as one of lima or quito").unwrap();
    assert!(open.inputs[0].public);
    assert_eq!(open.inputs[0].name, "city");
    assert_eq!(open.inputs[0].description, "where");
    assert!(matches!(open.inputs[0].schema, Schema::OneOf(_)));
    assert!(!read("Input city: where").unwrap().inputs[0].public);
    assert!(!read("Input city: where (public)").unwrap().inputs[0].public);
    for (line, name) in [
        ("Input city (secret): where", "city (secret)"),
        ("Input city(public): where", "city(public)"),
        ("Input city (public) x: where", "city (public) x"),
        ("Input (public): where", "(public)"),
    ] {
        assert_eq!(
            read(line).unwrap_err().message,
            format!("invalid input name: {name:?}")
        );
    }
}
