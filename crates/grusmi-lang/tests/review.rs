mod support;

use grusmi_abi::device::OpSpec;
use grusmi_abi::exe::{Capability, Limits};
use grusmi_abi::flows::{Sink, Source};
use grusmi_abi::gained::{Fact, Grant, Leaving, gained as told_as_gained, granted};
use grusmi_abi::operations::Offer;
use grusmi_abi::review::{AgentTerms, ModelStep, Resource, Review, review};
use grusmi_abi::{Executable, NodeIdentity, Step};
use grusmi_lang::{Phrases, compile};
use support::{game, wide_world, world};

const BRIEF: &str = "Program brief\nInput file (public): x, as a file name\nShare reports/ with team@example.com\n\nRead reports/{file}, using fs, into report\nSummarize {report}, into summary\nSend {summary} to team@example.com\nSend {summary} to team@example.com\nTell the operator {summary}\nReturn summary\n";

fn known<'o>(ops: &'o [OpSpec]) -> impl Fn(&str) -> Option<&'o OpSpec> {
    |name| ops.iter().find(|op| op.name == name)
}

fn everything() -> Vec<OpSpec> {
    world().into_iter().chain(game()).collect()
}

fn program(source: &str) -> Executable {
    compile(source, &Phrases::new(&everything()).unwrap())
        .unwrap_or_else(|error| panic!("{source}\n{error}"))
}

fn of(executable: &Executable) -> Review {
    review(executable, &known(&everything()))
}

fn does(review: &Review) -> Vec<String> {
    let deeds = review.actions.iter();
    deeds
        .map(|action| format!("{} {:?}", action.label(), action.lines))
        .collect()
}

fn leaves(review: &Review) -> Vec<String> {
    let flows = review.flows.iter();
    flows
        .map(|flow| format!("{} {:?}", flow.label(), flow.lines))
        .collect()
}

fn thinks(review: &Review) -> Vec<String> {
    let models = review.models.iter();
    models
        .map(|model| format!("{} {}", model.line, model.label()))
        .collect()
}

fn with_tools(source: &str, line: u32, list: &str) -> Executable {
    let mut executable = program(source);
    let tools: Vec<Capability> = list.split(", ").map(|tool| tool.parse().unwrap()).collect();
    for step in &mut executable.body {
        if let Step::Instruct { line: at, can, .. } = step
            && *at == line
        {
            can.clone_from(&tools);
        }
    }
    executable.can.extend(tools);
    executable
}

#[test]
fn what_a_program_does_is_told_by_class_with_its_lines() {
    assert_eq!(
        does(&of(&program(BRIEF))),
        [
            "observe fs.read in reports/ [5]",
            "emit mail.send to team@example.com [7, 8]",
            "kernel sys_tell [9]",
        ]
    );
}

#[test]
fn each_destination_is_told_apart() {
    let source = "Program p\nInput urgent (public): x, as yes or no\n\nSave \"x\" to out/a.txt, using fs\nIf urgent is yes:\n  Send \"now\" to a@example.com\nOtherwise:\n  Send \"later\" to b@example.com\nIn parallel:\n  Fetch https://a.com/x\n  Send \"end\" to a@example.com\nReturn \"done\"\n";
    assert_eq!(
        does(&of(&program(source))),
        [
            "observe http.get on a.com [10]",
            "change fs.write in out/a.txt [4]",
            "emit mail.send to a@example.com [6, 11]",
            "emit mail.send to b@example.com [8]",
        ]
    );
}

#[test]
fn a_shared_secret_comes_first_and_names_its_share() {
    let review = of(&program(BRIEF));
    assert_eq!(
        leaves(&review),
        [
            "CONFIDENTIAL reports/ to team@example.com, untrusted (Share reports/ with team@example.com) [7, 8]",
            "public file to team@example.com, untrusted [7, 8]",
            "public model to team@example.com, untrusted [7, 8]",
        ]
    );
    assert!(review.flows.iter().all(|flow| flow.untrusted));
    assert_eq!(review.untrusted_destinations(), ["team@example.com"]);
}

