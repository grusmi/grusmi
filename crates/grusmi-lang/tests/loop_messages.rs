mod support;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::review::{Review, review};
use grusmi_abi::{Executable, Loop, Quota, Step};
use grusmi_lang::{CompileError, Phrases, compile};
use serde_json::json;
use support::{file_ops, op, sending, with_mode};

const EACH: &str = "For each city in {cities}";
const SEND: &str = "  Send {city} to a@x.com\n";

fn erasing() -> OpSpec {
    with_mode(
        "erase",
        OpSpec {
            class: OpClass::Commit,
            ..op("fs.erase", "Erase {path}", &["path"])
        },
    )
}

fn ops() -> Vec<OpSpec> {
    let mut ops = file_ops("fs").to_vec();
    ops.extend([with_mode("send", sending()), erasing()]);
    ops
}

fn with(header: &str, body: &str) -> Result<Executable, CompileError> {
    let source = format!(
        "Program p\nInput cities (public): x, as a list of text\n\n{EACH}{header}:\n{body}Return \"done\"\n"
    );
    compile(&source, &Phrases::new(&ops()).unwrap())
}

fn repeated(executable: &Executable) -> &Loop {
    match &executable.body[0] {
        Step::ForEach(repeated) => repeated,
        other => panic!("not a loop: {other:?}"),
    }
}

fn quota(header: &str, body: &str) -> Quota {
    let exe = with(header, body).unwrap_or_else(|error| panic!("{header}: {error}"));
    repeated(&exe).messages.expect("the loop has a quota")
}

fn counted(most: u32, each: u32) -> Quota {
    Quota {
        most: most.try_into().unwrap(),
        each: each.try_into().unwrap(),
    }
}

fn problem(header: &str, body: &str) -> (u32, String) {
    let error = with(header, body).unwrap_err();
    (error.line, error.message)
}

#[test]
fn a_loop_that_sends_writes_how_many_messages() {
    assert_eq!(quota(", up to 20 messages", SEND), counted(20, 1));
    assert_eq!(quota(", up to 1 message", SEND), counted(1, 1));
    assert_eq!(
        problem("", SEND),
        (
            4,
            "this loop sends: write how many messages at most, as in For each city in {cities}, up to 20 messages:"
                .to_owned()
        )
    );
    assert_eq!(problem(", up to 3 at once", SEND).0, 4);
}

#[test]
fn a_loop_through_the_parts_of_a_text_also_counts() {
    let source = |limit: &str| {
        format!(
            "Program p\nInput report (public): a long text\n\nFor each part of {{report}}{limit}:\n  Send {{part}} to a@x.com\nReturn \"done\"\n"
        )
    };
    let phrases = Phrases::new(&ops()).unwrap();
    assert!(compile(&source(", up to 20 messages"), &phrases).is_ok());
    assert!(
        compile(&source(""), &phrases)
            .unwrap_err()
            .message
            .ends_with("as in For each part of {report}, up to 20 messages:")
    );
}

#[test]
fn the_messages_and_the_items_at_once_go_in_any_order() {
    for header in [
        ", up to 20 messages, up to 3 at once",
        ", up to 3 at once, up to 20 messages",
    ] {
        let exe = with(header, SEND).unwrap();
        let found = repeated(&exe);
        assert_eq!(found.at_once.get(), 3, "{header}");
        assert_eq!(found.messages, Some(counted(20, 1)), "{header}");
    }
    let body = "  Name {city}, into name\n  Send {name} to a@x.com\n";
    let source = format!(
        "Program p\nInput cities (public): x, as a list of text\n\n{EACH}, up to 20 messages, up to 3 at once, collecting name into names:\n{body}Return names\n"
    );
    assert!(compile(&source, &Phrases::new(&ops()).unwrap()).is_ok());
}

