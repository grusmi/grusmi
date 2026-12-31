mod support;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::gained::{Fact, gained, granted};
use grusmi_abi::review::review;
use grusmi_abi::{Executable, Step};
use grusmi_lang::{CompileError, Phrases, compile};
use support::{observing, op, with_mode, workshop, world};

const BRIEF: &str = "To brief the reports into {file}\nInput file: a file name\n\nRead reports/{file}, using fs, into report\nSummarize {report}, into summary\nSave {summary} to briefs/{file}, using fs\nTell the operator {summary}\n";
const PROGRAM: &str = "Program weekly\nInput file: a file name\nAllow ana/brief to fs.read in reports/\nAllow ana/brief to fs.write in briefs/\nAllow ana/brief to sys_tell\n\nBrief the reports into {file}, using ana/brief\n";

fn built_with(ops: &[OpSpec], source: &str, part: &str) -> Result<Executable, CompileError> {
    let parts = [
        ("ana/brief".to_owned(), part.to_owned()),
        ("brief".to_owned(), part.to_owned()),
        ("bob/brief".to_owned(), part.to_owned()),
    ];
    let phrases = Phrases::new(ops).unwrap().with_parts(parts.into());
    compile(source, &phrases)
}

fn built(source: &str, part: &str) -> Result<Executable, CompileError> {
    built_with(&world(), source, part)
}

fn problem(source: &str, part: &str) -> String {
    built(source, part).unwrap_err().to_string()
}

fn missing(part: &str) -> Vec<String> {
    let message = problem(
        "Program p\nInput file: a file name\n\nDo it with {file}, using ana/brief\n",
        &format!("To do it with {{file}}\nInput file: a file name\n\nThink about {{file}}\n{part}"),
    );
    message.lines().skip(1).map(str::to_owned).collect()
}

#[test]
fn a_part_by_others_does_what_the_header_allows() {
    let joined = built(PROGRAM, BRIEF).unwrap();
    assert_eq!(
        joined.can_text(),
        ["fs.read in reports/", "fs.write in briefs/", "sys_tell"]
    );
}