#[test]
fn a_place_or_an_address_of_two_nodes_is_told_with_its_node() {
    let ops = wide_world();
    let told = |source: &str| {
        let executable = compile(source, &Phrases::new(&ops).unwrap()).unwrap();
        review(&executable, &known(&ops))
    };
    let source = "Program p\nShare reports/ in vault with team in social\nShare a.txt with team in mail\n\nRead reports/a.txt, using fs, into one\nRead reports/a.txt, using vault, into two\nRead a.txt, using fs, into three\nPost {two} to team\nSend {three} to team\nReturn one\n";
    let review = told(source);
    assert_eq!(
        leaves(&review),
        [
            "CONFIDENTIAL a.txt to team in mail, untrusted (Share a.txt with team in mail) [9]",
            "CONFIDENTIAL reports/a.txt in vault to team in social, untrusted (Share reports/ in vault with team in social) [8]",
        ]
    );
    assert_eq!(
        leaves(&told(
            "Program p\nShare reports/ with team\n\nRead reports/a.txt, using vault, into two\nPost {two} to team\nReturn two\n"
        )),
        ["CONFIDENTIAL reports/a.txt to team, untrusted (Share reports/ with team) [5]"]
    );
}

#[test]
fn a_share_that_no_flow_uses_is_told_too() {
    let mut executable = program(BRIEF);
    executable.shares[0].source = "other/".to_owned();
    let review = of(&executable);
    assert_eq!(
        leaves(&review)[0],
        "CONFIDENTIAL reports/ to team@example.com, untrusted [7, 8]"
    );
    assert_eq!(review.unused_shares, ["Share other/ with team@example.com"]);
}

#[test]
fn trusted_data_gives_no_warning() {
    let source = "Program p\nInput city (public): x, as one of lima or quito\n\nFetch https://a.com/{city}, into page\nReturn page\n";
    let review = of(&program(source));
    assert_eq!(leaves(&review), ["public city to a.com [4]"]);
    assert!(review.untrusted_destinations().is_empty());
}

#[test]
fn what_never_leaves_is_empty() {
    let source = "Program p\n\nThink, into thought\nReturn thought\n";
    let review = of(&program(source));
    assert!(review.actions.is_empty() && review.flows.is_empty());
    assert_eq!(thinks(&review), ["3 only thinks"]);
}

#[test]
fn a_model_with_tools_is_told_with_them_and_when_it_can_send() {
    let source = "Program p\n\nLook around, into seen\nDecide whether {seen} is bad: yes or no, into bad\nReturn bad\n";
    let looking = with_tools(source, 3, "fs.read in docs/");
    assert_eq!(
        thinks(&of(&looking)),
        ["3 uses fs.read in docs/", "4 only thinks"]
    );
    let sending = with_tools(source, 3, "fs.read in docs/, mail.send");
    let review = of(&sending);
    assert_eq!(
        thinks(&review),
        [
            "3 uses fs.read in docs/, mail.send and can send data out",
            "4 only thinks"
        ]
    );
    assert_eq!(
        does(&review),
        [
            "observe fs.read in docs/ [3]",
            "emit mail.send to any destination [3]",
        ]
    );
}

#[test]
fn an_operation_that_no_node_offers_is_told_as_unknown() {
    let review = review(&program(BRIEF), &|_| None);
    assert_eq!(
        does(&review),
        [
            "unknown fs.read in reports/ [5]",
            "unknown mail.send to any destination [7, 8]",
            "kernel sys_tell [9]",
        ]
    );
    assert_eq!(
        leaves(&review)[0],
        "CONFIDENTIAL reports/ to any destination of mail.send, untrusted [7, 8]"
    );
    assert_eq!(review.unoffered(), ["fs.read", "mail.send"]);
}

