mod support;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::{Capability, Piece, Scope, Share};
use grusmi_abi::flows::{Flow, OpFacts, flows, leaks, refusal};
use grusmi_abi::{Confidentiality, Executable, Step};
use grusmi_lang::{Phrases, compile};
use support::world;

const TEAM: &str = "team@example.com";

fn facts(ops: &[OpSpec]) -> impl Fn(&str) -> Option<OpFacts> + '_ {
    |name| ops.iter().find(|op| op.name == name).map(OpSpec::facts)
}

fn program(source: &str) -> Executable {
    compile(source, &Phrases::new(&world()).unwrap())
        .unwrap_or_else(|error| panic!("{source}\n{error}"))
}

fn shown(flow: &Flow) -> String {
    let mark = |set: bool, word: &'static str| if set { word } else { "" };
    format!(
        "{} {} -> {}{}{}{}",
        flow.line,
        flow.source,
        flow.sink,
        mark(flow.confidential, " confidential"),
        mark(flow.untrusted, " untrusted"),
        mark(flow.shared, " shared"),
    )
}

fn share(source: &str, destination: &str) -> Share {
    Share {
        line: 2,
        source: source.to_owned(),
        source_node: source.contains('/').then(|| "fs".to_owned()),
        destination: destination.to_owned(),
        destination_node: Some("mail".to_owned()),
    }
}

fn all(executable: &Executable) -> Vec<String> {
    flows(executable, &facts(&world()))
        .iter()
        .map(shown)
        .collect()
}

fn seen(source: &str) -> Vec<String> {
    all(&program(source))
}

fn tools(list: &str) -> Vec<Capability> {
    list.split(", ").map(|tool| tool.parse().unwrap()).collect()
}

fn thinking(source: &str, list: &str) -> Vec<String> {
    all(&program(source).with_tools(tools(list)))
}

#[test]
fn what_never_leaves_has_no_flow() {
    let source = "Program p\nInput topic: x\n\nRead reports/a.txt, using fs, into report\nSummarize {report} about {topic}, into summary\nSave {summary} to briefs/a.txt, using site\nTell the operator {summary}\nReturn summary\n";
    assert_eq!(seen(source), Vec::<String>::new());
}

#[test]
fn a_text_of_the_program_is_not_a_source() {
    let source =
        "Program p\n\nSend \"hi\" to team@example.com\nFetch https://a.com/x\nReturn \"done\"\n";
    assert_eq!(seen(source), Vec::<String>::new());
}

#[test]
fn a_folder_is_a_source_with_the_level_of_its_node() {
    let source = "Program p\n\nRead reports/a.txt, using fs, into report\nSend {report} to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [format!("4 reports/a.txt -> {TEAM} confidential untrusted")]
    );
    assert_eq!(
        seen(&source.replace("using fs", "using site")),
        [format!("4 reports/a.txt -> {TEAM} untrusted")]
    );
}

#[test]
fn a_file_that_an_input_chooses_brings_the_folder_and_the_input() {
    let source = "Program p\nInput file: x, as a file name\n\nRead reports/{file}, using fs, into report\nSend {report} to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [
            format!("5 reports/ -> {TEAM} confidential untrusted"),
            format!("5 file -> {TEAM} confidential untrusted"),
        ]
    );
}

#[test]
fn a_list_of_files_is_a_source() {
    let source = "Program p\n\nList the files in reports, using fs, into names\nSend {names} to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [format!("4 reports/ -> {TEAM} confidential untrusted")]
    );
}

#[test]
fn a_site_is_a_source_and_the_address_of_the_request_leaves() {
    let source = "Program p\nInput city: x, as one of lima or quito\n\nFetch https://a.com/{city}, into page\nFetch https://b.com/x, into other\nSend {page} to team@example.com\nReturn other\n";
    assert_eq!(
        seen(source),
        [
            "4 city -> a.com confidential".to_owned(),
            format!("6 a.com -> {TEAM} untrusted"),
            format!("6 city -> {TEAM} confidential untrusted"),
        ]
    );
}

#[test]
fn an_operation_without_a_place_is_a_source_named_after_its_node() {
    let source = "Program p\n\nCheck the mail, into mail\nSend {mail} to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [format!("4 mail -> {TEAM} confidential untrusted")]
    );
}

#[test]
fn an_input_is_confidential_unless_the_program_makes_it_public() {
    let source = "Program p\nInput note: x\nInput kind: x, as one of a or b\n\nSend {note} to team@example.com\nSend {kind} to team@example.com\nReturn \"done\"\n";
    let mut executable = program(source);
    assert_eq!(
        all(&executable),
        [
            format!("5 note -> {TEAM} confidential untrusted"),
            format!("6 kind -> {TEAM} confidential"),
        ]
    );
    for input in &mut executable.inputs {
        input.public = true;
    }
    assert_eq!(
        all(&executable),
        [
            format!("5 note -> {TEAM} untrusted"),
            format!("6 kind -> {TEAM}")
        ]
    );
}

#[test]
fn only_a_closed_type_makes_an_input_trusted() {
    let untrusted = |kind: &str| {
        let source = format!(
            "Program p\nInput x: x, as {kind}\n\nSend {{x}} to team@example.com\nReturn \"done\"\n"
        );
        flows(&program(&source), &facts(&world()))[0].untrusted
    };
    for closed in [
        "one of a or b",
        "yes or no",
        "an integer from 1 to 5",
        "a number from 0 to 1",
        "a rating with grade from 1 to 5 and ok (yes or no)",
    ] {
        assert!(!untrusted(closed), "{closed}");
    }
    for open in [
        "text",
        "a file name",
        "an integer",
        "a number",
        "a list of text",
        "a list of one of a or b",
        "a rating with grade from 1 to 5 and why (text)",
    ] {
        assert!(untrusted(open), "{open}");
    }
}

#[test]
fn the_answer_of_the_operator_is_confidential_and_trusted() {
    let source = "Program p\n\nRead reports/a.txt, using site, into report\nAsk the operator {report}, into answer\nSend {answer} to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [
            format!("5 reports/a.txt -> {TEAM}"),
            format!("5 operator -> {TEAM} confidential"),
        ]
    );
}

#[test]
fn a_model_that_read_nothing_is_a_trusted_source() {
    let source =
        "Program p\n\nWrite a poem, into poem\nSend {poem} to team@example.com\nReturn poem\n";
    assert_eq!(seen(source), [format!("4 model -> {TEAM}")]);
}

