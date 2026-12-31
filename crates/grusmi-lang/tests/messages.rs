mod support;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::flows::leaks;
use grusmi_abi::review::{Review, review};
use grusmi_abi::{Executable, Step};
use grusmi_lang::{CompileError, Phrases};
use serde_json::json;
use support::{fetching, file_ops, game, looking, observing, op, secret, sending, with_mode};

fn ops() -> Vec<OpSpec> {
    let mut ops: Vec<OpSpec> = file_ops("fs").into_iter().map(secret).collect();
    ops.extend(game());
    ops.extend([
        fetching(),
        looking(),
        with_mode("send", sending()),
        with_mode(
            "file",
            OpSpec {
                destinations: vec!["drawer".to_owned()],
                ..op(
                    "desk.file",
                    "File {paper} in {drawer}",
                    &["paper", "drawer"],
                )
            },
        ),
        with_mode(
            "pay",
            OpSpec {
                class: OpClass::Commit,
                destinations: vec!["account".to_owned()],
                ..op("bank.pay", "Pay {account}", &["account"])
            },
        ),
        with_mode(
            "post",
            OpSpec {
                class: OpClass::Emit,
                exports: true,
                ..op("web.post", "Post {content} to {url}", &["content", "url"])
            },
        ),
        with_mode(
            "relay",
            OpSpec {
                class: OpClass::Emit,
                exports: true,
                destinations: vec!["room".to_owned(), "person".to_owned()],
                ..op(
                    "chat.relay",
                    "Relay to {room} for {person}",
                    &["room", "person"],
                )
            },
        ),
    ]);
    ops
}

fn with(ops: &[OpSpec], header: &str) -> Result<Executable, CompileError> {
    let source = format!("Program p\n\n{header}\n  Do the task.\nReturn \"done\"\n");
    grusmi_lang::compile(&source, &Phrases::new(ops).unwrap())
}

fn using(resources: &str, limits: &str) -> Executable {
    let header = format!("Agent using {resources}, up to {limits}:");
    with(&ops(), &header).unwrap_or_else(|error| panic!("{header}: {error}"))
}

fn problem(resources: &str, limits: &str) -> String {
    with(&ops(), &format!("Agent using {resources}, up to {limits}:"))
        .unwrap_err()
        .message
}

fn without_the_web() -> Vec<OpSpec> {
    let mut ops = ops();
    ops.retain(|op| op.name != "http.get");
    ops
}

const MAIL: &str = "mail to send to team@example.com";
const BOTH: &str = "mail to send to team@example.com and ana@example.com";
const LIMITS: &str = "20 actions and 2 messages";

#[test]
fn an_agent_writes_to_the_address_of_its_line() {
    assert_eq!(
        using(MAIL, LIMITS).can_text(),
        ["mail.look", "mail.send to team@example.com"]
    );
    assert_eq!(
        using(BOTH, LIMITS).can_text(),
        [
            "mail.look",
            "mail.send to ana@example.com",
            "mail.send to team@example.com"
        ]
    );
}

#[test]
fn an_agent_with_an_address_survives_a_json_round_trip() {
    let exe = using(BOTH, LIMITS);
    let text = serde_json::to_string(&exe).unwrap();
    assert_eq!(Executable::from_json(&text).unwrap(), exe);
    let step = serde_json::to_value(&exe.body[0]).unwrap();
    assert_eq!(step["limits"], json!({ "actions": 20, "messages": 2 }));
    assert_eq!(
        step["can"][1],
        json!({ "op": "mail.send", "scope": { "address": "ana@example.com" } })
    );
}

#[test]
fn any_driver_with_a_destination_of_its_own_follows_the_same_rule() {
    assert_eq!(
        using("desk to file to top and bottom", "5 actions").can_text(),
        ["desk.file to bottom", "desk.file to top"]
    );
    assert_eq!(
        problem("desk to file", "5 actions"),
        "an agent cannot choose the <drawer> of desk.file: write it in this line, as in desk to file to <drawer>"
    );
}

#[test]
fn an_agent_never_chooses_who_receives_something() {
    assert_eq!(
        problem("mail to send", LIMITS),
        "an agent cannot choose the <to> of mail.send: write it in this line, as in mail to send to <to>"
    );
    assert_eq!(
        problem("mail to send to {who}", LIMITS),
        "write the whole destination `{who}`: a variable cannot choose who receives this"
    );
    assert_eq!(
        problem("mail to send to team-{who}@example.com", LIMITS),
        "write the whole destination `team-{who}@example.com`: a variable cannot choose who receives this"
    );
}

