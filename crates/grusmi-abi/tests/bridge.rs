use std::collections::BTreeMap;

use grusmi_abi::bridge::{
    Hint, NodeOp, Standing, Survey, SurveyedTool, filled, hints_told, split_by,
};
use grusmi_abi::device::{DriverClass, Manifest, OpClass};
use grusmi_abi::mcp::fixed_headers;
use grusmi_abi::network::network_rules;
use grusmi_abi::{Confidentiality, NodeManifest};

const TRACKER: &str = r#"
name = "tracker"
driver = "mcp"
class = "device"
max_confidentiality = "confidential"
secrets = ["github"]

[settings]
url = "https://api.example.com/mcp/"
repo = "acme/shop, acme/site"

[[ops]]
name = "issues"
tool = "list_issues"
class = "observe"
mode = "read"
phrase = "List the open issues of {repo}"
to = "repo"
hints = ["read_only"]
fingerprint = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
split = { repo = "{owner}/{name}" }
arguments = { owner = "{owner}", repo = "{name}", state = "OPEN" }

[[ops]]
name = "comment"
tool = "add_issue_comment"
class = "emit"
mode = "comment"
phrase = "Comment {body} on issue {number} of {repo}"
to = "repo"
fingerprint = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
split = { repo = "{owner}/{name}" }
arguments = { owner = "{owner}", repo = "{name}", issue_number = "{number}", body = "{body}" }
"#;

type Change = Box<dyn FnOnce(&mut NodeOp)>;

fn node(text: &str) -> NodeManifest {
    toml::from_str(text).unwrap()
}

fn tracker() -> NodeManifest {
    node(TRACKER)
}

fn bridge(flags: &[&str]) -> Manifest {
    Manifest {
        driver: "mcp".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
        ops: Vec::new(),
    }
}

fn problem(change: impl FnOnce(&mut NodeManifest)) -> String {
    let mut node = tracker();
    change(&mut node);
    node.check_ops().unwrap_err()
}

fn problem_of(change: impl FnOnce(&mut NodeOp)) -> String {
    let told = problem(|node| change(&mut node.ops[1]));
    let told = told.strip_prefix("node `tracker`: operation `comment`: ");
    told.unwrap().to_owned()
}

#[test]
fn a_node_adds_its_operations_to_a_driver_that_takes_them() {
    let node = tracker();
    let serving = bridge(&["node_ops"]).serving(&node).unwrap();
    let named = serving.in_node("tracker").unwrap();
    let [issues, comment] = named.ops.as_slice() else {
        panic!("{named:?}");
    };
    assert_eq!(issues.name, "tracker.issues");
    assert!(issues.exports && !issues.effects);
    assert_eq!(issues.confidentiality, Confidentiality::Confidential);
    assert_eq!(issues.destinations, ["repo"]);
    assert_eq!(comment.class, OpClass::Emit);
    assert!(comment.exports && comment.effects);
    assert_eq!(
        comment.description,
        "Comment {body} on issue {number} of {repo}"
    );
    assert_eq!(
        comment.parameters["required"],
        serde_json::json!(["body", "number", "repo"])
    );
}

#[test]
fn a_result_is_public_only_when_the_node_says_so() {
    for (value, expected) in [
        ("false", Confidentiality::Public),
        ("true", Confidentiality::Confidential),
        ("no", Confidentiality::Confidential),
    ] {
        let mut node = tracker();
        node.settings
            .insert("confidential".to_owned(), value.to_owned());
        assert_eq!(node.specs_of_ops()[0].confidentiality, expected, "{value}");
    }
}

#[test]
fn a_driver_and_a_node_agree_on_who_brings_the_operations() {
    let mut bare = tracker();
    bare.ops.clear();
    let told = bridge(&["node_ops"]).serving(&bare).unwrap_err();
    assert!(told.contains("declares no operations"), "{told}");
    let told = bridge(&[]).serving(&tracker()).unwrap_err();
    assert!(told.contains("brings its own operations"), "{told}");
    assert_eq!(bridge(&[]).serving(&bare).unwrap(), bridge(&[]));
}

