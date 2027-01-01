mod support;

use std::collections::BTreeMap;

use grusmi_abi::destinations::Listed;
use grusmi_abi::device::OpSpec;
use grusmi_lang::{Phrases, compile, unvisited};
use support::{fetching, file_ops, observing, op, sending, with_mode};

fn at(destination: &str, spec: OpSpec) -> OpSpec {
    OpSpec {
        exports: true,
        destinations: vec![destination.to_owned()],
        ..spec
    }
}

fn searching(node: &str, phrase: &str, place: &str) -> OpSpec {
    let name = format!("{node}.search");
    let spec = op(&name, phrase, &["question", place]);
    at(place, observing(with_mode("search", spec)))
}

type Node<'n> = (OpSpec, Option<(&'n str, &'n [&'n str])>);

fn world() -> Vec<Node<'static>> {
    let comment = op(
        "tracker.comment",
        "Comment {body} in {repo}",
        &["body", "repo"],
    );
    let mut ops: Vec<Node<'_>> = file_ops("fs").map(|op| (op, None)).into();
    ops.extend([
        (
            searching("docs", "Look up {question} in {site}", "site"),
            Some(("site", &["learn.microsoft.com"][..])),
        ),
        (at("repo", comment), Some(("repo", &["acme/shop"][..]))),
        (
            searching("tracker", "Find {question} in the issues of {repo}", "repo"),
            Some(("repo", &["acme/shop"][..])),
        ),
        (sending(), Some(("to", &["ana@example.com"][..]))),
        (
            OpSpec {
                name: "web.get".to_owned(),
                ..fetching()
            },
            Some(("url", &["www.example.com", "metrics.example.com:8443"][..])),
        ),
    ]);
    ops
}

fn told_in(world: Vec<Node<'_>>, parts: &[(&str, &str)], source: &str) -> Vec<String> {
    let ops: Vec<OpSpec> = world.iter().map(|(op, _)| op.clone()).collect();
    let listed = |name: &str| {
        let (_, places) = world.iter().find(|(op, _)| op.name == name)?;
        let (parameter, places) = (*places)?;
        let places = places.iter().map(ToString::to_string).collect();
        Some(Listed::from([(parameter.to_owned(), places)]))
    };
    let parts: BTreeMap<String, String> = parts
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect();
    let phrases = Phrases::new(&ops)
        .unwrap()
        .reaching(listed)
        .with_parts(parts);
    let executable = compile(source, &phrases).unwrap_or_else(|error| panic!("{source}\n{error}"));
    unvisited(&executable, &phrases)
        .iter()
        .map(|found| format!("{}: {}", executable.label(found.line), found.told()))
        .collect()
}

fn told(source: &str) -> Vec<String> {
    told_in(world(), &[], source)
}

fn line(text: &str) -> Vec<String> {
    told(&format!("Program p\n\n{text}, into it\nReturn it\n"))
}

const DOCS: &str = "docs goes there: write Look up <question> in learn.microsoft.com";

#[test]
fn a_line_for_a_model_that_names_a_place_is_told() {
    assert_eq!(
        line("Search learn.microsoft.com about timers"),
        [format!(
            "line 3: a model does this line, and it does not go to learn.microsoft.com. {DOCS}"
        )]
    );
    assert_eq!(
        line("Look at https://learn.microsoft.com/en-us/timers and explain them"),
        [format!(
            "line 3: a model does this line, and it does not go to https://learn.microsoft.com/en-us/timers. {DOCS}"
        )]
    );
}

#[test]
fn a_place_inside_an_address_is_told_once() {
    assert_eq!(
        line("Compare https://learn.microsoft.com/a with learn.microsoft.com"),
        [format!(
            "line 3: a model does this line, and it does not go to https://learn.microsoft.com/a. {DOCS}"
        )]
    );
}

#[test]
fn each_kind_of_place_says_how_its_line_is_written() {
    for (text, place, way) in [
        (
            "Summarize what is open in acme/shop.",
            "acme/shop",
            "tracker goes there: write Find <question> in the issues of acme/shop",
        ),
        (
            "Write to Ana@Example.com about it",
            "ana@example.com",
            "mail goes there: write Send <content> to ana@example.com",
        ),
        (
            "Summarize (https://www.example.com/news).",
            "https://www.example.com/news",
            "web goes there: write Fetch https://www.example.com/news",
        ),
        (
            "Check metrics.example.com for errors",
            "metrics.example.com",
            "web goes there: write Fetch https://metrics.example.com:8443/",
        ),
    ] {
        assert_eq!(
            line(text),
            [format!(
                "line 3: a model does this line, and it does not go to {place}. {way}"
            )],
            "{text}"
        );
    }
}

#[test]
fn an_address_that_no_node_reaches_is_told_too() {
    for (text, place) in [
        (
            "Summarize HTTPS://other.example/a",
            "HTTPS://other.example/a",
        ),
        (
            "Summarize http://www.example.com:81/",
            "http://www.example.com:81/",
        ),
    ] {
        assert_eq!(
            line(text),
            [format!(
                "line 3: a model does this line, and it does not go to {place}. No node here goes there"
            )]
        );
    }
    let asked = |url: &str| {
        told(&format!(
            "Program p\nInput day (public): an integer from 1 to 9\n\nSummarize {url}, into it\nReturn it\n"
        ))
    };
    assert_eq!(
        asked("https://www.example.com?day={day}"),
        [
            "line 4: a model does this line, and it does not go to https://www.example.com?day={day}. web goes there: write Fetch https://www.example.com?day={day}"
        ]
    );
    assert_eq!(
        asked("https://{day}.example.com/"),
        [
            "line 4: a model does this line, and it does not go to https://{day}.example.com/. No node here goes there"
        ]
    );
}