#[test]
fn a_limit_of_a_loop_is_written_once_and_is_a_number() {
    for header in [
        ", up to 20 messages, up to 3 messages",
        ", up to 2 at once, up to 3 at once",
        ", up to 20 mails",
        ", up to messages",
        ", up to many messages",
        ", up to +2 messages",
        ", up to 0 messages",
        ", up to 5000000000 messages",
    ] {
        assert!(with(header, SEND).is_err(), "{header}");
    }
    assert_eq!(
        problem(", up to 0 messages", SEND),
        (
            4,
            "`0` messages is not possible: write a number from 1".to_owned()
        )
    );
}

#[test]
fn a_limit_of_messages_where_nothing_sends_does_not_compile() {
    for body in [
        "  Judge {city}\n",
        "  Agent using notes/, up to 3 actions:\n    Look for {city}.\n",
    ] {
        assert_eq!(
            problem(", up to 20 messages", body),
            (
                4,
                "nothing inside this loop sends: remove the limit of messages".to_owned()
            )
        );
    }
}

#[test]
fn every_send_of_an_item_counts() {
    let twice = "  Send {city} to a@x.com\n  Send {city} to b@x.com\n";
    assert_eq!(quota(", up to 20 messages", twice), counted(20, 2));
}

#[test]
fn of_several_branches_the_one_that_sends_the_most_counts() {
    let body = "  Decide {city}: a, b or c, into kind\n  Send {city} to a@x.com\n  If kind is a:\n    Send {city} to b@x.com\n  Otherwise:\n    If kind is b:\n      Send {city} to b@x.com\n      Send {city} to c@x.com\n      Send {city} to d@x.com\n    Otherwise:\n      Judge {city}\n";
    assert_eq!(quota(", up to 20 messages", body), counted(20, 4));
}

#[test]
fn an_agent_inside_a_loop_adds_its_own_limit() {
    let agent = "  Agent using mail to send to b@x.com, up to 9 actions and 3 messages:\n    Tell them about {city}.\n";
    assert_eq!(quota(", up to 20 messages", agent), counted(20, 3));
    assert_eq!(
        quota(", up to 20 messages", &format!("{SEND}{agent}")),
        counted(20, 4)
    );
    assert_eq!(problem("", agent).0, 4);
}

#[test]
fn an_operation_that_commits_cannot_go_inside_a_loop() {
    let refusal = "fs.erase cannot go inside a loop: what it does cannot be undone".to_owned();
    for (body, line) in [
        ("  Erase notes/a.txt\n", 5),
        (
            "  Agent using notes/ to erase, up to 3 actions:\n    Clean.\n",
            5,
        ),
        (
            "  Decide {city}: a or b, into kind\n  If kind is a:\n    Erase notes/a.txt\n",
            7,
        ),
    ] {
        assert_eq!(problem("", body), (line, refusal.clone()), "{body}");
    }
}

#[test]
fn several_agents_at_once_do_not_write_to_the_same_person() {
    let agent = "  Agent using mail to send to b@x.com, up to 9 actions and 3 messages:\n    Tell them about {city}.\n";
    assert_eq!(
        problem(", up to 20 messages, up to 2 at once", agent),
        (
            5,
            "several items at once would change b@x.com through this agent: remove up to 2 at once from the loop"
                .to_owned()
        )
    );
}

#[test]
fn the_limit_survives_a_json_round_trip() {
    let exe = with(", up to 20 messages", SEND).unwrap();
    let text = serde_json::to_string(&exe).unwrap();
    assert_eq!(Executable::from_json(&text).unwrap(), exe);
    let step = serde_json::to_value(&exe.body[0]).unwrap();
    assert_eq!(step["messages"], json!({ "most": 20, "each": 1 }));
    let silent = with("", "  Judge {city}\n").unwrap();
    let step = serde_json::to_value(&silent.body[0]).unwrap();
    assert!(step.get("messages").is_none());
}

fn reviewed(header: &str, body: &str) -> Review {
    let ops = ops();
    let exe = with(header, body).unwrap();
    review(&exe, &|name| ops.iter().find(|op| op.name == name))
}