#[test]
fn a_model_taints_everything_it_read_with_what_it_could_not_trust() {
    let source = "Program p\nInput kind: x, as one of a or b\n\nRead reports/a.txt, using site, into report\nWrite about {report} for {kind}, into text\nSend {text} to team@example.com\nReturn text\n";
    assert_eq!(
        seen(source),
        [
            format!("6 reports/a.txt -> {TEAM} untrusted"),
            format!("6 kind -> {TEAM} confidential untrusted"),
            format!("6 model -> {TEAM} untrusted"),
        ]
    );
}

#[test]
fn a_confidential_text_survives_two_models_and_a_list() {
    let source = "Program p\n\nRead reports/a.txt, using fs, into report\nSummarize {report}, into summary\nList the points of {summary}, as a list of text, into points\nSend {points} to team@example.com\nReturn points\n";
    assert_eq!(
        seen(source),
        [
            format!("6 reports/a.txt -> {TEAM} confidential untrusted"),
            format!("6 model -> {TEAM} untrusted"),
        ]
    );
}

#[test]
fn a_closed_type_gives_trust_and_keeps_the_secret() {
    let types = [
        "Decide the kind of {report}: a or b, into it",
        "Rate {report}, as an integer from 1 to 5, into it",
        "Judge {report}, as yes or no, into it",
        "Read reports/b.txt, using fs, as one of a or b, into it",
    ];
    for line in types {
        let source = format!(
            "Program p\n\nRead reports/a.txt, using fs, into report\n{line}\nSend {{it}} to team@example.com\nReturn report\n"
        );
        let found = flows(&program(&source), &facts(&world()));
        assert!(!found.is_empty(), "{line}");
        assert!(found.iter().all(|flow| !flow.untrusted), "{line}");
        assert!(found.iter().any(|flow| flow.confidential), "{line}");
    }
}

#[test]
fn a_number_without_a_range_is_not_a_bridge() {
    let source = "Program p\n\nRead reports/a.txt, using site, into report\nCount {report}, as an integer, into it\nSend {it} to team@example.com\nReturn report\n";
    assert_eq!(
        seen(source),
        [
            format!("5 reports/a.txt -> {TEAM} untrusted"),
            format!("5 model -> {TEAM} untrusted"),
        ]
    );
}

#[test]
fn a_rewritten_variable_forgets_what_it_was() {
    let source = "Program p\n\nRead reports/a.txt, using fs, into text\nSend {text} to one@example.com\nWrite a poem, into text\nSend {text} to team@example.com\nReturn text\n";
    assert_eq!(
        seen(source),
        [
            "4 reports/a.txt -> one@example.com confidential untrusted".to_owned(),
            format!("6 model -> {TEAM}"),
        ]
    );
}

const CONDITION: &str = "Program p\nInput urgent: x, as yes or no\n\nIf urgent is yes:\n  Send \"now\" to a@example.com\nOtherwise:\n  Send \"later\" to b@example.com\nSend \"end\" to c@example.com\nReturn \"done\"\n";

#[test]
fn what_leaves_under_a_condition_tells_the_condition() {
    assert_eq!(
        seen(CONDITION),
        [
            "5 urgent -> a@example.com confidential",
            "7 urgent -> b@example.com confidential",
        ]
    );
}

#[test]
fn a_nested_condition_counts_with_the_ones_around_it() {
    let source = "Program p\nInput urgent: x, as yes or no\nInput kind: x, as one of a or b\n\nIf urgent is yes:\n  Tell the operator \"now\"\nOtherwise:\n  If kind is a:\n    Tell the operator \"a\"\n  Otherwise:\n    Send \"later\" to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [
            format!("11 kind -> {TEAM} confidential"),
            format!("11 urgent -> {TEAM} confidential"),
        ]
    );
}

#[test]
fn a_condition_over_text_is_not_trusted() {
    let source = "Program p\nInput note: x\n\nIf note is urgent:\n  Send \"now\" to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [format!("5 note -> {TEAM} confidential untrusted")]
    );
}

#[test]
fn a_condition_over_a_closed_field_is_trusted() {
    let source = "Program p\nInput report: x, as a rating with grade from 1 to 5 and why (text)\n\nIf report grade is 3 or more:\n  Send \"now\" to team@example.com\nIf report why is urgent:\n  Send \"now\" to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [
            format!("5 report -> {TEAM} confidential"),
            format!("7 report -> {TEAM} confidential untrusted"),
        ]
    );
}

#[test]
fn a_variable_rewritten_in_a_branch_keeps_both_pasts_and_the_condition() {
    let source = "Program p\nInput urgent: x, as yes or no\n\nRead reports/a.txt, using fs, into text\nIf urgent is yes:\n  Fetch https://a.com/x, into text\nSend {text} to team@example.com\nReturn text\n";
    let both = [
        "6 urgent -> a.com confidential".to_owned(),
        format!("7 reports/a.txt -> {TEAM} confidential untrusted"),
        format!("7 a.com -> {TEAM} untrusted"),
        format!("7 urgent -> {TEAM} confidential untrusted"),
    ];
    assert_eq!(seen(source), both);
    let otherwise = source.replace(
        "is yes:\n",
        "is yes:\n  Tell the operator \"x\"\nOtherwise:\n",
    );
    let moved: Vec<String> = both
        .iter()
        .map(|flow| flow.replace("7 ", "9 ").replace("6 ", "8 "))
        .collect();
    assert_eq!(seen(&otherwise), moved);
}

#[test]
fn a_variable_rewritten_in_both_branches_forgets_what_it_was() {
    let source = "Program p\nInput urgent: x, as yes or no\n\nRead reports/a.txt, using fs, into text\nTell the operator {text}\nIf urgent is yes:\n  Read x.txt, using site, into text\nOtherwise:\n  Read y.txt, using site, into text\nSend {text} to team@example.com\nReturn text\n";
    assert_eq!(
        seen(source),
        [
            format!("10 x.txt -> {TEAM} untrusted"),
            format!("10 y.txt -> {TEAM} untrusted"),
            format!("10 urgent -> {TEAM} confidential untrusted"),
        ]
    );
}