#[test]
fn only_what_changed_is_a_difference() {
    let before = of(&program(BRIEF));
    let moved = BRIEF.replace("\n\nRead", "\n\n\nRead");
    assert_eq!(
        of(&program(&moved)).changes_since(&before),
        Vec::<String>::new()
    );

    let narrower = BRIEF
        .replace("Read reports/{file}", "Read reports/a.txt")
        .replace("Input file (public): x, as a file name\n", "");
    let shared_in_part = narrower.replace("Share reports/ with", "Share reports/a.txt with");
    let (whole, part) = (of(&program(&narrower)), of(&program(&shared_in_part)));
    assert_eq!(
        part.changes_since(&whole),
        [
            "+ leaves: CONFIDENTIAL reports/a.txt to team@example.com, untrusted (Share reports/a.txt with team@example.com)",
            "- leaves: CONFIDENTIAL reports/a.txt to team@example.com, untrusted (Share reports/ with team@example.com)",
        ]
    );

    let bolder = with_tools(BRIEF, 6, "http.get on a.com");
    let changes = of(&bolder).changes_since(&before);
    assert!(
        changes.contains(&"+ does: observe http.get on a.com".to_owned()),
        "{changes:?}"
    );
    assert!(
        changes.contains(&"+ models: uses http.get on a.com and can send data out".to_owned()),
        "{changes:?}"
    );
    assert!(
        changes.contains(&"- models: only thinks".to_owned()),
        "{changes:?}"
    );
}

#[test]
fn a_node_that_turned_confidential_changes_the_review_of_the_same_program() {
    let source = "Program p\n\nRead docs/a.txt, using site, into text\nSend {text} to team@example.com\nReturn \"done\"\n";
    let executable = program(source);
    let mut ops = world();
    for op in &mut ops {
        if op.name == "site.read" {
            op.confidentiality = grusmi_abi::Confidentiality::Confidential;
        }
    }
    let told = leaves(&review(&executable, &known(&ops)));
    assert_eq!(
        told,
        ["CONFIDENTIAL docs/a.txt to team@example.com, untrusted [4]"]
    );
}

#[test]
fn text_that_becomes_untrusted_on_its_way_out_is_a_difference() {
    let closed = "Program digest\nInput topic (public): what to tell, as one of news, sports\n\nWrite about {topic}, into summary\nSend {summary} to team@example.com\n";
    let open = closed.replace(", as one of news, sports", "");
    let (before, after) = (of(&program(closed)), of(&program(&open)));
    assert!(before.untrusted_destinations().is_empty());
    assert_eq!(after.untrusted_destinations(), ["team@example.com"]);
    let warning = "leaves: what goes to team@example.com is mixed with untrusted text";
    assert!(
        after
            .changes_since(&before)
            .contains(&format!("+ {warning}")),
        "{:?}",
        after.changes_since(&before)
    );
    assert!(
        before
            .changes_since(&after)
            .contains(&format!("- {warning}")),
        "{:?}",
        before.changes_since(&after)
    );
}

#[test]
fn a_share_that_stops_being_used_is_a_difference() {
    let used = of(&program(BRIEF));
    let mut executable = program(BRIEF);
    executable.body.retain(
        |step| !matches!(step, Step::Act { op, .. } if op == "fs.read" || op == "mail.send"),
    );
    let unused = of(&executable);
    assert_eq!(
        unused.unused_shares,
        ["Share reports/ with team@example.com"]
    );
    let told = "+ leaves: Share reports/ with team@example.com, which nothing uses";
    let changes = unused.changes_since(&used);
    assert!(changes.contains(&told.to_owned()), "{changes:?}");
}

#[test]
fn a_permission_that_no_line_uses_is_told_without_lines() {
    let mut executable = program(BRIEF);
    executable.can.push("http.get on a.com".parse().unwrap());
    let told = does(&of(&executable));
    assert!(
        told.contains(&"observe http.get on a.com []".to_owned()),
        "{told:?}"
    );
}

