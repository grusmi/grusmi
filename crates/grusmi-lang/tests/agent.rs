mod support;

use std::num::NonZeroU32;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::Limits;
use grusmi_abi::{Executable, Schema, Step};
use grusmi_lang::{CompileError, Phrases, compile};
use support::{fetching, file_ops, game, observing, op, sending, with_mode};

fn ops() -> Vec<OpSpec> {
    let mut ops = file_ops("fs").to_vec();
    ops.extend(game());
    ops.push(fetching());
    ops
}

fn compiled(ops: &[OpSpec], source: &str) -> Result<Executable, CompileError> {
    compile(source, &Phrases::new(ops).unwrap())
}

fn with(ops: &[OpSpec], header: &str) -> Result<Executable, CompileError> {
    compiled(
        ops,
        &format!("Program p\n\n{header}\n  Do the task.\nReturn \"done\"\n"),
    )
}

fn agent(executable: &Executable) -> &Step {
    &executable.body[0]
}

fn can(resources: &str) -> Vec<String> {
    let header = format!("Agent using {resources}, up to 5 actions:");
    let exe = with(&ops(), &header).unwrap_or_else(|error| panic!("{header}: {error}"));
    match agent(&exe) {
        Step::Agent { can, .. } => can.iter().map(ToString::to_string).collect(),
        other => panic!("not an agent: {other:?}"),
    }
}

fn limits(written: &str) -> (Option<u32>, Option<u32>) {
    let header = format!("Agent using game, up to {written}:");
    let exe = with(&ops(), &header).unwrap_or_else(|error| panic!("{header}: {error}"));
    match agent(&exe) {
        Step::Agent { limits, .. } => (
            limits.actions.map(NonZeroU32::get),
            limits.minutes.map(NonZeroU32::get),
        ),
        other => panic!("not an agent: {other:?}"),
    }
}

fn error_of(header: &str) -> String {
    let error = with(&ops(), header).unwrap_err();
    assert_eq!(error.line, 3, "{error}");
    error.message
}

fn problem(resources: &str) -> String {
    error_of(&format!("Agent using {resources}, up to 5 actions:"))
}

#[test]
fn an_agent_has_a_goal_resources_a_limit_and_a_typed_result() {
    let source = "Program p\nInput issue: x\n\nAgent using inbox/, notes/ to change, game to play, up to 200 actions and 1 hour, as one of won, lost, draw, into result:\n  Solve {issue} and play.\n  Look at the board before every move:\n    row by row.\n\n  Stop when the game ends.\nReturn result\n";
    let exe = compiled(&ops(), source).unwrap();
    let words = ["won", "lost", "draw"].map(str::to_owned).to_vec();
    assert_eq!(
        *agent(&exe),
        Step::Agent {
            line: 4,
            objective: "Solve {issue} and play.\nLook at the board before every move:\n  row by row.\nStop when the game ends.".to_owned(),
            can: [
                "fs.list in inbox/",
                "fs.list in notes/",
                "fs.read in inbox/",
                "fs.read in notes/",
                "fs.write in notes/",
                "game.look",
                "game.place",
            ]
            .map(|text| text.parse().unwrap())
            .to_vec(),
            limits: Limits {
                actions: NonZeroU32::new(200),
                minutes: NonZeroU32::new(60),
                messages: None,
            },
            reads: vec!["issue".to_owned()],
            schema: Schema::OneOf(words.clone()),
            into: Some("result".to_owned()),
        }
    );
    assert_eq!(exe.output, Schema::OneOf(words));
    assert_eq!(
        exe.can_text(),
        [
            "fs.list in inbox/",
            "fs.list in notes/",
            "fs.read in inbox/",
            "fs.read in notes/",
            "fs.write in notes/",
            "game.look",
            "game.place",
        ]
    );
    assert_eq!(exe.permissions()[4].lines, [4]);
    assert_eq!(exe.check(), Ok(()));
}

#[test]
fn an_agent_can_give_nothing_back() {
    let exe = with(&ops(), "Agent using game to play, up to 5 actions:").unwrap();
    let Step::Agent { schema, into, .. } = agent(&exe) else {
        panic!("not an agent")
    };
    assert_eq!((schema, into), (&Schema::Text, &None));
}