#[test]
fn a_destination_is_one_word_written_once() {
    assert_eq!(
        problem("mail to send to the team", LIMITS),
        "`the team` is not a destination: write it as one word, with `and` between several"
    );
    assert_eq!(
        problem("mail to send to a@x.com and a@x.com", LIMITS),
        "the destination a@x.com of mail is repeated"
    );
    assert_eq!(
        problem("mail to send to a@x.com to b@x.com", LIMITS),
        "`a@x.com to b@x.com` is not a destination: write it as one word, with `and` between several"
    );
}

#[test]
fn a_destination_that_nothing_uses_does_not_compile() {
    for (resources, place) in [
        ("game to play to ana", "game"),
        ("notes/ to change to ana", "notes/"),
    ] {
        assert_eq!(
            problem(resources, "5 actions"),
            format!("what the agent does with {place} takes no destination: remove to ana")
        );
    }
}

#[test]
fn an_operation_that_commits_or_has_two_destinations_is_not_for_an_agent() {
    assert_eq!(
        problem("bank to pay to savings", LIMITS),
        "an agent cannot use bank.pay: it would choose the <account>, which only a line of the program can write"
    );
    assert_eq!(
        problem("chat to relay to lobby", LIMITS),
        "an agent cannot use chat.relay: it would choose the <room>, which only a line of the program can write"
    );
}

#[test]
fn observing_a_node_that_also_sends_needs_no_address() {
    assert_eq!(using("mail", "5 actions").can_text(), ["mail.look"]);
    let queried = observing(OpSpec {
        destinations: vec!["box".to_owned()],
        ..op("mail.find", "Find in {box}", &["box"])
    });
    let ops = [queried, with_mode("send", sending())];
    let exe = with(&ops, &format!("Agent using {MAIL}, up to {LIMITS}:")).unwrap();
    assert_eq!(
        exe.can_text(),
        ["mail.find", "mail.send to team@example.com"]
    );
}

#[test]
fn an_agent_that_sends_says_how_many_messages() {
    for resources in [MAIL, "https://a.com to post"] {
        let error = with(
            &without_the_web(),
            &format!("Agent using {resources}, up to 20 actions:"),
        )
        .unwrap_err();
        assert_eq!(
            error.message,
            "an agent that sends needs a limit of messages, as in up to 20 actions and 2 messages"
        );
    }
    assert_eq!(
        problem("game to play", LIMITS),
        "this agent sends nothing: remove the limit of messages"
    );
    assert_eq!(
        problem("mail", LIMITS),
        "this agent sends nothing: remove the limit of messages"
    );
}

#[test]
fn the_limits_of_an_agent_that_sends_are_read_and_told_the_same_way() {
    for (written, told) in [
        ("20 actions and 2 messages", "20 actions and 2 messages"),
        ("1 action and 1 message", "1 action and 1 message"),
        ("1 hour and 2 messages", "60 minutes and 2 messages"),
        (
            "20 actions, 10 minutes and 2 messages",
            "20 actions, 10 minutes and 2 messages",
        ),
    ] {
        let exe = using(MAIL, written);
        let Step::Agent { limits, .. } = &exe.body[0] else {
            panic!("not an agent")
        };
        assert_eq!(limits.to_string(), told);
    }
}

#[test]
fn a_limit_of_messages_alone_does_not_stop_an_agent() {
    assert_eq!(
        problem(MAIL, "2 messages"),
        "a limit of messages does not stop an agent: write also a limit of actions or time"
    );
}

#[test]
fn a_limit_of_messages_that_is_not_one_does_not_compile() {
    assert_eq!(
        problem(MAIL, "20 actions and 0 messages"),
        "a limit must be at least 1"
    );
    for written in [
        "2 messages and 20 actions",
        "20 actions and 2 messages and 1 hour",
        "2 messages, 20 actions and 1 hour",
        "20 actions, 2 messages",
        "20 actions and 2 mails",
    ] {
        let message = problem(MAIL, written);
        assert!(message.contains("is not a limit"), "{written}: {message}");
    }
}

#[test]
fn confidential_data_needs_a_share_with_each_address() {
    let source = |shares: &str| {
        format!(
            "Program p\n{shares}\nAgent using reports/, {BOTH}, up to {LIMITS}:\n  Tell them.\nReturn \"done\"\n"
        )
    };
    let leaking = |shares: &str| {
        let phrases = Phrases::new(&ops()).unwrap();
        let exe = grusmi_lang::compile(&source(shares), &phrases).unwrap();
        let mut found = leaks(&exe, &|op| phrases.facts(op));
        found.retain(|leak| leak.contains("reports/"));
        found
    };
    let line = |address: &str, line: u32| {
        format!("line {line} sends reports/ to {address}; add: Share reports/ with {address}")
    };
    assert_eq!(
        leaking(""),
        [line("ana@example.com", 3), line("team@example.com", 3)]
    );
    assert_eq!(
        leaking("Share reports/ with ana@example.com\n"),
        [line("team@example.com", 4)]
    );
    assert_eq!(
        leaking("Share reports/ with ana@example.com\nShare reports/ with team@example.com\n"),
        Vec::<String>::new()
    );
}

