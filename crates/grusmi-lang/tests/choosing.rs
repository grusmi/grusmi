mod support;

use grusmi_abi::device::OpSpec;
use grusmi_abi::flows::leaks;
use grusmi_abi::review::review;
use grusmi_abi::{Executable, Step};
use grusmi_lang::{CompileError, Phrases, compile, compile_part};
use support::{fetching, file_ops, sending, with_mode};

const NOTIFY: &str = "To notify the shop about {news}\nInput news: what to tell\n\nSend {news} to team@example.com\n";

fn renamed(op: OpSpec, name: &str) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        ..op
    }
}

fn offices() -> Vec<OpSpec> {
    let mut ops = file_ops("docs").to_vec();
    ops.extend(["home.send", "work.send"].map(|name| renamed(with_mode("send", sending()), name)));
    ops
}

fn built_with(
    ops: &[OpSpec],
    allows: &[&str],
    line: &str,
    part: &str,
) -> Result<Executable, CompileError> {
    let allows: String = allows
        .iter()
        .map(|allow| format!("Allow ana/notify to {allow}\n"))
        .collect();
    let source =
        format!("Program tell\nInput news (public): what to tell\n{allows}\n{line}\nReturn news\n");
    let parts = ["ana/notify", "notify"].map(|name| (name.to_owned(), part.to_owned()));
    let phrases = Phrases::new(ops).unwrap().with_parts(parts.into());
    compile(&source, &phrases)
}

fn built(allows: &[&str], part: &str) -> Result<Executable, CompileError> {
    let line = "Notify the shop about {news}, using ana/notify";
    built_with(&offices(), allows, line, part)
}

fn told(allows: &[&str], part: &str) -> String {
    built(allows, part).unwrap_err().to_string()
}

fn texts(executable: &Executable) -> Vec<&str> {
    let steps = executable.body.iter().filter_map(|step| match step {
        Step::Act { text, .. } => Some(text.as_str()),
        _ => None,
    });
    steps.collect()
}

#[test]
fn the_allow_of_the_program_chooses_the_node_of_a_part_by_others() {
    for node in ["home", "work"] {
        let allow = format!("{node}.send to team@example.com, up to 1 message");
        let executable = built(&[&allow], NOTIFY).unwrap();
        assert_eq!(executable.can_text(), [format!("{node}.send")]);
        assert_eq!(
            texts(&executable),
            [format!("Send {{news}} to team@example.com, using {node}")]
        );
    }
}

#[test]
fn without_an_allow_the_error_has_the_lines_of_each_node() {
    assert_eq!(
        told(&[], NOTIFY),
        "ana/notify:4: home and work offer this action, and the header of the program chooses one with Allow; add:\nAllow ana/notify to home.send to team@example.com, up to 1 message\nor:\nAllow ana/notify to work.send to team@example.com, up to 1 message"
    );
    assert_eq!(
        told(&["home.send to ana@example.com, up to 1 message"], NOTIFY),
        told(&[], NOTIFY)
    );
}

#[test]
fn the_lines_of_a_node_tell_everything_the_part_would_send_from_it() {
    let part = format!(
        "{NOTIFY}Send \"again\" to team@example.com\nSend {{news}} to ana@example.com\nRead notes/a.txt, using docs, into note\nReturn note\n"
    );
    let told = told(&[], &part);
    let (_, lines) = told.split_once('\n').unwrap();
    assert_eq!(
        lines,
        "Allow ana/notify to home.send to team@example.com, up to 2 messages\nAllow ana/notify to home.send to ana@example.com, up to 1 message\nor:\nAllow ana/notify to work.send to team@example.com, up to 2 messages\nAllow ana/notify to work.send to ana@example.com, up to 1 message"
    );
}

#[test]
fn each_line_of_the_part_can_go_through_its_own_node() {
    let part = format!("{NOTIFY}Send {{news}} to ana@example.com\n");
    let executable = built(
        &[
            "home.send to ana@example.com, up to 1 message",
            "work.send to team@example.com, up to 1 message",
        ],
        &part,
    )
    .unwrap();
    assert_eq!(
        texts(&executable),
        [
            "Send {news} to team@example.com, using work",
            "Send {news} to ana@example.com, using home"
        ]
    );
}