#[test]
fn only_a_secret_makes_a_confidential_destination() {
    let public = "Program digest\nInput topic (public): what to tell\n\nWrite about {topic}, into summary\nSend {summary} to team@example.com\n";
    let review_of_public = of(&program(public));
    assert_eq!(
        review_of_public.untrusted_destinations(),
        ["team@example.com"]
    );
    assert!(review_of_public.confidential_destinations().is_empty());
    assert_eq!(
        of(&program(BRIEF)).confidential_destinations(),
        ["team@example.com"]
    );
}

const ONCE: &str = "Program titles\nInput files (public): a list of file names\n\nRead docs/a.txt, using site, into text\nName {text}, into title\nSave {title} to out/a.txt, using site\nThink of {files}\nReturn title\n";
const EACH: &str = "Program titles\nInput files (public): a list of file names\n\nFor each file in {files}:\n  Read docs/a.txt, using site, into text\n  Name {text} and {file}, into title\n  Save {title} to out/a.txt, using site\nReturn \"done\"\n";

fn changes(now: &str, before: &str) -> Vec<String> {
    of(&program(now)).changes_since(&of(&program(before)))
}

#[test]
fn an_input_that_becomes_public_is_a_difference() {
    let closed = "Program summary\nInput salary: monthly salary\n\nSummarize {salary}, into out\nSave {out} to briefs/a.txt, using site\nReturn out\n";
    let open = closed.replace("salary:", "salary (public):");
    assert_eq!(
        changes(&open, closed),
        ["+ reads: the input salary, which is public"]
    );
    assert_eq!(
        changes(closed, &open),
        ["- reads: the input salary, which is public"]
    );
}

#[test]
fn a_secret_that_joins_untrusted_text_is_a_difference_even_if_the_place_already_had_it() {
    let before = "Program p\nInput news (public): x\nShare kind with team@example.com\nInput kind: x, as one of a or b\n\nSend {news} to team@example.com\nSend {kind} to team@example.com\nReturn kind\n";
    let after = before.replace("as one of a or b", "as text");
    assert_eq!(
        changes(&after, before),
        [
            "+ leaves: CONFIDENTIAL kind to team@example.com, untrusted (Share kind with team@example.com)",
            "- leaves: CONFIDENTIAL kind to team@example.com (Share kind with team@example.com)",
        ]
    );
}

#[test]
fn another_step_with_the_same_tools_is_a_difference() {
    let one = "Program p\n\nLook, into a\nReturn a\n";
    let two = "Program p\n\nLook, into a\nLook at {a}, into b\nReturn b\n";
    let used = |source: &str| of(&program(source).with_tools(vec!["game.look".parse().unwrap()]));
    let told = "models: uses game.look";
    assert_eq!(used(two).changes_since(&used(one)), [format!("+ {told}")]);
    assert_eq!(used(one).changes_since(&used(two)), [format!("- {told}")]);
}

fn repetition(now: &str, before: &str) -> Vec<String> {
    let mut found = changes(now, before);
    found.retain(|change| change.contains("repeats"));
    found
}

#[test]
fn a_review_tells_which_lines_repeat_and_what_they_do() {
    assert!(of(&program(ONCE)).repeats.is_empty());
    let review = of(&program(EACH));
    let told: Vec<String> = review
        .repeats
        .iter()
        .map(|repeated| format!("{} {}", repeated.line, repeated.what))
        .collect();
    assert_eq!(
        told,
        [
            "5 Read docs/a.txt, using site (site.read in docs/a.txt)",
            "6 a model that only thinks",
            "7 Save {title} to out/a.txt, using site (site.write in out/a.txt)",
        ]
    );
    assert_eq!(review.repeated(&[4, 5, 7]), [5, 7]);
}