fn reviewed(resources: &str) -> Review {
    reviewed_up_to(resources, LIMITS)
}

fn reviewed_up_to(resources: &str, limits: &str) -> Review {
    let ops = ops();
    let exe = using(resources, limits);
    review(&exe, &|name| ops.iter().find(|op| op.name == name))
}

#[test]
fn approving_tells_to_whom_an_agent_may_write_and_how_many_times() {
    let review = reviewed(BOTH);
    let [model] = review.models.as_slice() else {
        panic!("{:?}", review.models)
    };
    assert_eq!(
        model.label(),
        "agent using mail to observe, mail to send to ana@example.com and team@example.com, up to 20 actions and 2 messages, and can send data out: up to 2 messages to ana@example.com and team@example.com"
    );
    let done: Vec<String> = review.actions.iter().map(|action| action.label()).collect();
    assert_eq!(
        done,
        [
            "observe mail.look",
            "emit mail.send to ana@example.com",
            "emit mail.send to team@example.com",
        ]
    );
}

#[test]
fn a_new_address_or_a_wider_limit_is_a_difference() {
    let changes = reviewed(BOTH).changes_since(&reviewed(MAIL));
    assert!(
        changes.contains(&"+ does: emit mail.send to ana@example.com".to_owned()),
        "{changes:?}"
    );
    let wider = reviewed_up_to(MAIL, "20 actions and 5 messages");
    let agent = |sign: &str, most: u32| {
        format!(
            "{sign} models: agent using mail to observe, mail to send to team@example.com, up to 20 actions and {most} messages, and can send data out: up to {most} messages to team@example.com"
        )
    };
    assert_eq!(
        wider.changes_since(&reviewed(MAIL)),
        [
            agent("+", 5),
            "+ in one run: at most 5 messages to team@example.com".to_owned(),
            agent("-", 2),
            "- in one run: at most 2 messages to team@example.com".to_owned(),
        ]
    );
}

#[test]
fn agents_that_write_to_different_people_run_in_parallel() {
    let both = |first: &str, second: &str| {
        let agent =
            |to: &str| format!("  Agent using mail to send to {to}, up to {LIMITS}:\n    Write.\n");
        let source = format!(
            "Program p\n\nIn parallel:\n{}{}Return \"done\"\n",
            agent(first),
            agent(second)
        );
        grusmi_lang::compile(&source, &Phrases::new(&ops()).unwrap()).map_err(|error| error.message)
    };
    assert!(both("a@x.com", "b@x.com").is_ok());
    assert_eq!(
        both("a@x.com", "a@x.com").unwrap_err(),
        "this branch and the one on line 4 change a@x.com, and an agent cannot share what it changes"
    );
}

#[test]
fn the_domain_of_an_address_is_the_same_in_any_case() {
    assert_eq!(
        using("mail to send to Team@EXAMPLE.com", LIMITS).can_text(),
        ["mail.look", "mail.send to Team@example.com"]
    );
    assert_eq!(
        problem(
            "mail to send to team@example.com and team@EXAMPLE.com",
            LIMITS
        ),
        "the destination team@example.com of mail is repeated"
    );
    let compiled = |source: &str| {
        let ops = ops();
        grusmi_lang::compile(source, &Phrases::new(&ops).unwrap())
    };
    let agent =
        |to: &str| format!("  Agent using mail to send to {to}, up to {LIMITS}:\n    Write.\n");
    let error = compiled(&format!(
        "Program p\n\nIn parallel:\n{}{}Return \"done\"\n",
        agent("team@example.com"),
        agent("team@EXAMPLE.com")
    ))
    .unwrap_err();
    assert_eq!(
        error.message,
        "this branch and the one on line 4 change team@example.com, and an agent cannot share what it changes"
    );
    for (shared, sent) in [
        ("team@example.com", "team@EXAMPLE.com"),
        ("team@EXAMPLE.com", "team@example.com"),
    ] {
        let source = format!(
            "Program p\nShare note with {shared}\nInput note: x\n\nSend {{note}} to {sent}\nReturn \"done\"\n"
        );
        let executable = compiled(&source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(executable.shares[0].destination, "team@example.com");
        let step = serde_json::to_value(&executable.body[0]).unwrap();
        assert_eq!(
            step["arguments"]["to"],
            json!([{ "text": "team@example.com" }])
        );
    }
}