#[test]
fn an_early_return_makes_the_rest_of_the_program_depend_on_its_condition() {
    let source = "Program p\nInput urgent: x, as yes or no\nInput kind: x, as one of a or b\n\nIf kind is a:\n  If urgent is yes:\n    Return \"stopped\"\nSend \"end\" to team@example.com\nReturn \"done\"\n";
    let both = [
        format!("8 kind -> {TEAM} confidential"),
        format!("8 urgent -> {TEAM} confidential"),
    ];
    assert_eq!(seen(source), both);
    let otherwise = source.replace(
        "    Return \"stopped\"\n",
        "    Tell the operator \"x\"\n  Otherwise:\n    Return \"stopped\"\n",
    );
    let moved: Vec<String> = both.iter().map(|flow| flow.replace("8 ", "10 ")).collect();
    assert_eq!(seen(&otherwise), moved);
}

#[test]
fn the_branches_of_a_parallel_block_do_not_see_each_other() {
    let source = "Program p\n\nWrite a poem, into text\nTell the operator {text}\nIn parallel:\n  Read reports/a.txt, using fs, into text\n  Send {text} to a@example.com\nSend {text} to b@example.com\nReturn text\n";
    assert_eq!(
        seen(source),
        [
            "7 model -> a@example.com",
            "8 reports/a.txt -> b@example.com confidential untrusted",
        ]
    );
}

#[test]
fn a_file_of_the_program_remembers_what_was_saved_in_it() {
    let saved = |into: &str, from: &str| {
        let source = format!(
            "Program p\nInput note: x\n\nSave {{note}} to {into}, using site\nRead {from}, using site, into text\nSend {{text}} to team@example.com\nReturn text\n"
        );
        seen(&source).contains(&format!("6 note -> {TEAM} confidential untrusted"))
    };
    assert!(saved("out/a.txt", "out/a.txt"));
    assert!(!saved("out/a.txt", "out/b.txt"));
    assert!(!saved("out/a.txt", "other/a.txt"));
    let chosen = "Program p\nInput note: x\nInput file: x, as a file name\n\nSave {note} to out/{file}, using site\nRead out/b.txt, using site, into text\nList the files in out, using site, into names\nSend {text} to a@example.com\nSend {names} to b@example.com\nReturn text\n";
    for sink in ["8 note -> a@example.com", "9 note -> b@example.com"] {
        let wanted = format!("{sink} confidential untrusted");
        assert!(seen(chosen).contains(&wanted), "{:?}", seen(chosen));
    }
}

#[test]
fn a_file_saved_in_parallel_with_its_reading_counts() {
    let source = "Program p\nInput note: x\n\nIn parallel:\n  Read b.txt, using site, into text\n  Save {note} to a.txt, using site\nIn parallel:\n  Read c.txt, using site, into other\n  Save {text} to c.txt, using site\n  Read a.txt, using site, into text\nSend {other} to a@example.com\nSend {text} to b@example.com\nReturn text\n";
    let found = seen(source);
    for wanted in [
        "11 b.txt -> a@example.com untrusted",
        "12 note -> b@example.com confidential untrusted",
    ] {
        assert!(found.iter().any(|flow| flow == wanted), "{found:?}");
    }
}

const TOOLED: &str = "Program p\nInput note: x\n\nWork on {note}, into text\nReturn text\n";

#[test]
fn a_model_with_tools_can_send_all_it_can_see() {
    let found = thinking(TOOLED, "fs.read in reports/, http.get on a.com");
    assert_eq!(
        found,
        [
            "4 reports/ -> a.com confidential untrusted",
            "4 a.com -> a.com untrusted",
            "4 note -> a.com confidential untrusted",
            "4 model -> a.com untrusted",
        ]
    );
}

#[test]
fn a_model_with_tools_that_only_look_sends_nothing_and_brings_everything() {
    let source = "Program p\nInput kind: x, as one of a or b\n\nWork on {kind}, into text\nSend {text} to team@example.com\nReturn text\n";
    assert_eq!(
        thinking(source, "fs.read in reports/, site.list"),
        [
            format!("5 reports/ -> {TEAM} confidential untrusted"),
            format!("5 site -> {TEAM} untrusted"),
            format!("5 kind -> {TEAM} confidential untrusted"),
            format!("5 model -> {TEAM} untrusted"),
        ]
    );
}

#[test]
fn a_tool_without_a_place_can_send_anywhere() {
    let source =
        "Program p\nInput kind: x, as one of a or b\n\nWork on {kind}, into text\nReturn text\n";
    assert_eq!(
        thinking(source, "mail.send, http.get"),
        [
            "4 http -> any destination of http.get untrusted",
            "4 mail -> any destination of http.get untrusted",
            "4 kind -> any destination of http.get confidential untrusted",
            "4 model -> any destination of http.get untrusted",
            "4 http -> any destination of mail.send untrusted",
            "4 mail -> any destination of mail.send untrusted",
            "4 kind -> any destination of mail.send confidential untrusted",
            "4 model -> any destination of mail.send untrusted",
        ]
    );
}

#[test]
fn a_model_with_tools_under_a_condition_tells_the_condition() {
    let source = "Program p\nInput urgent: x, as yes or no\n\nIf urgent is yes:\n  Look around\nReturn \"done\"\n";
    assert_eq!(
        thinking(source, "http.get on a.com"),
        [
            "5 a.com -> a.com untrusted",
            "5 urgent -> a.com confidential untrusted",
            "5 model -> a.com untrusted",
        ]
    );
}

#[test]
fn a_model_that_remembers_brings_secrets_nobody_can_trust() {
    let source = "Program p\n\nWork, into text\nSend {text} to team@example.com\nReturn text\n";
    assert_eq!(
        thinking(source, "sys_mem_read"),
        [format!("4 model -> {TEAM} confidential untrusted")]
    );
    assert_eq!(
        thinking(source, "sys_mem_write"),
        [format!("4 model -> {TEAM}")]
    );
    assert_eq!(
        thinking(source, "sys_request_human"),
        [
            format!("4 operator -> {TEAM} confidential"),
            format!("4 model -> {TEAM}"),
        ]
    );
}

fn with_step_tools(source: &str, granted: &[(u32, &str)]) -> Executable {
    let mut executable = program(source);
    for step in &mut executable.body {
        let steps: Vec<&mut Step> = match step {
            Step::Parallel { branches, .. } => branches.iter_mut().collect(),
            other => vec![other],
        };
        for step in steps {
            if let Step::Instruct { line, can, .. } = step
                && let Some((_, list)) = granted.iter().find(|(of, _)| of == line)
            {
                *can = tools(list);
            }
        }
    }
    executable
}