#[test]
fn the_type_of_an_agent_can_have_commas_of_its_own() {
    let source = "Program p\n\nAgent using game, up to 5 actions, as a report with moves from 0 to 9, winner (text) and fair (yes or no), into report:\n  Look.\nReturn report\n";
    let exe = compiled(&ops(), source).unwrap();
    let Schema::Record(record) = &exe.output else {
        panic!("not a record")
    };
    assert_eq!(record.fields.len(), 3);
}

#[test]
fn a_header_can_continue_on_the_next_line() {
    let source = "Program p\n\nAgent using notes/ to change,\n    game to play,\n    up to 5 actions:\n  Play.\nReturn \"done\"\n";
    assert!(compiled(&ops(), source).is_ok());
}

#[test]
fn a_resource_without_a_mode_can_only_be_observed() {
    assert_eq!(can("game"), ["game.look"]);
    assert_eq!(can("notes/"), ["fs.list in notes/", "fs.read in notes/"]);
    assert_eq!(can("https://a.example.com"), ["http.get on a.example.com"]);
}

#[test]
fn a_folder_can_have_an_apostrophe() {
    assert_eq!(can("ana's/"), ["fs.list in ana's/", "fs.read in ana's/"]);
}

#[test]
fn a_mode_adds_its_operations_to_the_ones_that_observe() {
    assert_eq!(can("game to play"), ["game.look", "game.place"]);
    assert_eq!(
        can("notes/ to change"),
        [
            "fs.list in notes/",
            "fs.read in notes/",
            "fs.write in notes/"
        ]
    );
}

#[test]
fn several_modes_add_up() {
    let mut ops = ops();
    ops.push(with_mode(
        "judge",
        op("game.rule", "Rule {text}", &["text"]),
    ));
    let exe = with(&ops, "Agent using game to play and judge, up to 5 actions:").unwrap();
    assert_eq!(exe.can_text(), ["game.look", "game.place", "game.rule"]);
}

#[test]
fn an_agent_cannot_list_a_single_file() {
    assert_eq!(can("notes/a.txt"), ["fs.read in notes/a.txt"]);
    assert_eq!(
        can("Makefile to change"),
        ["fs.read in Makefile", "fs.write in Makefile"]
    );
}

#[test]
fn a_mode_that_does_not_exist_is_answered_with_the_ones_that_do() {
    assert_eq!(
        problem("notes/ to delete"),
        "notes/ has no mode delete; it has change"
    );
    assert_eq!(
        problem("game to play and watch"),
        "game has no mode watch; it has play"
    );
    assert_eq!(
        problem("https://a.example.com to post"),
        "https://a.example.com has no mode post and declares none: an agent can only observe it"
    );
}

#[test]
fn a_mode_and_a_resource_are_written_once() {
    assert_eq!(
        problem("game to play and play"),
        "the mode play of game is repeated"
    );
    assert_eq!(problem("game, game to play"), "game is repeated");
}

#[test]
fn a_node_that_an_agent_cannot_observe_needs_a_mode() {
    let mut ops = ops();
    ops.push(with_mode("press", op("bell.ring", "Ring the bell", &[])));
    ops.push(op("lamp.light", "Light the lamp", &[]));
    let message = |resource: &str| {
        with(&ops, &format!("Agent using {resource}, up to 5 actions:"))
            .unwrap_err()
            .message
    };
    assert_eq!(
        message("bell"),
        "bell has nothing to observe: give the agent a mode, such as bell to press"
    );
    assert_eq!(
        message("lamp"),
        "an agent cannot use lamp: its operations declare no mode"
    );
}

#[test]
fn a_resource_that_is_not_here_does_not_compile() {
    assert_eq!(
        problem("notes to change"),
        "notes is not a node here; there are fs, game and http, and a folder ends with /"
    );
    assert_eq!(
        problem("sys_clone"),
        "sys_clone is not a node here; there are fs, game and http, and a folder ends with /"
    );
    assert_eq!(
        compile(
            "Program p\n\nAgent using game, up to 5 actions:\n  Play.\n",
            &Phrases::builtin()
        )
        .unwrap_err()
        .message,
        "game is not a node here; there are none"
    );
}

#[test]
fn a_variable_is_not_a_resource() {
    let source =
        "Program p\nInput note: x\n\nAgent using note, up to 5 actions:\n  Read it.\nReturn note\n";
    assert_eq!(
        compiled(&ops(), source).unwrap_err().message,
        "note is a variable, not a resource: write {note} in the objective to give the agent its value"
    );
    assert_eq!(
        problem("notes/{note}"),
        "write the whole resource `notes/{note}`: a variable cannot choose what an agent uses"
    );
}