fn told(review: &Review) -> Vec<(u32, String)> {
    review
        .sending
        .iter()
        .map(|sending| (sending.line, sending.label()))
        .collect()
}

#[test]
fn approving_tells_to_whom_a_loop_sends_and_how_many_times() {
    assert_eq!(
        told(&reviewed(", up to 20 messages", SEND)),
        [(4, "sends to a@x.com, at most 20 messages".to_owned())]
    );
    let body = "  Send {city} to a@x.com\n  Send {city} to b@x.com\n  Send {city} to a@x.com\n  Agent using mail to send to c@x.com, up to 9 actions and 1 message:\n    Tell them about {city}.\n";
    assert_eq!(
        told(&reviewed(", up to 1 message", body)),
        [(
            4,
            "sends to a@x.com, b@x.com and c@x.com, at most 1 message".to_owned()
        )]
    );
    assert_eq!(told(&reviewed("", "  Judge {city}\n")), []);
}

#[test]
fn another_limit_is_a_difference() {
    let changes =
        reviewed(", up to 50 messages", SEND).changes_since(&reviewed(", up to 20 messages", SEND));
    assert_eq!(
        changes,
        [
            "+ a loop: sends to a@x.com, at most 50 messages",
            "+ in one run: at most 50 messages to a@x.com",
            "- a loop: sends to a@x.com, at most 20 messages",
            "- in one run: at most 20 messages to a@x.com",
        ]
    );
}

fn reviewed_whole(body: &str) -> Review {
    let source = format!(
        "Program p\nInput cities (public): x, as a list of text\nInput wet (public): x, as yes or no\n\n{body}Judge {{wet}} and {{cities}}\nReturn \"done\"\n"
    );
    let ops = ops();
    let exe = grusmi_lang::compile(&source, &Phrases::new(&ops).unwrap())
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    review(&exe, &|name| ops.iter().find(|op| op.name == name))
}

const ONE_LOOP: &str = "For each city in {cities}, up to 5 messages:\n  Send {city} to a@x.com\nSend {wet} to b@x.com\n";

#[test]
fn another_loop_like_the_one_there_was_is_a_difference() {
    let another = format!("{ONE_LOOP}{}", ONE_LOOP.split_once("Send {wet}").unwrap().0);
    assert_eq!(
        reviewed_whole(&another).changes_since(&reviewed_whole(ONE_LOOP)),
        [
            "+ a loop: sends to a@x.com, at most 5 messages",
            "+ in one run: at most 10 messages to a@x.com",
            "+ repeats for each item: Send {city} to a@x.com (mail.send)",
            "- in one run: at most 5 messages to a@x.com",
        ]
    );
}

#[test]
fn approving_tells_how_many_messages_each_one_receives_in_a_run() {
    let totals = |body: &str| -> Vec<String> {
        let review = reviewed_whole(body);
        review.totals.iter().map(|total| total.label()).collect()
    };
    assert_eq!(
        totals(ONE_LOOP),
        [
            "at most 5 messages to a@x.com",
            "at most 1 message to b@x.com"
        ]
    );
    let agent = "Agent using mail to send to a@x.com and b@x.com, up to 9 actions and 3 messages:\n  Tell them.\n";
    assert_eq!(
        totals(&format!("{ONE_LOOP}{agent}")),
        [
            "at most 8 messages to a@x.com",
            "at most 4 messages to b@x.com"
        ]
    );
    let branches = "If wet is yes:\n  Send {wet} to a@x.com\n  Send {wet} to a@x.com\nOtherwise:\n  Send {wet} to a@x.com\n  Send {wet} to b@x.com\n";
    assert_eq!(
        totals(branches),
        [
            "at most 2 messages to a@x.com",
            "at most 1 message to b@x.com"
        ]
    );
    let parallel = "In parallel:\n  Send {wet} to a@x.com\n  Send \"rain\" to a@x.com\n";
    assert_eq!(totals(parallel), ["at most 2 messages to a@x.com"]);
    assert_eq!(totals(""), [] as [&str; 0]);
}