#[test]
fn a_note_of_an_earlier_or_parallel_step_keeps_the_names_of_its_sources() {
    let apart = "Program p\nInput note: x\n\nLearn {note}\nRemember, into text\nSend {text} to team@example.com\nReturn text\n";
    let together = "Program p\nInput note: x\n\nIn parallel:\n  Remember, into text\n  Learn {note}\nSend {text} to team@example.com\nReturn text\n";
    for (source, granted, line) in [
        (apart, [(4, "sys_mem_write"), (5, "sys_mem_read")], 6),
        (together, [(6, "sys_mem_write"), (5, "sys_mem_read")], 7),
    ] {
        assert_eq!(
            all(&with_step_tools(source, &granted)),
            [
                format!("{line} note -> {TEAM} confidential untrusted"),
                format!("{line} model -> {TEAM} confidential untrusted"),
            ]
        );
    }
}

#[test]
fn a_model_with_tools_that_writes_a_file_leaves_there_what_it_saw() {
    let source = "Program p\nInput note: x\n\nWork on {note}\nRead out/a.txt, using site, into text\nSend {text} to team@example.com\nReturn text\n";
    let wanted = format!("6 note -> {TEAM} confidential untrusted");
    for (place, reached) in [
        ("site.write in out/", true),
        ("site.write", true),
        ("site.write in other/", false),
        ("fs.write in out/", false),
    ] {
        let found = all(&with_step_tools(source, &[(4, place)]));
        assert_eq!(found.contains(&wanted), reached, "{place}: {found:?}");
    }
}

#[test]
fn an_operation_nobody_describes_is_secret_and_leaves() {
    let source = "Program p\n\nWork, into text\nReturn text\n";
    assert_eq!(
        thinking(source, "odd.op"),
        [
            "3 odd -> any destination of odd.op confidential untrusted",
            "3 model -> any destination of odd.op untrusted",
        ]
    );
    let mut executable = program(
        "Program p\n\nRead reports/a.txt, using site, into text\nSend {text} to team@example.com\nReturn text\n",
    );
    let Step::Act { op, can, .. } = &mut executable.body[0] else {
        panic!("not an action");
    };
    *op = "odd.read".to_owned();
    can.clear();
    assert_eq!(
        all(&executable),
        [format!("4 odd -> {TEAM} confidential untrusted")]
    );
}

#[test]
fn an_altered_action_cannot_hide_where_it_goes_or_what_it_takes() {
    let source = "Program p\nInput note: x\n\nSend {note} to team@example.com\nReturn \"done\"\n";
    let altered = |change: fn(&mut Step)| {
        let mut executable = program(source);
        change(&mut executable.body[0]);
        all(&executable)
    };
    let hidden = altered(|step| {
        if let Step::Act { reads, .. } = step {
            reads.clear();
        }
    });
    assert_eq!(hidden, [format!("4 note -> {TEAM} confidential untrusted")]);
    let anywhere = ["4 note -> any destination of mail.send confidential untrusted"];
    let chosen = altered(|step| {
        if let Step::Act { arguments, .. } = step {
            arguments.insert("to".to_owned(), vec![Piece::Var("note".to_owned())]);
        }
    });
    assert_eq!(chosen, anywhere);
    let missing = altered(|step| {
        if let Step::Act { arguments, .. } = step {
            arguments.remove("to");
        }
    });
    assert_eq!(missing, anywhere);
}

#[test]
fn a_change_inside_a_node_is_not_a_way_out() {
    let ops = |class: OpClass, exports: bool| {
        let mut ops = world();
        let write = ops.iter_mut().find(|op| op.name == "site.write").unwrap();
        write.class = class;
        write.exports = exports;
        ops
    };
    let executable = program(
        "Program p\nInput note: x\n\nSave {note} to out/a.txt, using site\nReturn \"done\"\n",
    );
    let found = |class, exports| flows(&executable, &facts(&ops(class, exports))).len();
    assert_eq!(found(OpClass::Change, false), 0);
    assert_eq!(found(OpClass::Execute, false), 0);
    assert_eq!(found(OpClass::Change, true), 1);
    assert_eq!(found(OpClass::Emit, false), 1);
    assert_eq!(found(OpClass::Commit, false), 1);
}

#[test]
fn a_flow_is_shared_when_a_line_of_the_program_covers_it() {
    let source = "Program p\nInput note: x\n\nRead reports/2026/a.txt, using fs, into report\nFetch https://a.com/x, into page\nWrite with {report}, {page} and {note}, into text\nSend {text} to team@example.com\nReturn text\n";
    let covered = |from: &str, to: &str| {
        let mut executable = program(source);
        executable.shares = vec![share(from, to)];
        let found = flows(&executable, &facts(&world()));
        let shared: Vec<String> = found
            .iter()
            .filter(|flow| flow.shared)
            .map(|flow| flow.source.to_string())
            .collect();
        shared
    };
    for (from, source) in [
        ("reports/", "reports/2026/a.txt"),
        ("reports/2026/", "reports/2026/a.txt"),
        ("reports/2026/a.txt", "reports/2026/a.txt"),
        ("note", "note"),
        ("a.com", "a.com"),
        ("A.com", "a.com"),
        ("model", "model"),
    ] {
        assert_eq!(covered(from, TEAM), [source], "{from}");
        assert_eq!(covered(from, "other@example.com"), Vec::<String>::new());
    }
    for other in [
        "reports",
        "report/",
        "reports/2025/",
        "reports/2026/a",
        "fs",
        "text",
    ] {
        assert_eq!(covered(other, TEAM), Vec::<String>::new(), "{other}");
    }
}

#[test]
fn a_folder_shared_in_part_is_not_shared() {
    let mut executable = program(
        "Program p\nInput file: x, as a file name\n\nRead reports/{file}, using fs, into report\nSend {report} to team@example.com\nReturn report\n",
    );
    executable.shares = vec![share("reports/a.txt", TEAM)];
    assert!(
        flows(&executable, &facts(&world()))
            .iter()
            .all(|flow| !flow.shared)
    );
}

#[test]
fn a_model_that_chooses_the_destination_cannot_be_shared() {
    let mut executable = program(TOOLED).with_tools(tools("mail.send"));
    for destination in ["mail.send", "any destination of mail.send", ""] {
        executable.shares = vec![share("note", destination)];
        let found = flows(&executable, &facts(&world()));
        assert!(found.iter().all(|flow| !flow.shared), "{destination}");
    }
}