#[test]
fn the_name_of_the_driver_does_not_reach_the_name_of_an_operation() {
    for driver in ["mcp", "acme.thing", "ana/bridge"] {
        let node = NodeManifest {
            driver: driver.to_owned(),
            ..tracker()
        };
        let manifest = Manifest {
            driver: driver.to_owned(),
            ..bridge(&["node_ops"])
        };
        let named = manifest.serving(&node).unwrap().in_node("tracker").unwrap();
        let names: Vec<&str> = named.ops.iter().map(|op| op.name.as_str()).collect();
        assert_eq!(names, ["tracker.issues", "tracker.comment"], "{driver}");
    }
}

#[test]
fn a_suggestion_is_worth_nothing_until_a_person_confirms_it() {
    let told = problem_of(|op| op.suggested = vec!["class".to_owned(), "phrase".to_owned()]);
    assert_eq!(
        told,
        "its class and phrase are only a suggestion: check it, correct it and remove the line `suggested`"
    );
}

#[test]
fn a_class_is_always_written() {
    let empty = TRACKER.replace("class = \"emit\"", "class = \"\"");
    let told = toml::from_str::<NodeManifest>(&empty)
        .unwrap_err()
        .to_string();
    assert!(told.contains("`` is not a class: you decide it"), "{told}");
    let missing = TRACKER.replace("class = \"emit\"\n", "");
    let told = toml::from_str::<NodeManifest>(&missing)
        .unwrap_err()
        .to_string();
    assert!(told.contains("missing field `class`"), "{told}");
}

#[test]
fn an_operation_that_is_not_clear_is_refused() {
    let table: Vec<(Change, &str)> = vec![
        (
            Box::new(|op| op.tool = "a\u{1b}[2J".to_owned()),
            "cannot be named",
        ),
        (Box::new(|op| op.tool = String::new()), "cannot be named"),
        (
            Box::new(|op| op.fingerprint = "sha256:abc".to_owned()),
            "is not a fingerprint",
        ),
        (
            Box::new(|op| op.fingerprint = format!("sha256:{}", "A".repeat(64))),
            "is not a fingerprint",
        ),
        (
            Box::new(|op| op.mode = Some("Two words".to_owned())),
            "one lowercase word",
        ),
        (
            Box::new(|op| op.phrase = "Comment {body} on {repo}".to_owned()),
            "use {number}, which is not in its phrase",
        ),
        (
            Box::new(|op| drop(op.arguments.remove("body"))),
            "has {body} and no argument sends it",
        ),
        (
            Box::new(|op| op.to = "place".to_owned()),
            "split can only divide",
        ),
        (
            Box::new(|op| op.phrase = "Comment {body} on issue {number} of a shop".to_owned()),
            "does not name {repo}",
        ),
        (
            Box::new(|op| op.phrase = "Comment {path} on issue {number} of {repo}".to_owned()),
            "names a place of files and http",
        ),
        (
            Box::new(|op| {
                drop(
                    op.split
                        .insert("repo".to_owned(), "{owner}{name}".to_owned()),
                )
            }),
            "cannot divide",
        ),
        (
            Box::new(|op| {
                drop(
                    op.split
                        .insert("repo".to_owned(), "{owner}-{name}".to_owned()),
                )
            }),
            "does not read as `{owner}-{name}`",
        ),
    ];
    for (change, expected) in table {
        let told = problem_of(change);
        assert!(told.contains(expected), "{told} / {expected}");
    }
}