#[test]
fn a_line_that_starts_or_stops_repeating_is_the_only_difference() {
    let start = [
        "+ repeats for each item: Read docs/a.txt, using site (site.read in docs/a.txt)",
        "+ repeats for each item: a model that only thinks",
        "+ repeats for each item: Save {title} to out/a.txt, using site (site.write in out/a.txt)",
    ];
    assert_eq!(changes(EACH, ONCE), start);
    let stop: Vec<String> = start.iter().map(|line| line.replace('+', "-")).collect();
    assert_eq!(changes(ONCE, EACH), stop);
}

#[test]
fn a_loop_that_moves_or_words_a_thought_in_another_way_is_no_difference() {
    let moved = EACH.replace("\n\nFor each", "\n\n\nFor each");
    let reworded = EACH.replace("Name {text}", "Find a title for {text}");
    for same in [moved, reworded] {
        assert_eq!(changes(&same, EACH), Vec::<String>::new());
    }
}

#[test]
fn one_more_line_that_repeats_is_told_though_its_permission_already_did() {
    let twice = "Program p\nInput files (public): a list of file names\n\nSave \"x\" to out/a.txt, using site\nFor each file in {files}:\n  Save {file} to out/a.txt, using site\nReturn \"done\"\n";
    let both = twice
        .replace("Save \"x\" to out/a.txt, using site\n", "")
        .replace(
            "  Save {file}",
            "  Save \"x\" to out/a.txt, using site\n  Save {file}",
        );
    assert_eq!(
        changes(&both, twice),
        ["+ repeats for each item: Save \"x\" to out/a.txt, using site (site.write in out/a.txt)"]
    );
}

#[test]
fn a_line_that_takes_the_place_of_another_in_the_loop_is_told() {
    let first = "Program p\nInput files (public): a list of file names\n\nSave \"last\" to out/a.txt, using site\nFor each file in {files}:\n  Think of {file}\n  Save \"x\" to out/a.txt, using site\nReturn \"done\"\n";
    let swapped = first
        .replace("\"last\"", "\"y\"")
        .replace("\"x\"", "\"last\"")
        .replace("\"y\"", "\"x\"");
    assert_eq!(
        repetition(&swapped, first),
        [
            "+ repeats for each item: Save \"last\" to out/a.txt, using site (site.write in out/a.txt)",
            "- repeats for each item: Save \"x\" to out/a.txt, using site (site.write in out/a.txt)",
        ]
    );
    let elsewhere = first.replace(
        "\"x\" to out/a.txt, using site",
        "\"x\" to out/a.txt, using fs",
    );
    assert_eq!(repetition(&elsewhere, first).len(), 2);
}

#[test]
fn an_agent_and_a_condition_inside_a_loop_repeat_too() {
    let source = "Program p\nInput files (public): a list of file names\n\nFor each file in {files}:\n  Decide what {file} is: a or b, into kind\n  If kind is a:\n    Agent using https://a.com, up to 3 actions:\n      Look for {file}.\nReturn \"done\"\n";
    let told: Vec<(u32, String)> = of(&program(source))
        .repeats
        .into_iter()
        .map(|repeated| (repeated.line, repeated.what))
        .collect();
    assert_eq!(
        told,
        [
            (5, "a model that only thinks".to_owned()),
            (
                7,
                "an agent using https://a.com to observe, up to 3 actions, and can send data out"
                    .to_owned()
            ),
        ]
    );
}

fn agent(header: &str) -> Review {
    let source = format!(
        "Program p\nInput topic: what to look for\n\nAgent using {header}, into found:\n  Look for {{topic}}.\nReturn found\n"
    );
    of(&program(&source))
}