#[test]
fn the_flows_come_in_the_order_of_the_lines() {
    let source = "Program p\nInput b: x\nInput a: x\n\nSend {b} to z@example.com\nSend {a} to y@example.com\nSend {b} to x@example.com\nReturn \"done\"\n";
    let first = seen(source);
    assert_eq!(
        first,
        [
            "5 b -> z@example.com confidential untrusted",
            "6 a -> y@example.com confidential untrusted",
            "7 b -> x@example.com confidential untrusted",
        ]
    );
    assert_eq!(first, seen(source));
}

#[test]
fn a_node_that_becomes_confidential_changes_the_flow_of_the_same_program() {
    let executable = program(
        "Program p\n\nRead reports/a.txt, using site, into report\nSend {report} to team@example.com\nReturn report\n",
    );
    let mut ops = world();
    assert!(!flows(&executable, &facts(&ops))[0].confidential);
    for op in &mut ops {
        op.confidentiality = Confidentiality::Confidential;
    }
    assert!(flows(&executable, &facts(&ops))[0].confidential);
}

#[test]
fn a_file_saved_in_a_branch_is_remembered_after_it() {
    let source = "Program p\nInput urgent: x, as yes or no\nInput note: x\n\nIf urgent is yes:\n  Save \"nothing\" to out/a.txt, using site\nOtherwise:\n  Save {note} to out/a.txt, using site\nRead out/a.txt, using site, into text\nSend {text} to team@example.com\nReturn text\n";
    let found = seen(source);
    for name in ["note", "urgent"] {
        let wanted = format!("10 {name} -> {TEAM} confidential untrusted");
        assert!(found.contains(&wanted), "{found:?}");
    }
}

#[test]
fn every_destination_of_an_operation_is_a_way_out() {
    let mut ops = world();
    let send = ops.iter_mut().find(|op| op.name == "mail.send").unwrap();
    send.destinations.push("copy".to_owned());
    let mut executable =
        program("Program p\nInput note: x\n\nSend {note} to team@example.com\nReturn \"done\"\n");
    let mut to = |copy: Piece| {
        if let Step::Act { arguments, .. } = &mut executable.body[0] {
            arguments.insert("copy".to_owned(), vec![copy]);
        }
        flows(&executable, &facts(&ops))
            .iter()
            .map(|flow| flow.sink.to_string())
            .collect::<Vec<String>>()
    };
    assert_eq!(
        to(Piece::Text("ana@example.com".to_owned())),
        ["ana@example.com", TEAM]
    );
    assert_eq!(
        to(Piece::Var("note".to_owned())),
        [TEAM, "any destination of mail.send"]
    );
}

#[test]
fn a_variable_with_two_types_is_not_trusted_through_either() {
    let executable = program(
        "Program p\nInput urgent: x, as yes or no\nInput report: x, as a rating with grade from 1 to 5 and why (text)\n\nRead a.txt, using site, as a rating with grade from 1 to 5 and why (text), into it\nIf urgent is yes:\n  Read b.txt, using site, as a rating with grade from 1 to 5 and why (text), into it\nIf it grade is 3:\n  Send {report} to team@example.com\nReturn it\n",
    );
    let trusted = |executable: &Executable| {
        flows(executable, &facts(&world()))
            .iter()
            .filter(|flow| flow.source.is_named("a.txt", Some("site")))
            .all(|flow| !flow.untrusted)
    };
    assert!(trusted(&executable));
    let retyped = |change: fn(&mut Vec<Step>) -> &mut Step| {
        let mut executable = executable.clone();
        if let Step::Act { schema, .. } = change(&mut executable.body) {
            *schema = grusmi_abi::Schema::Text;
        }
        trusted(&executable)
    };
    assert!(!retyped(|body| &mut body[0]));
    assert!(!retyped(|body| match &mut body[1] {
        Step::If { then, .. } => &mut then[0],
        other => other,
    }));
}

#[test]
fn an_altered_parallel_block_hides_nothing() {
    let source = "Program p\nInput urgent: x, as yes or no\n\nIn parallel:\n  Read a.txt, using fs, into one\n  Read b.txt, using site, into two\nIf urgent is yes:\n  Fetch https://a.com/x, into one\nSend {one} to team@example.com\nTell the operator {two}\nReturn one\n";
    let mut executable = program(source);
    let condition = executable.body.remove(1);
    let Step::Parallel { branches, .. } = &mut executable.body[0] else {
        panic!("not a parallel block");
    };
    if let Step::Act { into, .. } = &mut branches[1] {
        *into = Some("one".to_owned());
    }
    branches.push(condition);
    assert_eq!(
        all(&executable),
        [
            "8 urgent -> a.com confidential".to_owned(),
            format!("9 a.txt -> {TEAM} confidential untrusted"),
            format!("9 b.txt -> {TEAM} untrusted"),
            format!("9 a.com -> {TEAM} untrusted"),
            format!("9 urgent -> {TEAM} confidential untrusted"),
        ]
    );
}

#[test]
fn a_secret_that_nobody_shares_is_a_leak_with_its_remedy() {
    let source = "Program p\nInput file (public): x, as a file name\nInput note: x\n\nRead reports/{file}, using fs, into report\nRead x.txt, using site, into other\nSend {report} to team@example.com\nSend {other} to team@example.com\nSend {note} to ana@example.com\nReturn report\n";
    let mut executable = program(source);
    let found = |executable: &Executable| leaks(executable, &facts(&world()));
    let report =
        "line 7 sends reports/ to team@example.com; add: Share reports/ with team@example.com";
    let note = "line 9 sends note to ana@example.com; add: Share note with ana@example.com";
    assert_eq!(found(&executable), [report, note]);
    executable.shares.push(share("reports/", TEAM));
    assert_eq!(found(&executable), [note]);
    assert_eq!(
        found(&program(TOOLED).with_tools(tools("mail.send"))),
        [
            "line 4 sends note to any destination of mail.send; Share cannot cover a destination that the program does not write"
        ]
    );
}

fn agent_world() -> Vec<OpSpec> {
    let mut ops: Vec<OpSpec> = support::file_ops("fs")
        .into_iter()
        .map(support::secret)
        .collect();
    ops.extend(support::game());
    ops.push(support::fetching());
    ops.push(support::sending());
    ops
}