#[test]
fn a_place_is_written_as_the_kernel_enforces_it() {
    for (place, message) in [
        (
            "../notes/",
            "`../notes/` must be a path inside the node, without empty, `.` or `..` segments",
        ),
        (
            "/etc/",
            "`/etc/` must be a path inside the node, without empty, `.` or `..` segments",
        ),
        ("\"notes/\"", "write the path `\"notes/\"` without quotes"),
        ("'notes/'", "write the path `'notes/'` without quotes"),
        (
            "http://a.example.com",
            "`http://a.example.com` must be https:// and only the name of a host",
        ),
        (
            "https://a.example.com/x",
            "`https://a.example.com/x` must be https:// and only the name of a host",
        ),
        (
            "https://a.example.com:8080",
            "`https://a.example.com:8080` must be https:// and only the name of a host",
        ),
        (
            "inbox/ and notes/",
            "`inbox/ and notes/` is not a resource: write a folder, a file, https:// and a host, or a node, with commas between them",
        ),
        (
            "",
            "`` is not a resource: write a folder, a file, https:// and a host, or a node, with commas between them",
        ),
    ] {
        assert_eq!(problem(place), message, "{place}");
    }
}

#[test]
fn a_node_with_places_is_not_given_whole() {
    assert_eq!(
        problem("fs to change"),
        "fs has files: write the folder or the file that the agent can use, such as notes/"
    );
    assert_eq!(
        problem("http"),
        "http reaches sites: write https:// and the host that the agent can use"
    );
}

#[test]
fn a_place_needs_exactly_one_node() {
    let none = with(&game(), "Agent using notes/, up to 5 actions:").unwrap_err();
    assert_eq!(none.message, "no node here has files for notes/");
    let none = with(&game(), "Agent using https://a.com, up to 5 actions:").unwrap_err();
    assert_eq!(none.message, "no node here can reach https://a.com");
    let two = [file_ops("fs"), file_ops("site")].concat();
    let two = with(&two, "Agent using notes/, up to 5 actions:").unwrap_err();
    assert_eq!(
        two.message,
        "notes/ can be in fs and site: write notes/ in fs or notes/ in site"
    );
}

#[test]
fn an_agent_cannot_choose_who_receives_something() {
    let ops = [with_mode("send", sending())];
    assert_eq!(
        with(&ops, "Agent using mail to send, up to 5 actions:")
            .unwrap_err()
            .message,
        "an agent cannot choose the <to> of mail.send: write it in this line, as in mail to send to <to>"
    );
    let table = OpSpec {
        destinations: vec!["table".to_owned()],
        ..op("db.query", "Query {table}", &["table"])
    };
    let looking = with(
        &[observing(table.clone())],
        "Agent using db, up to 5 actions:",
    );
    assert_eq!(looking.unwrap().can_text(), ["db.query"]);
    let telling = OpSpec {
        exports: true,
        ..observing(table)
    };
    assert_eq!(
        with(&[telling], "Agent using db, up to 5 actions:")
            .unwrap_err()
            .message,
        "an agent cannot use db.query: it would choose the <table>, which only a line of the program can write"
    );
}

#[test]
fn an_agent_can_publish_in_a_site_that_the_program_writes() {
    let posting = with_mode(
        "post",
        OpSpec {
            class: OpClass::Emit,
            exports: true,
            ..op("http.post", "Post {content} to {url}", &["content", "url"])
        },
    );
    let exe = with(
        &[posting],
        "Agent using https://a.com to post, up to 5 actions and 1 message:",
    );
    assert_eq!(exe.unwrap().can_text(), ["http.post on a.com"]);
}

#[test]
fn a_limit_counts_actions_time_or_both() {
    assert_eq!(limits("60 actions and 20 minutes"), (Some(60), Some(20)));
    assert_eq!(limits("200 actions and 2 hours"), (Some(200), Some(120)));
    assert_eq!(limits("1 action"), (Some(1), None));
    assert_eq!(limits("1 minute"), (None, Some(1)));
    assert_eq!(limits("1 hour"), (None, Some(60)));
}

