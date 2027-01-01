mod support;

use std::collections::BTreeMap;

use grusmi_abi::destinations::Listed;
use grusmi_abi::device::OpSpec;
use grusmi_abi::{Executable, Step};
use grusmi_lang::{CompileError, Phrases, compile};
use support::{fetching, observing, op, sending, with_mode};

const LEARN: &str = "learn.microsoft.com";
const MANUALS: &str = "manuals.example";

fn searching(node: &str) -> OpSpec {
    OpSpec {
        exports: true,
        destinations: vec!["site".to_owned()],
        ..observing(with_mode(
            "search",
            op(
                &format!("{node}.search"),
                "Look up {question} in {site}",
                &["question", "site"],
            ),
        ))
    }
}

fn named(name: &str, spec: OpSpec) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        ..spec
    }
}

struct World {
    ops: Vec<OpSpec>,
    places: BTreeMap<String, Listed>,
    parts: BTreeMap<String, String>,
}

impl World {
    fn new(nodes: &[(OpSpec, &str, Option<&[&str]>)]) -> World {
        let listed = |(spec, parameter, places): &(OpSpec, &str, Option<&[&str]>)| {
            let places = places.as_ref()?.iter().map(ToString::to_string).collect();
            Some((
                spec.name.clone(),
                Listed::from([((*parameter).to_owned(), places)]),
            ))
        };
        World {
            ops: nodes.iter().map(|(spec, _, _)| spec.clone()).collect(),
            places: nodes.iter().filter_map(listed).collect(),
            parts: BTreeMap::new(),
        }
    }

    fn with_part(mut self, name: &str, text: &str) -> World {
        self.parts.insert(name.to_owned(), text.to_owned());
        self
    }

    fn compile(&self, source: &str) -> Result<Executable, CompileError> {
        let phrases = Phrases::new(&self.ops)
            .unwrap()
            .reaching(|op| self.places.get(op).cloned())
            .with_parts(self.parts.clone());
        compile(source, &phrases)
    }

    fn line(&self, line: &str) -> Result<Executable, CompileError> {
        self.compile(&format!("Program p\n\n{line}, into pages\nReturn pages\n"))
    }

    fn goes_through(&self, line: &str) -> String {
        let executable = self
            .line(line)
            .unwrap_or_else(|error| panic!("{line}: {error}"));
        match &executable.body[0] {
            Step::Act { op, text, .. } => {
                assert_eq!(text, line);
                op.clone()
            }
            other => panic!("{line}: {other:?}"),
        }
    }

    fn told(&self, line: &str) -> String {
        self.line(line).unwrap_err().message
    }
}

fn two_sites() -> World {
    World::new(&[
        (searching("docs"), "site", Some(&[LEARN])),
        (searching("manuals"), "site", Some(&[MANUALS])),
    ])
}

#[test]
fn the_place_that_a_line_writes_chooses_its_node() {
    let world = two_sites();
    for (site, op) in [(LEARN, "docs.search"), (MANUALS, "manuals.search")] {
        assert_eq!(
            world.goes_through(&format!("Look up \"timers\" in {site}")),
            op
        );
    }
}

#[test]
fn a_named_node_still_rules() {
    let both = World::new(&[
        (searching("docs"), "site", Some(&[LEARN])),
        (searching("manuals"), "site", Some(&[MANUALS, LEARN])),
    ]);
    assert_eq!(
        both.goes_through("Look up \"timers\" in learn.microsoft.com, using manuals"),
        "manuals.search"
    );
    assert_eq!(
        both.told("Look up \"timers\" in learn.microsoft.com"),
        "docs and manuals offer this action: choose one with , using docs or , using manuals"
    );
    assert_eq!(
        two_sites().told("Look up \"timers\" in manuals.example, using docs"),
        "docs does not go to manuals.example, only to learn.microsoft.com: write that place, or its operator can add manuals.example to its setting `site`; manuals goes there: take out , using docs"
    );
}