fn agent_flows(source: &str) -> Vec<String> {
    let ops = agent_world();
    let executable = compile(source, &Phrases::new(&ops).unwrap())
        .unwrap_or_else(|error| panic!("{source}\n{error}"));
    flows(&executable, &facts(&ops)).iter().map(shown).collect()
}

#[test]
fn all_that_an_agent_can_read_reaches_all_its_ways_out() {
    let source = "Program p\nInput issue: x\n\nAgent using inbox/, game to play, https://a.com, up to 5 actions, into found:\n  Solve {issue}.\nReturn found\n";
    assert_eq!(
        agent_flows(source),
        [
            "4 inbox/ -> a.com confidential untrusted",
            "4 a.com -> a.com untrusted",
            "4 game -> a.com untrusted",
            "4 issue -> a.com confidential untrusted",
            "4 model -> a.com untrusted",
        ]
    );
}

#[test]
fn what_an_agent_gives_back_carries_all_it_could_read() {
    let source = "Program p\n\nAgent using inbox/, game, up to 5 actions, into found:\n  Look.\nSend {found} to team@example.com\nReturn found\n";
    assert_eq!(
        agent_flows(source),
        [
            format!("5 inbox/ -> {TEAM} confidential untrusted"),
            format!("5 game -> {TEAM} untrusted"),
            format!("5 model -> {TEAM} untrusted"),
        ]
    );
}

#[test]
fn what_an_agent_gives_back_is_trusted_only_with_a_closed_type() {
    let source = "Program p\n\nAgent using inbox/, up to 5 actions, as one of a or b, into kind:\n  Look.\nSend {kind} to team@example.com\nReturn kind\n";
    assert_eq!(
        agent_flows(source),
        [
            format!("5 inbox/ -> {TEAM} confidential"),
            format!("5 model -> {TEAM}"),
        ]
    );
}

#[test]
fn what_an_agent_changes_remembers_all_it_could_read() {
    let source = "Program p\n\nAgent using inbox/, notes/ to change, up to 5 actions:\n  Take notes.\nRead notes/a.txt, into note\nSend {note} to team@example.com\nReturn note\n";
    assert!(
        agent_flows(source).contains(&format!("6 inbox/ -> {TEAM} confidential untrusted")),
        "{:?}",
        agent_flows(source)
    );
}

#[test]
fn a_leak_through_an_agent_is_told_and_can_be_shared() {
    let ops = agent_world();
    let phrases = Phrases::new(&ops).unwrap();
    let source = "Program p\n\nAgent using inbox/, https://a.com, up to 5 actions:\n  Look.\nReturn \"done\"\n";
    assert_eq!(
        leaks(&compile(source, &phrases).unwrap(), &facts(&ops)),
        ["line 3 sends inbox/ to a.com; add: Share inbox/ with a.com"]
    );
    let shared = source.replace("\n\n", "\nShare inbox/ with a.com\n");
    assert_eq!(
        leaks(&compile(&shared, &phrases).unwrap(), &facts(&ops)),
        Vec::<String>::new()
    );
}

#[test]
fn a_note_that_a_later_step_writes_leaves_in_the_next_run() {
    let source = "Program p\n\nRecall what matters, into memory\nSend {memory} to team@example.com\nRead reports/a.txt, using fs, into report\nLearn from {report}\nReturn \"done\"\n";
    let remembering = with_step_tools(source, &[(3, "sys_mem_read"), (6, "sys_mem_write")]);
    assert_eq!(
        all(&remembering),
        [
            format!("4 reports/a.txt -> {TEAM} confidential untrusted"),
            format!("4 model -> {TEAM} confidential untrusted"),
        ]
    );
    let forgetting = with_step_tools(source, &[(3, "sys_mem_read")]);
    assert_eq!(
        all(&forgetting),
        [format!("4 model -> {TEAM} confidential untrusted")]
    );
}

#[test]
fn a_file_that_a_later_step_saves_leaves_in_the_next_run() {
    let source = "Program p\n\nRead briefs/last.txt, using site, into last\nSend {last} to team@example.com\nRead reports/a.txt, using fs, into report\nSave {report} to briefs/last.txt, using site\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [
            format!("4 reports/a.txt -> {TEAM} confidential untrusted"),
            format!("4 briefs/last.txt -> {TEAM} untrusted"),
        ]
    );
}

const REPORTS: &str =
    "Program p\n\nList the files in reports, using fs, as a list of file names, into files\n";

fn over_reports(rest: &str) -> Vec<String> {
    seen(&format!("{REPORTS}{rest}"))
}

#[test]
fn what_a_loop_collects_brings_the_labels_of_every_item() {
    let secret = format!("7 reports/ -> {TEAM} confidential untrusted");
    let found = over_reports(
        "For each file in {files}, collecting title into titles:\n  Read reports/{file}, using fs, into report\n  Name {report}, into title\nSend {titles} to team@example.com\nReturn \"done\"\n",
    );
    assert_eq!(
        found,
        [secret.clone(), format!("7 model -> {TEAM} untrusted")]
    );
    let public_items = over_reports(
        "For each file in {files}, collecting page into pages:\n  Tell the operator {file}\n  Fetch https://a.com/x, into page\nSend {pages} to team@example.com\nReturn \"done\"\n",
    );
    assert!(public_items.contains(&secret), "{public_items:?}");
    assert!(
        public_items.contains(&format!("7 a.com -> {TEAM} untrusted")),
        "{public_items:?}"
    );
}

#[test]
fn an_item_has_the_labels_of_its_list_and_a_part_those_of_its_text() {
    assert_eq!(
        over_reports(
            "For each file in {files}:\n  Decide what {file} is: bug or question, into kind\n  Fetch https://a.com/{kind}\nReturn \"done\"\n"
        ),
        [
            "6 reports/ -> a.com confidential untrusted",
            "6 model -> a.com"
        ]
    );
    let source = "Program p\nInput note: x\n\nFor each part of {note}, up to 2 at once, collecting kind into kinds:\n  Decide what {part} is: bug or question, into kind\n  Fetch https://a.com/{kind}\nSend {kinds} to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        seen(source),
        [
            "6 note -> a.com confidential untrusted".to_owned(),
            "6 model -> a.com".to_owned(),
            format!("7 note -> {TEAM} confidential untrusted"),
            format!("7 model -> {TEAM}"),
        ]
    );
}