#[test]
fn an_agent_without_a_limit_does_not_compile() {
    for header in [
        "Agent using game:",
        "Agent using game to play, into result:",
        "Agent using game up to 5 actions:",
    ] {
        assert_eq!(
            error_of(header),
            "an agent needs a limit after its resources: write `, up to` and, for example, 60 actions and 20 minutes"
        );
    }
}

#[test]
fn a_limit_that_is_not_one_does_not_compile() {
    for written in [
        "many actions",
        "60",
        "60 moves",
        "20 minutes and 60 actions",
        "60 actions and 5 actions",
        "60 actions and 20 minutes and 1 hour",
        "1.5 hours",
        "-1 actions",
        "",
    ] {
        assert_eq!(
            error_of(&format!("Agent using game, up to {written}:")),
            format!(
                "`{written}` is not a limit: write <n> actions, <n> minutes, <n> hours, or <n> actions and one of the others; an agent that sends ends with <n> messages"
            )
        );
    }
    assert_eq!(
        error_of("Agent using game, up to 0 actions:"),
        "a limit must be at least 1"
    );
    for written in ["4294967296 actions", "99999999 hours"] {
        assert_eq!(
            error_of(&format!("Agent using game, up to {written}:")),
            format!("`{written}` is too much for a limit")
        );
    }
}

#[test]
fn an_agent_reads_like_an_agent() {
    for header in ["Agent:", "Agent game, up to 5 actions:", "Agent using:"] {
        assert_eq!(
            error_of(header),
            "an agent must read Agent using <resources>, up to <limits>:"
        );
    }
    for header in ["Agent", "Agent using game, up to 5 actions: play"] {
        assert_eq!(
            error_of(header),
            "Agent must end with a colon, and its objective goes below with more indentation"
        );
    }
    assert!(
        compiled(
            &ops(),
            "Program p\n\nAgents of change: describe them, into x\nReturn x\n"
        )
        .is_ok()
    );
}

#[test]
fn an_agent_without_an_objective_does_not_compile() {
    let source = "Program p\n\nAgent using game, up to 5 actions:\nReturn \"done\"\n";
    let error = compiled(&ops(), source).unwrap_err();
    assert_eq!(
        (error.line, error.message.as_str()),
        (3, "the block is empty")
    );
}

#[test]
fn a_typed_agent_needs_a_name() {
    assert_eq!(
        error_of("Agent using game, up to 5 actions, as yes or no:"),
        "a typed result needs a name: write , as <type>, into <name>"
    );
}

fn objective(text: &str) -> Result<Executable, CompileError> {
    let source = format!(
        "Program p\n\nAgent using game, up to 5 actions, into x:\n  Play well.\n  {text}\nReturn x\n"
    );
    compiled(&ops(), &source)
}

#[test]
fn an_objective_cannot_have_lines_that_read_as_structure() {
    for (line, word) in [
        ("Return x", "Return"),
        ("Return", "Return"),
        ("Decide it: a or b, into y", "Decide"),
        ("Decide what to do next.", "Decide"),
        ("If x is won:", "If"),
        ("If you can win:", "If"),
        ("Otherwise:", "Otherwise"),
        ("Otherwise if x is won:", "Otherwise"),
        ("In parallel:", "In parallel"),
        ("In parallel do this:", "In parallel"),
        ("Agent using game, up to 5 actions:", "Agent"),
        ("Goal: win", "Goal"),
        ("Share notes/ with a.com", "Share"),
        ("Can fs.read", "Can"),
        ("  Return x", "Return"),
    ] {
        let error = objective(line).unwrap_err();
        assert_eq!(error.line, 5, "{line}");
        assert_eq!(
            error.message,
            format!(
                "{word} cannot start a line of an objective: the kernel does not run what is inside; start it with another word"
            )
        );
    }
}

#[test]
fn an_objective_can_use_plain_conditions_and_quote_the_language() {
    for line in [
        "If you can win, win.",
        "If you can win",
        "Otherwise, block the rival.",
        "Otherwise block the rival.",
        "In parallel lines, count twice.",
        "Agent or not, play well.",
        "Look at the board before every move.",
        "Finish as \"Return x\" says.",
        "Returning early is fine.",
        "Decided moves are final.",
        "If in doubt, look at 3:15 on the clock.",
        "In the end, stop.",
    ] {
        assert!(objective(line).is_ok(), "{line}");
    }
}

#[test]
fn the_variables_of_an_objective_are_checked_where_they_are_written() {
    let error = objective("Follow {plan}.").unwrap_err();
    assert_eq!(
        (error.line, error.message.as_str()),
        (5, "plan is not defined here")
    );
}