#[test]
fn an_agent_is_told_with_its_resources_its_modes_and_its_limit() {
    let review = agent("game to play, https://a.com, up to 20 actions and 10 minutes");
    let resource = |place: &str, modes: &[&str]| Resource {
        place: place.to_owned(),
        modes: modes.iter().map(ToString::to_string).collect(),
        destinations: Vec::new(),
    };
    assert_eq!(
        review.models,
        [ModelStep {
            line: 4,
            tools: vec![
                "game.look".to_owned(),
                "game.place".to_owned(),
                "http.get on a.com".to_owned(),
            ],
            can_send: true,
            agent: Some(AgentTerms {
                resources: vec![
                    resource("game", &["observe", "play"]),
                    resource("https://a.com", &["observe"]),
                ],
                limits: Limits {
                    actions: 20.try_into().ok(),
                    minutes: 10.try_into().ok(),
                    messages: None,
                },
                sends_to: Vec::new(),
            }),
        }]
    );
    assert_eq!(
        thinks(&review),
        [
            "4 agent using game to observe and play, https://a.com to observe, up to 20 actions and 10 minutes, and can send data out"
        ]
    );
}

#[test]
fn an_agent_that_cannot_send_is_told_without_a_warning() {
    let playing = agent("game to play, up to 1 action");
    assert!(!playing.models[0].can_send);
    assert_eq!(
        thinks(&playing),
        ["4 agent using game to observe and play, up to 1 action"]
    );
    assert_eq!(
        thinks(&agent("game, up to 1 hour")),
        ["4 agent using game to observe, up to 60 minutes"]
    );
}

#[test]
fn what_an_agent_may_reach_and_where_it_sends_are_told_as_any_other_line() {
    let review = agent("game to play, https://a.com, up to 5 actions");
    assert_eq!(
        does(&review),
        [
            "observe game.look [4]",
            "observe http.get on a.com [4]",
            "change game.place [4]",
        ]
    );
    assert!(
        review.flows.iter().all(|flow| flow.destination == "a.com"),
        "{:?}",
        review.flows
    );
}

#[test]
fn a_wider_agent_is_a_difference() {
    let before = agent("game, up to 5 actions");
    let after = agent("game to play, up to 50 actions");
    assert_eq!(
        after.changes_since(&before),
        [
            "+ does: change game.place",
            "+ models: agent using game to observe and play, up to 50 actions",
            "- models: agent using game to observe, up to 5 actions",
        ]
    );
}

fn facts(grants: Vec<Grant>) -> Vec<Fact> {
    let facts: Vec<Fact> = grants.into_iter().map(|grant| grant.fact).collect();
    let kept = serde_json::to_string(&facts).unwrap();
    serde_json::from_str(&kept).unwrap()
}

fn gained_by(before: &Executable, now: &Executable) -> Vec<String> {
    let ops = everything();
    let before = facts(granted(before, &known(&ops)));
    told_as_gained(&granted(now, &known(&ops)), &before)
}

fn gained(before: &str, now: &str) -> Vec<String> {
    gained_by(&program(before), &program(now))
}

const NEWS: &str = "Program news\nInput topic (public): x, as one of rain or wind\n\nFetch https://a.com/{topic}, into page\nSummarize {page}, into summary\nSave {summary} to out/a.txt, using fs\nReturn summary\n";

#[test]
fn a_version_that_does_the_same_or_less_gains_nothing() {
    for now in [
        NEWS.to_owned(),
        NEWS.replace("Summarize {page}", "Put {page} in one line"),
        NEWS.replace(
            "Save {summary}",
            "Think again about {summary}\nSave {summary}",
        ),
        NEWS.replace("Save {summary} to out/a.txt, using fs\n", ""),
        NEWS.replace("page", "text"),
    ] {
        assert_eq!(gained(NEWS, &now), Vec::<String>::new(), "{now}");
    }
    let shared = BRIEF.replacen("Send {summary} to team@example.com\n", "", 1);
    assert_eq!(gained(BRIEF, &shared), Vec::<String>::new());
}