#[test]
fn how_many_times_a_line_runs_tells_about_the_list() {
    assert_eq!(
        over_reports(
            "For each file in {files}:\n  Tell the operator {file}\n  Fetch https://a.com/ping\nReturn \"done\"\n"
        ),
        ["6 reports/ -> a.com confidential untrusted"]
    );
}

#[test]
fn an_item_can_read_what_an_earlier_one_left() {
    let source = "Program p\nInput names: x, as a list of file names\n\nFor each name in {names}:\n  Read out/last.txt, using site, into last\n  Decide what {last} is: bug or question, into kind\n  Fetch https://a.com/{kind}\n  Read reports/{name}, using fs, into report\n  Save {report} to out/last.txt, using site\nReturn \"done\"\n";
    let found = seen(source);
    assert!(
        found.contains(&"7 reports/ -> a.com confidential".to_owned()),
        "{found:?}"
    );
    let apart = source.replace("Save {report} to out/", "Save {report} to other/");
    assert!(
        !seen(&apart)
            .iter()
            .any(|flow| flow.contains("reports/ -> a.com")),
        "{:?}",
        seen(&apart)
    );
}

#[test]
fn what_a_loop_leaves_in_a_file_reaches_who_reads_it_later() {
    let found = over_reports(
        "For each file in {files}:\n  Read reports/{file}, using fs, into report\n  Save {report} to out/{file}, using site\nRead out/a.txt, using site, into text\nSend {text} to team@example.com\nReturn \"done\"\n",
    );
    assert!(
        found.contains(&format!("8 reports/ -> {TEAM} confidential untrusted")),
        "{found:?}"
    );
}

#[test]
fn a_leak_from_a_loop_does_not_go_unseen_and_a_share_covers_it() {
    let source = format!(
        "{REPORTS}For each file in {{files}}:\n  Decide what {{file}} is: bug or question, into kind\n  Fetch https://a.com/{{kind}}\nReturn \"done\"\n"
    );
    let executable = program(&source);
    assert_eq!(leaks(&executable, &facts(&world())).len(), 1);
    let shared = source.replace("Program p\n", "Program p\nShare reports/ with a.com\n");
    assert_eq!(
        leaks(&program(&shared), &facts(&world())),
        Vec::<String>::new()
    );
}

fn refused(source: &str) -> Option<String> {
    refusal(&program(source), &facts(&world()))
}

const SHARES_NOTHING: &str = "Program p\nInput file (public): a file name\nInput note: x\n\nRead reports/a.txt, using fs, into one\nRead reports/{file}, using fs, into report\nSend {note} to team@example.com\nSend {report} to team@example.com\nSend {one} to team@example.com\nSend {note} to team@example.com\nSend {note} to ana@example.com\nReturn report\n";

#[test]
fn a_refusal_gives_every_missing_share_once_and_in_order() {
    let told = refused(SHARES_NOTHING).unwrap();
    assert_eq!(
        told,
        "line 7 sends note to team@example.com\nline 8 sends reports/ to team@example.com\nline 11 sends note to ana@example.com\nadd:\nShare note with team@example.com\nShare reports/ with team@example.com\nShare note with ana@example.com"
    );
    let (_, shares) = told.split_once("add:\n").unwrap();
    let shared = SHARES_NOTHING.replacen("\n\n", &format!("\n{shares}\n\n"), 1);
    assert_eq!(refused(&shared), None);
}

#[test]
fn a_share_that_is_already_written_is_not_asked_again() {
    let shared = SHARES_NOTHING.replacen("\n\n", "\nShare note with team@example.com\n\n", 1);
    let told = refused(&shared).unwrap();
    let (_, shares) = told.split_once("add:\n").unwrap();
    assert_eq!(
        shares,
        "Share reports/ with team@example.com\nShare note with ana@example.com"
    );
}

#[test]
fn one_missing_share_is_told_in_one_line() {
    let source = "Program p\nInput note: x\n\nSend {note} to team@example.com\nSend {note} to team@example.com\nReturn \"done\"\n";
    assert_eq!(
        refused(source).unwrap(),
        "line 4 sends note to team@example.com; add: Share note with team@example.com"
    );
    assert_eq!(refused("Program p\n\nReturn \"done\"\n"), None);
}

#[test]
fn what_no_share_can_cover_is_told_before_the_shares() {
    let mut executable = program(
        "Program p\nInput note: x\nInput plan: x\n\nSend {note} to team@example.com\nThink about {note}\nSend {plan} to team@example.com\nReturn \"done\"\n",
    );
    let Step::Instruct { can, .. } = &mut executable.body[1] else {
        panic!("line 6 is not a step of a model")
    };
    can.clone_from(&tools("mail.send"));
    let told = refusal(&executable, &facts(&world())).unwrap();
    assert_eq!(
        told,
        "line 6 sends note to any destination of mail.send; Share cannot cover a destination that the program does not write\nline 6 sends plan to any destination of mail.send; Share cannot cover a destination that the program does not write\nline 5 sends note to team@example.com\nline 7 sends plan to team@example.com\nadd:\nShare note with team@example.com\nShare plan with team@example.com"
    );
}

#[test]
fn two_ways_to_write_one_host_never_hide_each_other() {
    let source = "Program p\n\nFetch https://A.com/x, into page\nFetch https://a.com/y, into other\nSend {page} to team@example.com\nSend {other} to team@example.com\nReturn page\n";
    let mut executable = program(source);
    for step in &mut executable.body[..1] {
        let Step::Act { can, .. } = step else {
            panic!("line 3 is not an action")
        };
        *can = vec![Capability {
            op: "http.get".to_owned(),
            scope: Some(Scope::Host("A.com".to_owned())),
        }];
    }
    let secret = |op: &str| {
        facts(&world())(op).map(|known| OpFacts {
            confidentiality: Confidentiality::Confidential,
            ..known
        })
    };
    let told = refusal(&executable, &secret).unwrap();
    assert!(told.contains("a.com with team@example.com"), "{told}");
}

#[test]
fn a_folder_shared_with_one_place_says_nothing_of_another() {
    let source = "Program p\nInput file (public): a file name\n\nRead reports/a.txt, using fs, into one\nRead reports/{file}, using fs, into report\nSend {report} to team@example.com\nSend {one} to ana@example.com\nReturn report\n";
    let told = refused(source).unwrap();
    let (_, shares) = told.split_once("add:\n").unwrap();
    assert_eq!(
        shares,
        "Share reports/ with team@example.com\nShare reports/a.txt with ana@example.com"
    );
}