#[test]
fn a_result_does_not_exist_inside_its_own_objective() {
    let error = objective("Improve {x}.").unwrap_err();
    assert_eq!(error.message, "x is not defined here");
}

fn in_parallel(branches: &str) -> Result<Executable, CompileError> {
    compiled(
        &ops(),
        &format!("Program p\n\nIn parallel:\n{branches}Return \"done\"\n"),
    )
}

#[test]
fn agents_that_change_different_places_run_in_parallel() {
    let exe = in_parallel("  Agent using inbox/, a/ to change, up to 5 actions:\n    Do one.\n    Do more.\n  Agent using inbox/, b/ to change, up to 5 actions:\n    Do two.\n  Write a poem\n  Agent using game to play, up to 5 actions:\n    Play.\n").unwrap();
    let Step::Parallel { branches, .. } = agent(&exe) else {
        panic!("not parallel")
    };
    assert_eq!(branches.len(), 4);
    assert!(matches!(&branches[1], Step::Agent { line: 7, .. }));
}

#[test]
fn agents_that_change_the_same_place_do_not_run_in_parallel() {
    let agent =
        |resource: &str| format!("  Agent using {resource}, up to 5 actions:\n    Do it.\n");
    for (first, second, line, place) in [
        ("notes/ to change", "notes/ to change", 6, "notes/"),
        (
            "notes/ to change",
            "notes/a.txt to change",
            6,
            "notes/a.txt",
        ),
        ("notes/a.txt to change", "notes/ to change", 6, "notes/"),
        ("game to play", "game to play", 6, "game"),
    ] {
        let error = in_parallel(&(agent(first) + &agent(second))).unwrap_err();
        assert_eq!(error.line, line, "{first} | {second}");
        assert_eq!(
            error.message,
            format!(
                "this branch and the one on line 4 change {place}, and an agent cannot share what it changes"
            )
        );
    }
    for (first, second) in [
        ("notes/ to change", "notes/"),
        ("game to play", "game"),
        ("https://a.com", "https://a.com"),
    ] {
        assert!(in_parallel(&(agent(first) + &agent(second))).is_ok());
    }
}

#[test]
fn agents_that_publish_in_different_sites_run_in_parallel() {
    let posting = with_mode(
        "post",
        OpSpec {
            class: OpClass::Emit,
            exports: true,
            ..op("http.post", "Post {content} to {url}", &["content", "url"])
        },
    );
    let both = |first: &str, second: &str| {
        let source = format!(
            "Program p\n\nIn parallel:\n  Agent using https://{first} to post, up to 5 actions and 1 message:\n    Post.\n  Agent using https://{second} to post, up to 5 actions and 1 message:\n    Post.\nReturn \"done\"\n"
        );
        compiled(std::slice::from_ref(&posting), &source).map_err(|error| error.message)
    };
    assert!(both("a.com", "b.com").is_ok());
    assert_eq!(
        both("a.com", "a.com").unwrap_err(),
        "this branch and the one on line 4 change a.com, and an agent cannot share what it changes"
    );
}

#[test]
fn an_agent_and_an_action_that_change_the_same_place_do_not_run_in_parallel() {
    let agent = "  Agent using notes/ to change, up to 5 actions:\n    Do it.\n";
    let error = in_parallel(&format!("{agent}  Save \"x\" to notes/a.txt\n")).unwrap_err();
    assert_eq!(error.line, 6);
    assert!(in_parallel(&format!("{agent}  Save \"x\" to other/a.txt\n")).is_ok());
    assert!(in_parallel("  Save \"x\" to a/b.txt\n  Save \"y\" to a/b.txt\n").is_ok());
}

#[test]
fn two_branches_with_agents_cannot_write_the_same_variable() {
    let agent = "  Agent using game, up to 5 actions, into x:\n    Look.\n";
    let error = in_parallel(&format!("{agent}{agent}")).unwrap_err();
    assert_eq!(error.message, "two branches of In parallel write x");
}

#[test]
fn an_agent_can_be_inside_a_condition() {
    let source = "Program p\nInput m: x, as one of a or b\n\nIf m is a:\n  Agent using game to play, up to 5 actions:\n    Play.\nReturn \"done\"\n";
    assert!(compiled(&ops(), source).is_ok());
}