#[test]
fn every_missing_permission_is_told_ready_to_copy() {
    let bare = PROGRAM
        .lines()
        .filter(|line| !line.starts_with("Allow"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        problem(&bare, BRIEF),
        "ana/brief:4: a part by others does only what the header of the program allows; add:\nAllow ana/brief to fs.read in reports/\nAllow ana/brief to fs.write in briefs/\nAllow ana/brief to sys_tell"
    );
    let one = PROGRAM.replace("Allow ana/brief to sys_tell\n", "");
    assert_eq!(
        problem(&one, BRIEF),
        "ana/brief:7: a part by others does only what the header of the program allows; add:\nAllow ana/brief to sys_tell"
    );
    let pasted = bare.replace(
        "\n\n",
        &format!(
            "\n{}\n\n",
            problem(&bare, BRIEF)
                .lines()
                .skip(1)
                .collect::<Vec<_>>()
                .join("\n")
        ),
    );
    assert!(built(&pasted, BRIEF).is_ok());
}

#[test]
fn a_part_of_your_own_needs_no_permission() {
    let source =
        "Program weekly\nInput file: a file name\n\nBrief the reports into {file}, using ./brief\n";
    assert!(built(source, BRIEF).is_ok());
    let allowed = PROGRAM.replace("\n\n", "\nAllow brief to sys_tell\n\n");
    assert_eq!(
        problem(&allowed, BRIEF),
        "weekly:6: brief is yours and needs no Allow: remove the line"
    );
}

#[test]
fn a_part_by_others_that_only_thinks_needs_no_permission() {
    let part = "To brief {file}\nInput file: a file name\n\nThink about {file}, into thought\nDecide what {thought} is: a or b, into kind\nReturn kind\n";
    let source = "Program p\nInput file: a file name\n\nBrief {file}, using ana/brief, into kind\nReturn kind\n";
    assert!(built(source, part).is_ok());
}

#[test]
fn an_allow_is_only_for_its_part_and_its_place() {
    let bob = PROGRAM.replace("using ana/brief", "using bob/brief");
    assert!(problem(&bob, BRIEF).contains("Allow bob/brief to fs.read in reports/"));
    let wider = BRIEF.replace("Read reports/", "Read reports/private/");
    assert_eq!(
        problem(PROGRAM, &wider),
        "ana/brief:4: a part by others does only what the header of the program allows; add:\nAllow ana/brief to fs.read in reports/private/"
    );
    let elsewhere = PROGRAM.replace("fs.read in reports/", "fs.read in reports");
    assert!(problem(&elsewhere, BRIEF).contains("Allow ana/brief to fs.read in reports/"));
}

#[test]
fn a_permission_of_the_program_is_not_one_of_the_part() {
    let source = "Program weekly\nInput file: a file name\n\nTell the operator {file}\nRead reports/{file}, using fs, into mine\nSave {mine} to briefs/{file}, using fs\nBrief the reports into {file}, using ana/brief\n";
    let message = problem(source, BRIEF);
    assert_eq!(message.lines().count(), 4, "{message}");
}

#[test]
fn an_allow_that_nothing_uses_does_not_compile() {
    let extra = PROGRAM.replace("\n\n", "\nAllow ana/brief to sys_request_human\n\n");
    assert_eq!(
        problem(&extra, BRIEF),
        "weekly:6: nothing in this program uses Allow ana/brief to sys_request_human: remove the line"
    );
    let twice = PROGRAM.replace("\n\n", "\nAllow ana/brief to sys_tell\n\n");
    assert_eq!(
        problem(&twice, BRIEF),
        "weekly:6: this program already has Allow ana/brief to sys_tell"
    );
    let alone = "Program p\nAllow ana/brief to sys_tell\n\nThink\n";
    assert_eq!(
        compile(alone, &Phrases::builtin()).unwrap_err().message,
        "nothing in this program uses Allow ana/brief to sys_tell: remove the line"
    );
}

#[test]
fn an_allow_that_is_not_one_never_goes_to_a_model() {
    for (line, expected) in [
        ("Allow ana/brief sys_tell", "an Allow must read Allow"),
        ("Allow ana/Brief to sys_tell", "`ana/Brief` is not the name"),
        ("Allow brief", "an Allow must read Allow"),
    ] {
        let source = PROGRAM.replace("Allow ana/brief to sys_tell", line);
        let message = problem(&source, BRIEF);
        assert!(
            message.starts_with(&format!("weekly:5: {expected}")),
            "{message}"
        );
    }
    let late = format!("{PROGRAM}Allow ana/brief to sys_tell\n");
    assert!(problem(&late, BRIEF).starts_with("weekly:8: Allow goes in the header"));
    let prose = "Program p\n\nAllow two days for the answer, into plan\nReturn plan\n";
    assert!(compile(prose, &Phrases::builtin()).is_ok());
}

#[test]
fn asking_sending_and_agents_need_their_own_line() {
    assert_eq!(
        missing("Ask the operator \"why?\", into why\nThink about {why}\n"),
        ["Allow ana/brief to sys_request_human"]
    );
    assert_eq!(
        missing("Send \"hi\" to bob@example.com\n"),
        ["Allow ana/brief to mail.send to bob@example.com, up to 1 message"]
    );
    assert_eq!(
        missing("Fetch https://a.com/x, into page\nThink about {page}\n"),
        ["Allow ana/brief to http.get on a.com"]
    );
    assert_eq!(
        missing("Agent using https://a.com, up to 3 actions:\n  Look at it.\n"),
        ["Allow ana/brief to agent using http.get on a.com, up to 3 actions"]
    );
}

const LIST: &str = "List three words, as a list of text, into words\n";

#[test]
fn a_permission_hidden_in_a_branch_or_a_loop_is_found() {
    assert_eq!(
        missing(
            "Decide what {file} is: a or b, into kind\nIf kind is a:\n  Think\nOtherwise:\n  Tell the operator \"b\"\n"
        ),
        ["Allow ana/brief to sys_tell"]
    );
    assert_eq!(
        missing(&format!(
            "{LIST}For each word in {{words}}:\n  Tell the operator {{word}}\n"
        )),
        ["Allow ana/brief to sys_tell, for each item"]
    );
    assert_eq!(
        missing("In parallel:\n  Tell the operator \"b\"\n  Think\n"),
        ["Allow ana/brief to sys_tell"]
    );
}

#[test]
fn a_permission_says_how_much() {
    let send = "Send \"hi\" to bob@example.com\n";
    assert_eq!(
        missing(&send.repeat(3)),
        ["Allow ana/brief to mail.send to bob@example.com, up to 3 messages"]
    );
    assert_eq!(
        missing(&"Tell the operator \"hi\"\n".repeat(2)),
        ["Allow ana/brief to sys_tell, 2 times"]
    );
    assert_eq!(
        missing(&format!(
            "{send}{LIST}For each word in {{words}}, up to 1000 messages:\n  Send {{word}} to bob@example.com\n"
        )),
        [
            "Allow ana/brief to mail.send to bob@example.com, up to 1 message",
            "Allow ana/brief to mail.send to bob@example.com, for each item, up to 1000 messages",
        ]
    );
    assert_eq!(
        missing(
            "Decide what {file} is: a or b, into kind\nIf kind is a:\n  Send \"a\" to bob@example.com\nOtherwise:\n  Send \"b\" to bob@example.com\n  Send \"c\" to bob@example.com\n"
        ),
        ["Allow ana/brief to mail.send to bob@example.com, up to 2 messages"]
    );
}

fn world_with_mail_for_agents() -> Vec<OpSpec> {
    let world = world().into_iter();
    world
        .map(|op| {
            if op.name == "mail.send" {
                with_mode("send", op)
            } else {
                op
            }
        })
        .collect()
}

fn missing_with(ops: &[OpSpec], part: &str) -> Vec<String> {
    let source = "Program p\nInput file: a file name\n\nDo it with {file}, using ana/brief\n";
    let part =
        format!("To do it with {{file}}\nInput file: a file name\n\nThink about {{file}}\n{part}");
    match built_with(ops, source, &part) {
        Ok(_) => Vec::new(),
        Err(error) => error.message.lines().skip(1).map(str::to_owned).collect(),
    }
}

#[test]
fn the_permission_of_an_agent_covers_neither_another_one_nor_a_line_that_sends() {
    let agent =
        "Agent using mail to send to bob@example.com, up to 2 actions and 1 message:\n  Greet.\n";
    let allowed = "Allow ana/brief to agent using mail.look and mail.send to bob@example.com, up to 2 actions and 1 message";
    let ops = world_with_mail_for_agents();
    let missing = |part: &str| missing_with(&ops, part);
    assert_eq!(missing(agent), [allowed]);
    assert_eq!(missing(&agent.repeat(2)), [format!("{allowed}, 2 times")]);
    assert_eq!(
        missing(&format!("{agent}Send \"hi\" to bob@example.com\n")),
        [
            allowed,
            "Allow ana/brief to mail.send to bob@example.com, up to 1 message"
        ]
    );
    let nested = agent
        .replace("Agent", "  Agent")
        .replace("  Greet", "    Greet");
    assert_eq!(
        missing(&format!(
            "{LIST}For each word in {{words}}, up to 500 messages:\n  Think about {{word}}\n{nested}"
        )),
        [format!("{allowed}, for each item, up to 500 messages")]
    );
}

fn driver() -> Vec<OpSpec> {
    let named = |hole: &str, op: OpSpec| OpSpec {
        destinations: vec![hole.to_owned()],
        ..op
    };
    vec![
        named(
            "table",
            op("db.write", "Store {text} in {table}", &["text", "table"]),
        ),
        named(
            "channel",
            observing(op("slack.read", "Read channel {channel}", &["channel"])),
        ),
        OpSpec {
            class: OpClass::Execute,
            ..named(
                "machine",
                op("vm.restart", "Restart {machine}", &["machine"]),
            )
        },
        OpSpec {
            class: OpClass::Commit,
            ..named(
                "account",
                op(
                    "bank.pay",
                    "Pay {text} into {account}",
                    &["text", "account"],
                ),
            )
        },
    ]
}

#[test]
fn a_permission_names_the_destination_of_every_operation_that_has_one() {
    let part = "Read channel general, into heard\nStore {heard} in logs\nRestart web-1\nPay \"5\" into rent\nPay \"5\" into rent\n";
    let allowed = [
        "Allow ana/brief to slack.read to general",
        "Allow ana/brief to db.write to logs",
        "Allow ana/brief to vm.restart to web-1",
        "Allow ana/brief to bank.pay to rent, 2 times",
    ];
    assert_eq!(missing_with(&driver(), part), allowed);
    assert_eq!(
        missing_with(
            &driver(),
            "Decide what {file} is: a or b, into kind\nStore {file} in logs_{kind}\n"
        ),
        ["Allow ana/brief to db.write to logs_{...}"]
    );
    assert_eq!(
        missing_with(&driver(), "Agent using slack, up to 2 actions:\n  Look.\n"),
        ["Allow ana/brief to agent using slack.read to any destination, up to 2 actions"]
    );
}

#[test]
fn the_approval_names_the_destination_of_every_operation_that_has_one() {
    let source = "Program p\nInput text: a text\n\nRead channel general, into heard\nStore {heard} in logs\nStore {text} in users\n";
    let ops = driver();
    let find = |op: &str| ops.iter().find(|spec| spec.name == op);
    let of = |source: &str| compile(source, &Phrases::new(&ops).unwrap()).unwrap();
    let shown = review(&of(source), &find);
    let deeds: Vec<String> = shown.actions.iter().map(|action| action.deed()).collect();
    assert_eq!(
        deeds,
        [
            "slack.read to general",
            "db.write to logs",
            "db.write to users"
        ]
    );
    let before: Vec<Fact> = granted(&of(source), &find)
        .into_iter()
        .map(|grant| grant.fact)
        .collect();
    assert!(gained(&granted(&of(source), &find), &before).is_empty());
    let moved = granted(&of(&source.replace("in logs", "in admins")), &find);
    assert_eq!(gained(&moved, &before), ["does: change db.write to admins"]);
}

const SWAP: &str = "Copy public/, into work\nCopy secrets/, into kept\nAgent using work to change, up to 3 actions:\n  Improve it.\nCompare {work} with public/, into one\nCompare {kept} with secrets/, into two\nThink about {one} {two}\n";

#[test]
fn a_permission_on_a_copy_names_the_folder_it_came_from() {
    let allowed = missing_with(&workshop(), SWAP);
    assert_eq!(
        allowed,
        [
            "Allow ana/brief to fs.copy in public/",
            "Allow ana/brief to fs.copy in secrets/",
            "Allow ana/brief to agent using copy.list in a copy from public/ of fs, copy.read in a copy from public/ of fs and copy.write in a copy from public/ of fs, up to 3 actions",
            "Allow ana/brief to fs.compare in public/",
            "Allow ana/brief to fs.compare in secrets/",
        ]
    );
    let swapped = SWAP
        .replace("public/", "other/")
        .replace("secrets/", "public/")
        .replace("other/", "secrets/");
    let swapped = missing_with(&workshop(), &swapped);
    assert!(
        swapped.iter().any(|line| !allowed.contains(line)),
        "{swapped:?}"
    );
}

#[test]
fn a_name_that_the_program_also_has_does_not_make_a_part_impossible() {
    let part = "To fix {file}\nInput file: a file name\n\nCopy src/, into work\nAgent using work to change, up to 3 actions:\n  Fix {file}.\nCompare {work} with src/, into patch\nReturn patch\n";
    let source = "Program p\nInput work: a file name\n\nFix {work}, using ana/brief, into patch\nReturn patch\n";
    let bare = built_with(&workshop(), source, part).unwrap_err().message;
    let allows: Vec<&str> = bare.lines().skip(1).collect();
    let source = source.replace("name\n\n", &format!("name\n{}\n\n", allows.join("\n")));
    let joined = built_with(&workshop(), &source, part).unwrap();
    let ops = workshop();
    let shown = review(&joined, &|op| ops.iter().find(|spec| spec.name == op));
    assert_eq!(shown.by_others[0].allows, allows);
}

#[test]
fn a_line_that_starts_with_allow_is_text_without_parts_by_others() {
    for line in [
        "Allow yes/no answers in {file}, into out",
        "Allow 24/7 access for {file}, into out",
        "Allow yes/no to be the answer to {file}, into out",
        "Allow two days for {file}, into out",
    ] {
        let first = format!("Program p\nInput file: a file name\n\n{line}\nReturn out\n");
        assert!(built(&first, BRIEF).is_ok(), "{line}");
        let later = first.replace("\n\n", "\n\nThink of {file}\n");
        assert!(built(&later, BRIEF).is_ok(), "{line}");
        let own = first.replace("\n\n", "\n\nBrief the reports into {file}, using ./brief\n");
        assert!(built(&own, BRIEF).is_ok(), "{line}");
    }
}

#[test]
fn a_line_of_a_part_keeps_its_own_permissions() {
    fn step_permissions(steps: &[Step], told: &mut Vec<Vec<String>>) {
        for step in steps {
            if let Step::Instruct { can, .. } | Step::Act { can, .. } | Step::Agent { can, .. } =
                step
            {
                told.push(can.iter().map(ToString::to_string).collect());
            }
        }
    }
    let source = PROGRAM.replace(
        "\n\n",
        "\n\nFetch https://a.com/x, into page\nThink about {page}\n",
    );
    let mut told = Vec::new();
    step_permissions(&built(&source, BRIEF).unwrap().body, &mut told);
    let told: Vec<String> = told.into_iter().map(|can| can.join(", ")).collect();
    assert_eq!(
        told,
        [
            "http.get on a.com",
            "",
            "fs.read in reports/",
            "",
            "fs.write in briefs/",
            "sys_tell",
        ]
    );
}

#[test]
fn the_order_of_an_allow_does_not_depend_on_the_names_of_the_program() {
    let part = "To fix {file}\nInput file: a file name\n\nCopy one/, into a\nCopy two/, into a_1\nAgent using a, a_1 to change, up to 3 actions:\n  Fix {file}.\n";
    let source = |allows: &str| {
        format!("Program p\nInput a: a file name\n{allows}\nFix {{a}}, using ana/brief\n")
    };
    let bare = built_with(&workshop(), &source(""), part).unwrap_err();
    let allows: Vec<&str> = bare.message.lines().skip(1).collect();
    let pasted = format!("{}\n", allows.join("\n"));
    let joined = built_with(&workshop(), &source(&pasted), part).unwrap();
    let ops = workshop();
    let shown = review(&joined, &|op| ops.iter().find(|spec| spec.name == op));
    assert_eq!(shown.by_others[0].allows, allows);
}

#[test]
fn a_huge_count_is_never_cut() {
    let one = format!(
        "{LIST}For each word in {{words}}, up to 4294967295 messages:\n  Send {{word}} to bob@example.com\n"
    );
    let two = format!(
        "{one}{}",
        one.replace("words", "others")
            .replace("word ", "other ")
            .replace("{word}", "{other}")
    );
    let told = |part: &str| missing(part).concat();
    assert!(told(&one).ends_with("for each item, up to 4294967295 messages"));
    assert!(
        told(&two).ends_with("for each item, up to 8589934590 messages"),
        "{}",
        told(&two)
    );
}

#[test]
fn a_destination_with_a_variable_is_not_the_one_with_a_star() {
    let of = |place: &str| {
        missing_with(
            &driver(),
            &format!("Decide what {{file}} is: a or b, into kind\nStore {{kind}} in {place}\n"),
        )
    };
    assert_eq!(of("logs_*"), ["Allow ana/brief to db.write to logs_*"]);
    assert_eq!(
        of("logs_{kind}"),
        ["Allow ana/brief to db.write to logs_{...}"]
    );
}

fn facts_of(
    ops: &[OpSpec],
    source: &str,
) -> (Vec<Fact>, Vec<grusmi_abi::gained::Grant>, Vec<String>) {
    let find = |op: &str| ops.iter().find(|spec| spec.name == op);
    let built = compile(source, &Phrases::new(ops).unwrap())
        .unwrap_or_else(|error| panic!("{source}\n{error}"));
    let granted = granted(&built, &find);
    let shown = review(&built, &find);
    let mut told: Vec<String> = shown.copies.iter().map(ToString::to_string).collect();
    told.extend(
        shown
            .models
            .iter()
            .map(grusmi_abi::review::ModelStep::label),
    );
    (
        granted.iter().map(|grant| grant.fact.clone()).collect(),
        granted,
        told,
    )
}

#[test]
fn swapping_two_destinations_is_something_new() {
    let ops = [OpSpec {
        destinations: vec!["from".to_owned(), "to".to_owned()],
        ..op(
            "bank.move",
            "Move {text} from {from} to {to}",
            &["text", "from", "to"],
        )
    }];
    let source = "Program p\n\nMove \"5\" from savings to rent\n";
    let (before, same, _) = facts_of(&ops, source);
    assert!(gained(&same, &before).is_empty());
    let (_, swapped, _) = facts_of(&ops, "Program p\n\nMove \"5\" from rent to savings\n");
    assert_eq!(
        gained(&swapped, &before),
        ["does: change bank.move to rent, savings"]
    );
}

const TWO_ORIGINS: &str = "Program p\nInput file: a file name\n\nDecide what {file} is: a or b, into kind\nIf kind is a:\n  Copy secrets/, into work\n  Agent using work to change, up to 3 actions:\n    Improve it.\nOtherwise:\n  Copy public/, into work\n  Compare {work} with public/, into patch\n  Tell the operator {patch}\n";

#[test]
fn a_copy_keeps_every_folder_it_can_come_from() {
    let (before, _, told) = facts_of(&workshop(), TWO_ORIGINS);
    assert_eq!(
        told[..2],
        ["work from secrets/ of fs", "work from public/ of fs"]
    );
    let harmless = TWO_ORIGINS.replacen("Copy secrets/", "Copy public/", 1);
    let (known, _, _) = facts_of(&workshop(), &harmless);
    let (_, now, _) = facts_of(&workshop(), TWO_ORIGINS);
    let gained_now = gained(&now, &known).join("\n");
    assert!(
        gained_now.contains("with work from secrets/ of fs or from public/ of fs"),
        "{gained_now}"
    );
    assert!(gained_now.contains("a copy from secrets/ of fs or from public/ of fs"));
    assert!(gained(&now, &before).is_empty());
}

#[test]
fn a_copy_that_does_not_come_from_a_path_says_what_gave_it() {
    let mut ops = workshop();
    ops.push(OpSpec {
        returns: Some(grusmi_abi::Schema::Resource),
        destinations: vec!["branch".to_owned()],
        ..observing(op("git.take", "Take {branch}", &["branch"]))
    });
    let part =
        "Take main, into work\nAgent using work to change, up to 3 actions:\n  Improve it.\n";
    let allows = missing_with(&ops, part);
    assert_eq!(allows[0], "Allow ana/brief to git.take to main");
    assert!(
        allows[1].contains("copy.write in a copy from git.take main of git"),
        "{allows:?}"
    );
    let source = |branch: &str| format!("Program p\n\n{}", part.replace("main", branch));
    let (before, _, told) = facts_of(&ops, &source("main"));
    assert_eq!(told[0], "work from git.take main of git");
    let (_, moved, _) = facts_of(&ops, &source("release"));
    assert!(
        gained(&moved, &before)
            .iter()
            .any(|told| told.contains("git.take release"))
    );
}

#[test]
fn an_agent_says_the_destination_of_each_mode_alone() {
    let ops = [
        observing(op("crm.read", "Look at the clients", &[])),
        with_mode(
            "edit",
            OpSpec {
                destinations: vec!["account".to_owned()],
                ..op(
                    "crm.update",
                    "Update {account} with {text}",
                    &["account", "text"],
                )
            },
        ),
    ];
    let (_, _, told) = facts_of(
        &ops,
        "Program p\n\nAgent using crm to edit to acme, up to 2 actions:\n  Tidy up.\n",
    );
    assert_eq!(
        told,
        ["agent using crm to observe, crm to edit to acme, up to 2 actions"]
    );
}