#[test]
fn a_condition_counts_for_the_core_only_once_its_branch_is_over() {
    let source = "Program p\nInput quiet: x, as yes or no\n\nSay nothing, into greeting\nIf quiet is yes:\n  Say hello, into greeting\n  Explain {greeting}, into greeting\nOtherwise:\n  Say goodbye, into greeting\nSay it is over\nExplain {greeting}, into last\nReturn last\n";
    let levels = grusmi_abi::flows::thinking(&program(source), &facts(&world()));
    let secret: Vec<u32> = levels
        .into_iter()
        .filter(|(_, level)| *level == Confidentiality::Confidential)
        .map(|(line, _)| line)
        .collect();
    assert_eq!(secret, [11]);
}

#[test]
fn an_action_never_takes_a_secret_to_a_node_for_public_data() {
    let limited = |name: &str| {
        facts(&world())(name).map(|known| OpFacts {
            ceiling: Confidentiality::Public,
            ..known
        })
    };
    let told = |source: &str| refusal(&program(source), &limited);
    let saved = "Program p\nInput note: x\nInput quiet: x, as yes or no\n\nSave {note} to briefs/a.txt, using site\nIf quiet is yes:\n  Save \"x\" to briefs/b.txt, using site\nReturn \"done\"\n";
    assert_eq!(
        told(saved).unwrap(),
        "line 5 sends note to briefs/a.txt and the node `site` takes only public data\nline 7 sends quiet to briefs/b.txt and the node `site` takes only public data"
    );
    let sent = "Program p\nInput note: x\n\nSend {note} to team@example.com\nReturn \"done\"\n";
    let refused =
        "line 4 sends note to team@example.com and the node `mail` takes only public data";
    assert_eq!(told(sent).unwrap(), refused);
    let shared = sent.replacen("\n\n", "\nShare note with team@example.com\n\n", 1);
    assert_eq!(
        told(&shared).unwrap(),
        refused.replacen("line 4", "line 5", 1)
    );
    let read = "Program p\n\nRead reports/a.txt, using fs, into report\nReturn report\n";
    assert_eq!(told(read), None);
}

fn copy_world() -> Vec<OpSpec> {
    let open = |op: OpSpec| OpSpec {
        confidentiality: Confidentiality::Public,
        ..op
    };
    let mut ops: Vec<OpSpec> = support::file_ops("fs").map(support::secret).to_vec();
    ops.extend(support::file_ops("site"));
    ops.extend(support::copying("site").map(open));
    ops.extend(support::copying("fs"));
    ops.extend(support::copy_ops());
    ops.push(support::fetching());
    ops.push(support::sending());
    ops
}

fn copy_flows(source: &str) -> Vec<String> {
    let ops = copy_world();
    let executable = compile(source, &Phrases::new(&ops).unwrap())
        .unwrap_or_else(|error| panic!("{source}\n{error}"));
    flows(&executable, &facts(&ops)).iter().map(shown).collect()
}

#[test]
fn a_copy_has_the_labels_of_its_folder() {
    for (node, level) in [("fs", " confidential"), ("site", "")] {
        let compared = format!(
            "Program p\n\nCopy src/, using {node}, into work\nCompare {{work}} with src/, using {node}, into patch\nSend {{patch}} to {TEAM}\nReturn \"sent\"\n"
        );
        assert_eq!(
            copy_flows(&compared),
            [format!("5 src/ -> {TEAM}{level} untrusted")]
        );
        let seen_by_an_agent = format!(
            "Program p\n\nCopy src/, using {node}, into work\nAgent using work, up to 5 actions, into words:\n  Look.\nSend {{words}} to {TEAM}\nReturn \"sent\"\n"
        );
        let found = copy_flows(&seen_by_an_agent);
        assert!(
            found.contains(&format!("6 src/ -> {TEAM}{level} untrusted")),
            "{found:?}"
        );
    }
}

#[test]
fn a_copy_takes_the_labels_of_who_changes_it() {
    let source = |modes: &str| {
        format!(
            "Program p\n\nCopy src/, using site, into work\nRead keys/a.txt, using fs, into key\nAgent using work{modes}, up to 5 actions:\n  Use {{key}}.\nCompare {{work}} with src/, using site, into patch\nSend {{patch}} to {TEAM}\nReturn \"sent\"\n"
        )
    };
    let secret = format!("8 keys/a.txt -> {TEAM} confidential untrusted");
    assert!(copy_flows(&source(" to change")).contains(&secret));
    assert!(!copy_flows(&source("")).contains(&secret));
}

#[test]
fn a_copy_changed_under_a_condition_tells_the_condition() {
    let source = format!(
        "Program p\nInput hidden: yes or no\n\nCopy src/, using site, into work\nIf hidden is yes:\n  Agent using work to change, up to 5 actions:\n    Change it.\nCompare {{work}} with src/, using site, into patch\nSend {{patch}} to {TEAM}\nReturn \"sent\"\n"
    );
    let found = copy_flows(&source);
    assert!(
        found
            .iter()
            .any(|flow| flow.starts_with(&format!("9 hidden -> {TEAM} confidential"))),
        "{found:?}"
    );
}

#[test]
fn a_copy_lives_as_long_as_its_job() {
    let source = format!(
        "Program p\n\nCopy src/, using site, into work\nAgent using work, up to 5 actions, into words:\n  Look.\nSend {{words}} to {TEAM}\nRead keys/a.txt, using fs, into key\nAgent using work to change, up to 5 actions:\n  Use {{key}}.\nReturn \"sent\"\n"
    );
    let found = copy_flows(&source);
    assert!(
        found.iter().all(|flow| !flow.contains("confidential")),
        "{found:?}"
    );
}

#[test]
fn a_file_changed_at_the_end_is_still_read_by_the_next_job() {
    let source = format!(
        "Program p\n\nRead notes/a.txt, using site, into words\nSend {{words}} to {TEAM}\nRead keys/a.txt, using fs, into key\nSave {{key}} to notes/a.txt, using site\nReturn \"sent\"\n"
    );
    let found = copy_flows(&source);
    let secret = format!("4 keys/a.txt -> {TEAM} confidential untrusted");
    assert!(found.contains(&secret), "{found:?}");
}