#[test]
fn a_program_that_allows_two_nodes_for_one_line_does_not_compile() {
    let both = [
        "home.send to team@example.com, up to 1 message",
        "work.send to team@example.com, up to 1 message",
    ];
    assert_eq!(
        told(&both, NOTIFY),
        "ana/notify:4: home and work offer this action, and the program allows more than one: leave the Allow of only one"
    );
}

#[test]
fn an_allow_for_one_node_never_covers_a_part_that_names_the_other() {
    let part = NOTIFY.replace("example.com\n", "example.com, using work\n");
    assert_eq!(
        told(&["home.send to team@example.com, up to 1 message"], &part),
        "ana/notify:4: a part by others does only what the header of the program allows; add:\nAllow ana/notify to work.send to team@example.com, up to 1 message"
    );
}

#[test]
fn an_allow_that_only_chooses_the_node_still_has_to_say_how_much() {
    let part = format!("{NOTIFY}Send \"again\" to team@example.com\n");
    let told = told(&["work.send to team@example.com, up to 1 message"], &part);
    assert!(
        told.ends_with("add:\nAllow ana/notify to work.send to team@example.com, up to 2 messages"),
        "{told}"
    );
}

#[test]
fn a_part_of_your_own_names_its_node() {
    let line = "Notify the shop about {news}, using ./notify";
    let error = built_with(&offices(), &[], line, NOTIFY).unwrap_err();
    let expected =
        "notify:4: home and work offer this action: choose one with , using home or , using work";
    assert_eq!(error.to_string(), expected);
    let phrases = Phrases::new(&offices()).unwrap();
    let alone = compile_part("ana/notify", NOTIFY, &phrases).unwrap_err();
    assert_eq!(alone.to_string(), expected.replace("notify:4", "line 4"));
}

#[test]
fn another_mistake_of_the_part_is_told_instead_of_the_lines() {
    let part = format!("{NOTIFY}Read ../a.txt, using docs\n");
    assert_eq!(
        told(&[], &part),
        "ana/notify:4: home and work offer this action, and no Allow of the program chooses one"
    );
}

const SEARCH: &str = "To search {news}\nInput news: what to look for\n\nAgent using notes/, https://api.example.com, up to 5 actions, into found:\n  Look for {news}.\nReturn found\n";

fn shelves() -> Vec<OpSpec> {
    let mut ops = file_ops("docs").to_vec();
    ops.extend(file_ops("site"));
    ops.extend(["api.get", "web.get"].map(|name| renamed(fetching(), name)));
    ops
}

fn searched(allows: &[&str]) -> Result<Executable, CompileError> {
    let line = "Search {news}, using ana/notify, into found\nThink about {found}";
    built_with(&shelves(), allows, line, SEARCH)
}

#[test]
fn the_allow_also_chooses_the_nodes_of_an_agent() {
    let told = searched(&[]).unwrap_err().to_string();
    let lines: Vec<&str> = told.lines().collect();
    let reaching = |files: &str| {
        format!(
            "Allow ana/notify to agent using api.get on api.example.com, {files}.list in notes/ and {files}.read in notes/, up to 5 actions"
        )
    };
    assert_eq!(lines[1..], [&reaching("docs"), "or:", &reaching("site")]);

    let suggested = lines[3].split_once(" to ").unwrap().1;
    assert!(searched(&[suggested]).is_ok());
    let other = "agent using site.list in notes/, site.read in notes/ and web.get on api.example.com, up to 5 actions";
    let executable = searched(&[other]).unwrap();
    assert_eq!(
        executable.can_text(),
        [
            "site.list in notes/",
            "site.read in notes/",
            "web.get on api.example.com"
        ]
    );
}

fn agent(resources: &str) -> Result<Executable, CompileError> {
    let source = format!(
        "Program p\n\nAgent using {resources}, up to 5 actions, into found:\n  Do the task.\nReturn found\n"
    );
    compile(&source, &Phrases::new(&shelves()).unwrap())
}