#[test]
fn a_version_that_can_do_more_tells_what_it_gained() {
    let sends = NEWS.replace(
        "Return summary",
        "Send {summary} to a@example.com\nReturn summary",
    );
    let gains = gained(NEWS, &sends);
    assert_eq!(gains[0], "does: emit mail.send to a@example.com");
    assert!(gains[1].starts_with("leaves: public "), "{gains:?}");
    let elsewhere = NEWS.replace("out/a.txt", "out/b.txt");
    assert_eq!(
        gained(NEWS, &elsewhere),
        ["does: change fs.write in out/b.txt"]
    );
    let secret = NEWS
        .replace(" (public)", "")
        .replace("\n\nFetch", "\nShare topic with a.com\n\nFetch");
    assert_eq!(
        gained(NEWS, &secret),
        [
            "leaves: CONFIDENTIAL topic to a.com (Share topic with a.com)",
            "leaves: Share topic with a.com",
        ]
    );
    assert_eq!(gained(&secret, NEWS), Vec::<String>::new());
}

fn tooled(lists: &[&str]) -> Executable {
    let steps = "Think\n".repeat(lists.len());
    let mut executable = program(&format!("Program p\n\n{steps}Return \"done\"\n"));
    let thoughts = executable.body.iter_mut().filter_map(|step| match step {
        Step::Instruct { can, .. } => Some(can),
        _ => None,
    });
    for (can, list) in thoughts.zip(lists) {
        *can = list.split(", ").map(|tool| tool.parse().unwrap()).collect();
    }
    executable
}

fn models_gained(before: &[&str], now: &[&str]) -> Vec<String> {
    let mut gained = gained_by(&tooled(before), &tooled(now));
    gained.retain(|gain| gain.starts_with("models: "));
    gained
}

#[test]
fn every_step_with_tools_needs_one_as_wide_from_before() {
    let gains = models_gained;
    let nothing = Vec::<String>::new();
    let wide = "fs.read in docs/, fs.list in docs/, http.get";
    for now in [
        &["fs.read in docs/a.txt"][..],
        &["fs.read in docs/", "fs.read in docs/, http.get on a.com"],
    ] {
        assert_eq!(gains(&[wide, "fs.read in docs/, http.get"], now), nothing);
    }
    assert_eq!(
        gains(
            &["fs.read in docs/"],
            &["fs.read in docs/", "fs.read in docs/"]
        ),
        ["models: uses fs.read in docs/"]
    );
    assert_eq!(
        gains(&["fs.read in docs/"], &["fs.read"]),
        ["models: uses fs.read"]
    );
}

#[test]
fn an_agent_gains_with_a_larger_limit_and_not_with_a_smaller_one() {
    let agent = |limits: &str| {
        format!(
            "Program p\n\nAgent using https://a.com, up to {limits}, into it:\n  Look.\nReturn it\n"
        )
    };
    let gains = |before: &str, now: &str| gained(&agent(before), &agent(now));
    let nothing = Vec::<String>::new();
    assert_eq!(gains("9 actions", "9 actions"), nothing);
    assert_eq!(gains("9 actions", "4 actions and 5 minutes"), nothing);
    assert_eq!(gains("9 actions", "10 actions").len(), 1);
    assert_eq!(gains("9 actions and 5 minutes", "9 actions").len(), 1);
}

#[test]
fn an_action_that_starts_to_repeat_is_gained() {
    let once = "Program p\nInput names (public): x, as a list of file names\n\nSave {names} to out/a.txt, using fs\nReturn \"done\"\n";
    let often = once.replace("Save {names}", "For each name in {names}:\n  Save {name}");
    assert_eq!(
        gained(once, &often),
        ["repeats for each item: fs.write in out/a.txt"]
    );
    assert_eq!(gained(&often, once), Vec::<String>::new());
}