#[test]
fn a_node_that_does_not_say_where_it_goes_stays_possible() {
    let world = World::new(&[
        (searching("docs"), "site", Some(&[LEARN])),
        (searching("manuals"), "site", Some(&[MANUALS])),
        (searching("wiki"), "site", None),
    ]);
    assert_eq!(
        world.told("Look up \"timers\" in learn.microsoft.com"),
        "docs and wiki offer this action: choose one with , using docs or , using wiki"
    );
    assert_eq!(
        world.goes_through("Look up \"timers\" in other.example"),
        "wiki.search"
    );
}

#[test]
fn a_place_that_a_variable_completes_chooses_nobody() {
    let source = "Program p\nInput team: one of docs or manuals\n\nLook up \"timers\" in acme/{team}, into pages\nReturn pages\n";
    let world = World::new(&[
        (searching("docs"), "site", Some(&["acme/docs"])),
        (searching("manuals"), "site", Some(&["acme/manuals"])),
    ]);
    assert_eq!(
        world.compile(source).unwrap_err().message,
        "docs and manuals offer this action: choose one with , using docs or , using manuals"
    );
    let chosen = source.replace("{team}, into", "{team}, using docs, into");
    world.compile(&chosen).unwrap();
}

#[test]
fn when_no_node_goes_there_the_error_says_where_each_one_goes() {
    assert_eq!(
        two_sites().told("Look up \"timers\" in mcp.notion.com"),
        "none of these nodes goes to mcp.notion.com: docs goes to learn.microsoft.com; manuals goes to manuals.example. Write one of those places, or an operator can add mcp.notion.com to the setting `site` of one of them"
    );
    let alone = |places: &[&str]| World::new(&[(searching("docs"), "site", Some(places))]);
    assert_eq!(
        alone(&[LEARN]).told("Look up \"timers\" in mcp.notion.com"),
        "docs does not go to mcp.notion.com, only to learn.microsoft.com: write that place, or its operator can add mcp.notion.com to its setting `site`"
    );
    assert_eq!(
        alone(&["a.example", "b.example"]).told("Look up \"timers\" in mcp.notion.com"),
        "docs does not go to mcp.notion.com, only to a.example and b.example: write one of those places, or its operator can add mcp.notion.com to its setting `site`"
    );
    let many: Vec<String> = (1..=9).map(|number| format!("{number}.example")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert!(
        alone(&many)
            .told("Look up \"timers\" in mcp.notion.com")
            .contains(
                "only to 1.example, 2.example, 3.example, 4.example, 5.example and 4 more: write"
            )
    );
}

#[test]
fn a_node_that_sends_and_lists_nobody_sends_to_nobody() {
    let notify = |line: &str, lists: [Option<&[&str]>; 2]| {
        let [home, work] = lists;
        let world = World::new(&[
            (named("home.send", sending()), "to", home),
            (named("work.send", sending()), "to", work),
        ]);
        world.compile(&format!("Program p\n\n{line}\nReturn \"x\"\n"))
    };
    let line = "Send \"hi\" to Ana@Example.com";
    let error = notify(line, [Some(&[]), Some(&["team@example.com"])]).unwrap_err();
    assert_eq!(
        error.message,
        "none of these nodes goes to Ana@example.com: home goes nowhere yet; work goes to team@example.com. Write one of those places, or an operator can add Ana@example.com to the setting `to` of one of them"
    );
    let chosen = notify(line, [Some(&[]), Some(&["Ana@example.com"])]).unwrap();
    assert_eq!(chosen.can_text(), ["work.send"]);
    let alone = World::new(&[(sending(), "to", Some(&[]))]);
    assert_eq!(
        alone
            .compile(&format!("Program p\n\n{line}\nReturn \"x\"\n"))
            .unwrap_err()
            .message,
        "mail goes nowhere yet, so it does not go to Ana@example.com: its operator can add Ana@example.com to its setting `to`"
    );
}

#[test]
fn the_host_of_a_url_chooses_its_node() {
    let world = World::new(&[
        (
            named("metrics.get", fetching()),
            "url",
            Some(&["metrics.example.com", "10.0.0.7:8080"]),
        ),
        (
            named("web.get", fetching()),
            "url",
            Some(&["www.example.com"]),
        ),
    ]);
    for (url, op) in [
        ("https://metrics.example.com/daily", "metrics.get"),
        ("HTTP://Metrics.Example.com/daily?day=1", "metrics.get"),
        ("http://10.0.0.7:8080/", "metrics.get"),
        ("https://www.example.com:443", "web.get"),
    ] {
        assert_eq!(world.goes_through(&format!("Fetch {url}")), op, "{url}");
    }
    for (url, host) in [
        ("https://www.example.com:8443/a", "www.example.com:8443"),
        ("http://10.0.0.7/", "10.0.0.7"),
        ("https://other.example/a/b", "other.example"),
    ] {
        assert_eq!(
            world.told(&format!("Fetch {url}")),
            format!(
                "none of these nodes goes to {host}: metrics goes to metrics.example.com and 10.0.0.7:8080; web goes to www.example.com. Write one of those places, or an operator can add {host} to the setting `hosts` of one of them"
            )
        );
    }
    let source = "Program p\nInput day: an integer from 1 to 31\n\nFetch https://metrics.example.com/{day}, into data\nReturn data\n";
    assert_eq!(
        world.compile(source).unwrap().can_text(),
        ["metrics.get on metrics.example.com"]
    );
}

const PART: &str = "To look for {what}\nInput what: what to find\n\nLook up {what} in learn.microsoft.com, into pages\nReturn pages\n";

fn using_the_part(allow: &str) -> String {
    format!(
        "Program p\nInput what (public): what to find\n{allow}\nLook for {{what}}, using ana/look, into pages\nReturn pages\n"
    )
}

#[test]
fn a_part_by_others_still_asks_for_its_permission() {
    let world = two_sites().with_part("ana/look", PART);
    let told = world.compile(&using_the_part("")).unwrap_err().to_string();
    let allow = told.lines().last().unwrap();
    assert!(allow.starts_with("Allow ana/look to docs.search"), "{told}");
    assert!(!told.contains("manuals"), "{told}");
    let allowed = world.compile(&using_the_part(&format!("{allow}\n")));
    assert_eq!(allowed.unwrap().can_text(), ["docs.search"]);
    let other = allow.replace("docs.search", "manuals.search");
    let refused = world.compile(&using_the_part(&format!("{other}\n")));
    assert!(
        refused.unwrap_err().to_string().contains(allow),
        "only the node that goes there counts"
    );
}

#[test]
fn the_lines_to_allow_name_only_the_possible_nodes() {
    let world = World::new(&[
        (searching("docs"), "site", Some(&[LEARN])),
        (searching("manuals"), "site", Some(&[MANUALS])),
        (searching("wiki"), "site", Some(&[LEARN])),
    ])
    .with_part("ana/look", PART);
    let told = world.compile(&using_the_part("")).unwrap_err().to_string();
    assert!(told.contains("docs and wiki offer this action"), "{told}");
    assert!(told.contains("Allow ana/look to wiki.search"), "{told}");
    assert!(!told.contains("manuals"), "{told}");
}

#[test]
fn an_agent_names_its_node_as_always() {
    let source = "Program p\n\nAgent using docs to search to other.example, up to 3 actions, into pages:\n  Find the timers\nReturn pages\n";
    let sends = |node: &str| OpSpec {
        class: grusmi_abi::device::OpClass::Emit,
        ..searching(node)
    };
    let world = World::new(&[(sends("docs"), "site", Some(&[LEARN]))]);
    let told = world.compile(source).map_or_else(
        |error| error.message,
        |executable| executable.can_text().join(", "),
    );
    let plain = World::new(&[(sends("docs"), "site", None)]);
    let before = plain.compile(source).map_or_else(
        |error| error.message,
        |executable| executable.can_text().join(", "),
    );
    assert_eq!(told, before);
}