#[test]
fn an_agent_names_the_node_of_a_place_that_two_offer() {
    let can = |resources: &str| agent(resources).unwrap().can_text();
    assert_eq!(
        can("notes/ in site to change"),
        [
            "site.list in notes/",
            "site.read in notes/",
            "site.write in notes/"
        ]
    );
    assert_eq!(
        can("https://a.com in web, todo.txt in docs"),
        ["docs.read in todo.txt", "web.get on a.com"]
    );
    let both = agent("notes/ in docs, notes/ in site to change").unwrap();
    let ops = shelves();
    let review = review(&both, &|op| ops.iter().find(|spec| spec.name == op));
    assert!(
        review.models[0].work().starts_with(
            "agent using notes/ in docs to observe, notes/ in site to observe and change"
        ),
        "{}",
        review.models[0].work()
    );
}

#[test]
fn the_error_of_a_place_in_two_nodes_says_what_to_write() {
    let problem = |resources: &str| agent(resources).unwrap_err().message;
    for (resources, expected) in [
        (
            "notes/",
            "notes/ can be in docs and site: write notes/ in docs or notes/ in site",
        ),
        (
            "https://a.com",
            "https://a.com can be in api and web: write https://a.com in api or https://a.com in web",
        ),
        (
            "notes/ in web",
            "notes/ cannot be in web: write notes/ in docs or notes/ in site",
        ),
        (
            "https://a.com in docs",
            "https://a.com cannot be in docs: write https://a.com in api or https://a.com in web",
        ),
        ("notes/ in docs, notes/ in docs", "notes/ is repeated"),
        (
            "notes/ in ",
            "`notes/ in` is not a resource: write a folder, a file, https:// and a host, or a node, with commas between them",
        ),
    ] {
        assert_eq!(problem(resources), expected, "{resources}");
    }
}

#[test]
fn only_a_place_is_in_a_node() {
    let mut ops = shelves();
    ops.push(renamed(with_mode("send", sending()), "mail.send"));
    let source = "Program p\n\nAgent using mail in work to send to ana@example.com, up to 5 actions and 1 message:\n  Do the task.\nReturn \"done\"\n";
    let error = compile(source, &Phrases::new(&ops).unwrap()).unwrap_err();
    assert_eq!(
        error.message,
        "mail in work: only a folder, a file or a site is in a node; write mail"
    );
}

#[test]
fn the_shown_line_keeps_the_node_that_the_program_names() {
    let source = "Program p\nInput news (public): what to tell\n\nSend {news} to team@example.com, using work\nReturn news\n";
    let executable = compile(source, &Phrases::new(&offices()).unwrap()).unwrap();
    assert_eq!(
        texts(&executable),
        ["Send {news} to team@example.com, using work"]
    );
}

#[test]
fn an_agent_can_have_both_accounts_and_each_keeps_its_addresses() {
    let source = "Program p\nInput news (public): what to tell\n\nAgent using work to send to team@example.com, home to send to ana@example.com, up to 6 actions and 2 messages:\n  Tell each one about {news}\nReturn \"done\"\n";
    let executable = compile(source, &Phrases::new(&offices()).unwrap()).unwrap();
    assert_eq!(
        executable.can_text(),
        [
            "home.send to ana@example.com",
            "work.send to team@example.com"
        ]
    );
}

#[test]
fn a_share_with_an_address_of_one_node_does_not_cover_the_same_one_in_another() {
    let phrases = Phrases::new(&offices()).unwrap();
    let leaked = |shares: &str| {
        let source = format!(
            "Program p\nInput news: what to tell\n{shares}\nSend {{news}} to team@example.com, using work\nSend {{news}} to team@example.com, using home\nReturn \"done\"\n"
        );
        leaks(&compile(&source, &phrases).unwrap(), &|op| {
            phrases.facts(op)
        })
    };
    let work = "Share news with team@example.com in work\n";
    let told = leaked(work);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("Share news with team@example.com in home"),
        "{told:?}"
    );
    let home = work.replace("work", "home");
    assert_eq!(leaked(&format!("{work}{home}")), Vec::<String>::new());
}