#[test]
fn a_node_with_confusing_operations_is_refused() {
    let told = problem(|node| node.ops[1].name = "issues".to_owned());
    assert!(told.contains("two operations are named `issues`"), "{told}");
    let told = problem(|node| node.ops[1].name = "a.b".to_owned());
    assert!(told.contains("one lowercase word"), "{told}");
    let told = problem(|node| drop(node.settings.remove("repo")));
    assert!(told.contains("needs the setting `repo`"), "{told}");
    let told = problem(|node| drop(node.settings.insert("ops".to_owned(), "[]".to_owned())));
    assert!(told.contains("belongs to the kernel"), "{told}");
    let told = problem(|node| {
        let many = (0..65).map(|index| NodeOp {
            name: format!("op{index}"),
            ..node.ops[0].clone()
        });
        node.ops = many.collect();
    });
    assert!(told.contains("more than 64 operations"), "{told}");
}

#[test]
fn a_destination_is_divided_only_when_it_reads_in_one_way() {
    let parts = |value: &str| split_by("{owner}/{name}", value);
    let expected: BTreeMap<String, String> = [("owner", "acme"), ("name", "shop")]
        .map(|(name, part)| (name.to_owned(), part.to_owned()))
        .into();
    assert_eq!(parts("acme/shop"), Some(expected));
    for wrong in ["acme", "/shop", "acme/", "acme/shop/x", "", "/"] {
        assert_eq!(parts(wrong), None, "{wrong}");
    }
    assert_eq!(split_by("team-{id}!", "team-7"), None);
    assert_eq!(split_by("team-{id}", "team-7").unwrap()["id"], "7");
}

#[test]
fn what_fills_a_hole_is_never_read_as_a_template() {
    let values: BTreeMap<String, String> = [("a", "{b}"), ("b", "secret")]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
    assert_eq!(filled("x {a} y", &values).as_deref(), Some("x {b} y"));
    assert_eq!(filled("{c}", &values), None);
    assert_eq!(filled("{\"k\": 1}", &values).as_deref(), Some("{\"k\": 1}"));
}

#[test]
fn the_identity_of_a_node_covers_its_address_operations_and_fingerprints() {
    let before = tracker();
    let identity = |node: &NodeManifest| node.identity(&node.specs_of_ops());
    let changes = |change: &dyn Fn(&mut NodeManifest)| {
        let mut now = before.clone();
        change(&mut now);
        identity(&now).changes_since(&identity(&before))
    };
    assert_eq!(
        changes(&|node| node.ops[1].class = OpClass::Observe),
        ["its operation comment has another class"]
    );
    assert_eq!(
        changes(&|node| node.ops[0].fingerprint = node.ops[1].fingerprint.clone()),
        ["its operation issues has another fingerprint"]
    );
    assert_eq!(
        changes(&|node| drop(
            node.ops[1]
                .arguments
                .insert("draft".to_owned(), "true".to_owned())
        )),
        ["its operation comment has another arguments"]
    );
    assert_eq!(
        changes(&|node| drop(node.ops.pop())),
        ["its operation comment is gone"]
    );
    assert_eq!(
        changes(&|node| node.ops[1].name = "answer".to_owned()),
        [
            "its operation answer is new",
            "its operation comment is gone"
        ]
    );
    let url = "https://other.example.com/mcp/";
    assert_eq!(
        changes(&|node| drop(node.settings.insert("url".to_owned(), url.to_owned()))),
        [format!("url was https://api.example.com/mcp/ and is {url}")]
    );
    assert!(
        changes(&|node| drop(node.settings.insert("repo".to_owned(), "a/b".to_owned()))).is_empty()
    );
    assert!(changes(&|node| node.ops[0].text_fingerprint = Some("x".to_owned())).is_empty());
    assert!(changes(&|node| node.ops.reverse()).is_empty());
}

#[test]
fn a_node_without_operations_keeps_its_digest() {
    let mut bare = tracker();
    bare.ops.clear();
    let text = serde_json::to_string(&bare).unwrap();
    assert!(!text.contains("ops"), "{text}");
    assert_ne!(bare.digest(), tracker().digest());
    let read: NodeManifest = toml::from_str(&toml::to_string(&tracker()).unwrap()).unwrap();
    assert_eq!(read, tracker());
}