#[test]
fn only_a_whole_word_names_a_place() {
    for text in [
        "Explain docs.learn.microsoft.com",
        "Explain learn.microsoft.com.evil",
        "Explain learn.microsoft.common",
        "Explain acme/shopping and acme/shop-2",
        "Explain acme/Shop",
        "Write to mariana@example.com",
        "Explain what https means",
        "Explain the word xhttps://a",
    ] {
        assert_eq!(line(text), Vec::<String>::new(), "{text}");
    }
    let source =
        "Program p\nInput team (public): who\n\nWrite a greeting for {team}, into it\nReturn it\n";
    let world = vec![(sending(), Some(("to", &["team"][..])))];
    assert_eq!(told_in(world, &[], source), Vec::<String>::new());
}

#[test]
fn every_line_that_a_model_does_is_read() {
    let source = "Program p\nInput topics (public): them, as a list of text\n\nDecide whether learn.microsoft.com is up: up or down, into state\nIf state is up:\n  Explain learn.microsoft.com, into one\n  Tell the operator {one}\nFor each topic in {topics}:\n  Explain {topic} as learn.microsoft.com does, into two\n  Save {two} to notes/a.txt\nTell the operator \"see learn.microsoft.com\"\nReturn \"https://learn.microsoft.com/\"\n";
    let lines: Vec<String> = told(source)
        .iter()
        .map(|told| told.split(':').next().unwrap().to_owned())
        .collect();
    assert_eq!(lines, ["line 4", "line 6", "line 9"]);
}

#[test]
fn an_agent_that_has_the_node_is_not_told() {
    let agent = |resources: &str, objective: &str| {
        told(&format!(
            "Program p\n\nAgent using {resources}, up to 5 actions, into it:\n  {objective}\nReturn it\n"
        ))
    };
    assert_eq!(
        agent("notes/", "Read acme/shop and take notes"),
        [
            "line 3: this agent does not go to acme/shop. tracker goes there: write Find <question> in the issues of acme/shop"
        ]
    );
    for (resources, objective) in [
        (
            "https://www.example.com",
            "Read https://www.example.com/news and take notes",
        ),
        ("https://www.example.com", "Read www.example.com"),
    ] {
        assert_eq!(
            agent(resources, objective),
            Vec::<String>::new(),
            "{resources}"
        );
    }
}

#[test]
fn a_node_that_does_not_say_its_hosts_may_open_an_address() {
    let world = vec![(fetching(), None)];
    assert_eq!(
        told_in(
            world,
            &[],
            "Program p\n\nSummarize https://a.example/b, into it\nReturn it\n"
        ),
        [
            "line 3: a model does this line, and it does not go to https://a.example/b. http goes there: write Fetch https://a.example/b"
        ]
    );
}

#[test]
fn what_others_wrote_is_cleaned_and_short() {
    let long = format!("https://a.example/{}", "x".repeat(5_000));
    let part = format!("To look\n\nSummarize {long}, into it\nReturn it\n");
    let told = told_in(
        world(),
        &[("ana/look", &part)],
        "Program p\n\nLook, using ana/look, into it\nReturn it\n",
    );
    let [only] = told.as_slice() else {
        panic!("{told:?}");
    };
    assert!(
        only.starts_with("ana/look:3: a model does this line"),
        "{only}"
    );
    assert!(only.contains("x…. No node here goes there"), "{only}");
    assert!(only.chars().count() < 300, "{}", only.len());

    let tricky = OpSpec {
        phrases: vec!["Seek \u{202e}evil {question} in {site}".to_owned()],
        ..searching("docs", "Look up {question} in {site}", "site")
    };
    let world = vec![(tricky, Some(("site", &["learn.microsoft.com"][..])))];
    let told = told_in(
        world,
        &[],
        "Program p\n\nExplain learn.microsoft.com, into it\nReturn it\n",
    );
    assert!(!told[0].contains('\u{202e}'), "{told:?}");
}

#[test]
fn several_nodes_are_told_once_each() {
    let places: &[&str] = &["learn.microsoft.com"];
    let world = ["a", "b", "c", "d"]
        .map(|node| {
            let phrase = format!("Look{node} {{question}} in {{site}}");
            (searching(node, &phrase, "site"), Some(("site", places)))
        })
        .into();
    assert_eq!(
        told_in(
            world,
            &[],
            "Program p\n\nExplain learn.microsoft.com and learn.microsoft.com, into it\nReturn it\n"
        ),
        [
            "line 3: a model does this line, and it does not go to learn.microsoft.com. a goes there: write Looka <question> in learn.microsoft.com; b goes there: write Lookb <question> in learn.microsoft.com; c goes there: write Lookc <question> in learn.microsoft.com"
        ]
    );
}