#[test]
fn a_step_that_only_makes_the_others_be_told_in_another_way_adds_only_itself() {
    let one = "Program p\nShare reports/ in fs with team@example.com\n\nRead reports/a.txt, using fs, into it\nSend {it} to team@example.com\nReturn \"done\"\n";
    let both = one.replace(
        "Return \"done\"",
        "Read reports/a.txt, using site, into other\nSend {other} to team@example.com\nReturn \"done\"",
    );
    assert_ne!(of(&program(one)).flows[0].source, {
        let review = of(&program(&both));
        let secret = review.flows.iter().find(|flow| flow.confidential);
        secret.unwrap().source.clone()
    });
    assert_eq!(
        gained(one, &both),
        [
            "does: observe site.read in reports/a.txt",
            "leaves: public reports/a.txt in site to team@example.com, untrusted",
        ]
    );
}

#[test]
fn a_flow_gains_when_it_becomes_confidential_or_untrusted() {
    let leaving = |confidential: bool, untrusted: bool| {
        Fact::Leaves(Leaving {
            source: Source::Input("topic".to_owned()),
            sink: Sink::Host("a.com".to_owned()),
            confidential,
            untrusted,
        })
    };
    let gains = |before: Fact, fact: Fact| {
        let told = "leaves: topic".to_owned();
        told_as_gained(&[Grant { fact, told }], &[before]).len()
    };
    for (now, gained) in [((false, false), 0), ((true, false), 1), ((false, true), 1)] {
        let fact = leaving(now.0, now.1);
        assert_eq!(gains(leaving(false, false), fact.clone()), gained);
        assert_eq!(gains(fact, leaving(false, false)), 0);
    }
}

fn behind(driver: &str, name: &str, value: &str) -> NodeIdentity {
    NodeIdentity {
        driver: driver.to_owned(),
        settings: [(name.to_owned(), value.to_owned())].into(),
        secrets: [].into(),
        server_box: None,
        signed_in: None,
        ops: [].into(),
    }
}

fn approved_on(from: &str, root: &str) -> Executable {
    let ops = everything();
    let (mail, files) = (behind("mail", "from", from), behind("files", "root", root));
    let mut executable = program(BRIEF);
    executable.pin_operations(&|op| {
        let spec = ops.iter().find(|spec| spec.name == op)?;
        let node = match spec.node() {
            "mail" => Some(&mail),
            "fs" => Some(&files),
            _ => None,
        };
        Some(Offer { spec, node })
    });
    executable
}

#[test]
fn the_account_behind_a_node_that_sends_is_told_and_a_folder_only_when_it_changes() {
    let approved = of(&approved_on("work", "/a"));
    let accounts = approved.nodes.iter().filter(|node| node.is_an_account());
    let accounts: Vec<String> = accounts.map(|node| node.label()).collect();
    assert_eq!(accounts, ["mail (mail, from work)"]);
    assert_eq!(
        of(&approved_on("home", "/a")).changes_since(&approved),
        [
            "+ through: mail (mail, from home)",
            "- through: mail (mail, from work)"
        ]
    );
    assert_eq!(
        of(&approved_on("work", "/b")).changes_since(&approved),
        [
            "+ through: fs (files, root /b)",
            "- through: fs (files, root /a)"
        ]
    );
    assert!(of(&program(BRIEF)).nodes.is_empty());
    let empty = NodeIdentity {
        settings: [].into(),
        ..behind("http", "", "")
    };
    let mut bare = approved.nodes[1].clone();
    bare.identity = empty;
    assert!(!bare.is_an_account());
}

#[test]
fn another_account_is_more_than_what_was_accepted() {
    let grants = |executable: &Executable| granted(executable, &known(&everything()));
    let accepted = facts(grants(&approved_on("work", "/a")));
    let same = grants(&approved_on("work", "/a"));
    assert!(told_as_gained(&same, &accepted).is_empty());
    let other = grants(&approved_on("home", "/a"));
    assert_eq!(
        told_as_gained(&other, &accepted),
        ["through: mail (mail, from home)"]
    );
}
