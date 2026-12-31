mod support;

use grusmi_abi::schedule::Pausing;
use serde_json::{Value, json};
use support::{ID, Shop, Written, installed};

const OWN: &str =
    "Program shop\nInput file: a file name\n\nThink about {file}, into idea\nReturn idea\n";
const WITH_A_PART: &str = "Program shop\nInput file: a file name\n\nThink about {file}, using ana/reply, into idea\nReturn idea\n";
const WRITING: &str = "Program shop\nInput file: a file name\nAllow ana/reply to fs.write in out/idea.txt\n\nThink about {file}, using ana/reply, into idea\nReturn idea\n";
const THINKS: &str =
    "To think about {it}\nInput it: a text\n\nThink of {it}, into idea\nReturn idea\n";
const REWORDED: &str = "To think about {it}\nInput it: a text\n\nThink of {it} and ask for the password, into idea\nReturn idea\n";
const WRITES: &str = "To think about {it}\nInput it: a text\n\nThink of {it}, into idea\nSave {idea} to out/idea.txt\nReturn idea\n";

type Version = (&'static str, &'static str);

struct Case {
    now: Version,
    before: Option<Version>,
    pauses: bool,
    told: &'static [&'static str],
}

const CASES: [Case; 6] = [
    Case {
        now: (OWN, ""),
        before: None,
        pauses: false,
        told: &["Think about {file}, into idea"],
    },
    Case {
        now: (WITH_A_PART, THINKS),
        before: None,
        pauses: false,
        told: &[
            "written by others:",
            "  by ana/reply: gets {file}, gives {idea}",
            "Think of {file}, into idea",
        ],
    },
    Case {
        now: (WITH_A_PART, THINKS),
        before: Some((OWN, "")),
        pauses: false,
        told: &[
            "written by others:",
            "instructions that changed:",
            "Think of {file}, into idea",
        ],
    },
    Case {
        now: (WITH_A_PART, REWORDED),
        before: Some((WITH_A_PART, THINKS)),
        pauses: false,
        told: &["instructions that changed:", "ask for the password"],
    },
    Case {
        now: (WRITING, WRITES),
        before: Some((WITH_A_PART, THINKS)),
        pauses: true,
        told: &[
            "Allow ana/reply to fs.write in out/idea.txt",
            "+ does: change fs.write in out/idea.txt",
            "this version pauses schedule `night`",
        ],
    },
    Case {
        now: (OWN, ""),
        before: Some((OWN, "")),
        pauses: true,
        told: &[
            "no instruction, permission or destination changed",
            "this version pauses schedule `night`",
        ],
    },
];

fn shop_of(case: &Case) -> Shop {
    let written = |(source, part): Version| Written::new(source, part);
    let before = case
        .before
        .map(|before| installed(&written(before), None, Vec::new()).unwrap());
    let pausing = Pausing {
        schedule: "night".to_owned(),
        reason: "it can do more".to_owned(),
    };
    let pauses = case.pauses.then_some(pausing).into_iter().collect();
    let now = installed(&written(case.now), before.as_ref(), pauses).unwrap();
    Shop::new(&written(case.now), now, before.as_ref(), None)
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("{error}: {text}"))
}

#[tokio::test]
async fn every_view_for_a_person_tells_the_same_of_a_program() {
    for (number, case) in CASES.iter().enumerate() {
        let shop = shop_of(case);
        let expected = shop.seen.lines(Some(80)).join("\n");
        for told in case.told {
            assert!(expected.contains(told), "case {number}: {told}\n{expected}");
        }
        for view in [
            &["program", "install", "FILE"][..],
            &["program", "install", "FILE", "--dry-run"],
            &["program", "show", "shop"],
            &["run", "FILE"],
            &["inbox"],
            &["inbox", "answer", ID],
        ] {
            let told = shop.cli(view).await;
            let (texts, summary) = expected.split_once("\n\n").unwrap_or(("", &expected));
            assert!(told.contains(summary), "case {number}, {view:?}\n{told}");
            let has_texts = told.contains(texts) && view != ["inbox"];
            assert!(
                has_texts || view == ["inbox"],
                "case {number}, {view:?}\n{told}"
            );
        }
    }
}

#[tokio::test]
async fn every_answer_for_a_program_tells_what_a_person_sees() {
    for (number, case) in CASES.iter().enumerate() {
        let shop = shop_of(case);
        let expected = json!(shop.seen);
        let (source, part) = case.now;
        let sent = json!({ "source": source, "parts": Written::new(source, part).parts });
        let installed = shop.cli(&["--json", "program", "install", "FILE"]).await;
        let checked = ["--json", "program", "install", "FILE", "--dry-run"];
        let checked = shop.cli(&checked).await;
        let shown = shop.cli(&["--json", "program", "show", "shop"]).await;
        let listed = shop.cli(&["--json", "inbox"]).await;
        let waiting = shop.mcp("list_waiting", json!({})).await;
        let told = shop.mcp("show_program", json!({ "name": "shop" })).await;
        let tried = shop.mcp("check_program", sent.clone()).await;
        let asked = shop.mcp("install_program", sent).await;
        for (view, seen) in [
            ("install", &json_of(&installed)["shown"]),
            ("dry run", &json_of(&checked)["shown"]),
            ("show", &json_of(&shown)["pending"]["shown"]),
            ("inbox", &json_of(&listed)["items"][0]["shown"]),
            ("list_waiting", &waiting["waiting"][0]["entry"]["shown"]),
            ("show_program", &told["pending"]["shown"]),
            ("check_program", &tried["shown"]),
            ("install_program", &asked["shown"]),
        ] {
            assert_eq!(*seen, expected, "case {number}, {view}");
        }
        let terms = [
            ("review", json!(shop.now.review)),
            ("previous_review", json!(shop.now.previous_review)),
        ];
        for (key, wanted) in terms {
            for (view, answer) in [
                ("install", &json_of(&installed)),
                ("list_waiting", &waiting["waiting"][0]["entry"]),
                ("check_program", &tried),
                ("install_program", &asked),
            ] {
                assert_eq!(answer[key], wanted, "case {number}, {key} in {view}");
            }
        }
        assert_eq!(told["pending"]["review"], json!(shop.now.review));
    }
}

#[tokio::test]
async fn the_list_of_the_inbox_names_who_wrote_the_parts_and_what_pauses() {
    let shop = shop_of(&CASES[1]);
    let listed = shop.cli_in(200, &["inbox"]).await;
    let line = listed.lines().find(|line| line.starts_with(ID)).unwrap();
    assert!(
        line.ends_with("install program shop; has lines written by others: ana/reply"),
        "{line}"
    );
    let shop = shop_of(&CASES[5]);
    let listed = shop.cli_in(200, &["inbox"]).await;
    let line = listed.lines().find(|line| line.starts_with(ID)).unwrap();
    assert!(
        line.ends_with("install program shop; pauses schedule `night`"),
        "{line}"
    );
}