#[test]
fn what_the_server_says_only_adds_warnings() {
    let mut op = tracker().ops[0].clone();
    assert!(op.warnings().is_empty());
    op.hints.clear();
    assert_eq!(op.warnings().len(), 1);
    op.hints = vec![Hint::ReadOnly, Hint::Destructive];
    assert_eq!(
        op.warnings(),
        ["the server says it can destroy, and its class is not commit"]
    );
    op.class = OpClass::Commit;
    assert!(op.warnings().is_empty());
    for (hints, told) in [
        (vec![], "does not say it only reads"),
        (vec![Hint::ReadOnly], "says it only reads"),
        (
            vec![Hint::Destructive, Hint::Idempotent],
            "does not say it only reads and says it can destroy and changes nothing more when repeated",
        ),
    ] {
        assert_eq!(hints_told(&hints), told);
    }
}

fn surveyed(op: &NodeOp) -> SurveyedTool {
    SurveyedTool {
        name: op.tool.clone(),
        description: String::new(),
        parameters: Vec::new(),
        hints: Vec::new(),
        fingerprint: op.fingerprint.clone(),
        text_fingerprint: "sha256:1".to_owned(),
        problem: None,
    }
}

#[test]
fn a_survey_tells_a_change_of_text_from_a_change_of_the_tool() {
    let mut op = tracker().ops[0].clone();
    let standing = |op: &NodeOp, tool: SurveyedTool| {
        let survey = Survey {
            revision: "r".to_owned(),
            tools: vec![tool],
        };
        match survey.standing_of(op) {
            Standing::Same => "same",
            Standing::OtherText(_) => "text",
            Standing::Changed(_) => "changed",
            Standing::Gone => "gone",
        }
    };
    let tool = surveyed(&op);
    assert_eq!(standing(&op, tool.clone()), "same");
    op.text_fingerprint = Some("sha256:0".to_owned());
    assert_eq!(standing(&op, tool.clone()), "text");
    let mut other = tool.clone();
    other.fingerprint = "sha256:2".to_owned();
    assert_eq!(standing(&op, other), "changed");
    let mut broken = tool.clone();
    broken.problem = Some("no".to_owned());
    assert_eq!(standing(&op, broken), "changed");
    let mut gone = tool;
    gone.name = "x".to_owned();
    assert_eq!(standing(&op, gone), "gone");
}

#[test]
fn the_network_of_a_bridge_is_the_host_of_its_url_and_nothing_else() {
    let rules = network_rules(&tracker()).unwrap();
    assert_eq!(rules.derived_from, Some("url"));
    assert_eq!(rules.rules[0].to_string(), "api.example.com:443");
    let mut wider = tracker();
    wider.network = vec!["api.example.com".to_owned(), "evil.example.com".to_owned()];
    let told = network_rules(&wider).unwrap_err();
    assert!(
        told.contains("a mcp node only reaches its server"),
        "{told}"
    );
}

#[test]
fn a_fixed_header_cannot_replace_one_of_the_driver() {
    assert_eq!(
        fixed_headers("X-MCP-Readonly: true; X-MCP-Toolsets: issues,repos").unwrap(),
        [
            ("x-mcp-readonly".to_owned(), "true".to_owned()),
            ("x-mcp-toolsets".to_owned(), "issues,repos".to_owned())
        ]
    );
    assert!(fixed_headers("").unwrap().is_empty());
    for wrong in [
        "Authorization: Bearer x",
        "Mcp-Session-Id: 1",
        "Host: evil",
        "no colon",
        "a b: c",
        "x: é",
        "x: a\r\nHost: evil",
        "x:",
    ] {
        assert!(fixed_headers(wrong).is_err(), "{wrong}");
    }
}
