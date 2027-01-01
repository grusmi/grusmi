use grusmi_abi::{
    Action, ActionOutcome, CoreId, Item, JobId, LineTable, LogLine, Operation, Output, Pid,
    TraceEvent, Trust, Ts, TurnId, Usage,
};
use grusmi_cli::{Entry, story, story_lines};
use serde_json::json;

fn trace(event: TraceEvent) -> LogLine {
    LogLine::Trace { ts: Ts(1), event }
}

fn started(line: u32, pid: u64, text: &str) -> LogLine {
    trace(TraceEvent::InstructionStarted {
        job: JobId(1),
        line,
        pid: Pid(pid),
        text: text.to_owned(),
        item: None,
    })
}

fn ended(line: u32, pid: u64) -> LogLine {
    trace(TraceEvent::InstructionEnded {
        job: JobId(1),
        line,
        pid: Pid(pid),
        ok: true,
        core: Some(CoreId::new("local")),
        elapsed_ms: 800,
        cost_micros: 0,
        excerpt: "Hello".to_owned(),
        confidential: false,
        trust: Trust::Trusted,
    })
}

fn turn(pid: u64) -> LogLine {
    trace(TraceEvent::TurnEnded {
        pid: Pid(pid),
        turn: TurnId(3),
        core: CoreId::new("local"),
        usage: Some(Usage {
            input: 1_000,
            output: 200,
            cached_input: None,
            cache_written: None,
        }),
        cost: 0.0001,
    })
}

fn run_tool(pid: u64, resolved: Option<&str>) -> LogLine {
    LogLine::Output {
        ts: Ts(2),
        output: Output::RunTool {
            pid: Pid(pid),
            call_id: "call_0_0".to_owned(),
            call_seq: 0,
            tool: "fs.read".to_owned(),
            arguments: json!({ "path": "./welcome.txt" }),
            confidentiality: Default::default(),
            scope: Vec::new(),
            resolved: resolved.map(str::to_owned),
            image: false,
        },
    }
}

fn policy(pid: u64) -> LogLine {
    trace(TraceEvent::PolicyDecided {
        pid: Pid(pid),
        operation: Operation {
            op: "fs.read".to_owned(),
            path: Some("welcome.txt".to_owned()),
            kind: None,
            resource: None,
            message: None,
        },
        rule: Some("reads".to_owned()),
        action: Action::Allow,
        confidentiality: grusmi_abi::Confidentiality::Public,
    })
}

fn denied(pid: u64) -> LogLine {
    trace(TraceEvent::ScopeDenied {
        pid: Pid(pid),
        op: "fs.write".to_owned(),
        target: "note.txt".to_owned(),
        confidentiality: grusmi_abi::Confidentiality::Public,
    })
}

fn kinds(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| {
            let value = serde_json::to_value(entry).unwrap();
            format!(
                "{} {}",
                value["entry"].as_str().unwrap(),
                value["line"]
                    .as_u64()
                    .map_or("-".to_owned(), |line| line.to_string())
            )
        })
        .collect()
}

#[test]
fn each_instruction_groups_its_turns_calls_and_policy_decisions() {
    let lines = vec![
        started(4, 0, "Read welcome.txt"),
        turn(0),
        run_tool(0, Some("welcome.txt")),
        policy(0),
        ended(4, 0),
        started(5, 1, "Summarize"),
        turn(1),
    ];
    let entries = story(&lines, JobId(1));
    assert_eq!(
        kinds(&entries),
        [
            "instruction 4",
            "turn 4",
            "call 4",
            "policy 4",
            "instruction 5",
            "turn 5"
        ]
    );
    assert!(matches!(
        &entries[2],
        Entry::Call { tool, target, .. } if tool == "fs.read" && target == "welcome.txt"
    ));
    assert!(matches!(
        &entries[0],
        Entry::Instruction { ok: Some(true), excerpt, .. } if excerpt == "Hello"
    ));
    assert!(matches!(&entries[4], Entry::Instruction { ok: None, .. }));
    let text = story_lines(&entries, &LineTable::default());
    assert_eq!(
        text[0],
        "L4  ✓ Read welcome.txt → \"Hello\" · local · 0.8 s · $0.0000"
    );
    assert_eq!(text[1], "    turn 3 on local · 1200 tokens · $0.0001");
    assert_eq!(text[2], "    call fs.read welcome.txt");
    assert_eq!(
        text[3],
        "    policy fs.read welcome.txt: allow (rule reads)"
    );
    assert_eq!(text[4], "L5  … Summarize (did not finish)");
}

#[test]
fn a_call_without_a_resolved_path_uses_its_first_path_argument() {
    let lines = vec![started(4, 0, "Read"), run_tool(0, None)];
    let entries = story(&lines, JobId(1));
    assert!(matches!(
        &entries[1],
        Entry::Call { target, .. } if target == "./welcome.txt"
    ));
}

#[test]
fn a_scope_denial_is_listed_under_its_instruction() {
    let lines = vec![
        started(4, 0, "Read"),
        started(9, 1, "Write a note"),
        denied(1),
        ended(4, 0),
    ];
    let entries = story(&lines, JobId(1));
    let text = story_lines(&entries, &LineTable::default());
    let header = text.iter().position(|line| line.starts_with("L9")).unwrap();
    assert_eq!(
        text[header + 1],
        "    blocked: fs.write note.txt (out of scope)"
    );
    assert!(matches!(
        &entries[2],
        Entry::Denied { line: Some(9), op, target, .. } if op == "fs.write" && target == "note.txt"
    ));
}

#[test]
fn a_migration_is_listed_under_its_instruction() {
    let lines = vec![
        started(4, 0, "Read"),
        trace(TraceEvent::Migrated {
            pid: Pid(0),
            from: CoreId::new("cloud"),
            to: CoreId::new("local"),
        }),
    ];
    let text = story_lines(&story(&lines, JobId(1)), &LineTable::default());
    assert_eq!(text[1], "    moved cloud → local: confidential data");
}

#[test]
fn a_server_that_started_again_is_listed_where_it_happened() {
    let again = || {
        trace(TraceEvent::ServerStartedAgain {
            job: JobId(1),
            node: "stock".to_owned(),
        })
    };
    let told = "    `stock` started again: what it kept only in memory is gone";
    let shown = |lines: &[LogLine]| story_lines(&story(lines, JobId(1)), &LineTable::default());
    let text = shown(&[started(4, 0, "Count"), again()]);
    assert_eq!(text[1], told);
    let text = shown(&[started(4, 0, "Count"), started(5, 1, "Look"), again()]);
    assert_eq!(text[..2], ["job", told]);
    assert!(shown(&[started(4, 0, "Count")]).len() == 1);
}

#[test]
fn a_job_without_instructions_lists_everything_under_the_job() {
    let lines = vec![
        trace(TraceEvent::Admitted {
            job: JobId(1),
            pid: Pid(0),
        }),
        turn(0),
        denied(0),
        LogLine::Output {
            ts: Ts(3),
            output: Output::AskOperator {
                pid: Pid(0),
                question: "Which file?".to_owned(),
            },
        },
        trace(TraceEvent::LeakBlocked {
            pid: Pid(0),
            tool: "http.get".to_owned(),
            sources: Vec::new(),
        }),
    ];
    let entries = story(&lines, JobId(1));
    assert_eq!(
        kinds(&entries),
        ["turn -", "denied -", "question -", "leak -"]
    );
    assert_eq!(
        story_lines(&entries, &LineTable::default()),
        [
            "job",
            "    turn 3 on local · 1200 tokens · $0.0001",
            "    blocked: fs.write note.txt (out of scope)",
            "    question: Which file?",
            "    leak blocked: http.get",
        ]
    );
}

#[test]
fn the_story_ends_with_the_totals() {
    let lines = vec![
        started(4, 0, "Read"),
        ended(4, 0),
        trace(TraceEvent::ProgramFinished {
            job: JobId(1),
            ok: true,
            output: "Hello, Ana".to_owned(),
            blocked: Vec::new(),
        }),
        trace(TraceEvent::JobAccounted {
            job: JobId(1),
            tokens: 1_200,
            turns: 2,
            calls: 1,
            cost_micros: 300,
        }),
    ];
    let entries = story(&lines, JobId(1));
    assert_eq!(
        entries.last(),
        Some(&Entry::Finished {
            ok: true,
            excerpt: "Hello, Ana".to_owned(),
            tokens: 1_200,
            turns: 2,
            calls: 1,
            cost_micros: 300,
        })
    );
    assert_eq!(
        story_lines(&entries, &LineTable::default()).last().unwrap(),
        "total: done · 1200 tokens · 2 turns · 1 calls · $0.0003 → \"Hello, Ana\""
    );
}

#[test]
fn the_story_prints_no_control_characters() {
    let lines = vec![
        started(4, 0, "Read\x1b[2A"),
        trace(TraceEvent::ScopeDenied {
            pid: Pid(0),
            op: "fs.write".to_owned(),
            target: "n\x1b[Jote".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        }),
    ];
    for line in story_lines(&story(&lines, JobId(1)), &LineTable::default()) {
        assert!(!line.chars().any(char::is_control), "{line:?}");
    }
}

#[test]
fn a_rejected_result_is_listed_under_its_instruction() {
    let lines = vec![
        started(4, 0, "Read"),
        started(9, 1, "Count the lines"),
        trace(TraceEvent::ResultRejected {
            pid: Pid(1),
            attempt: 1,
            problem: "the result must be an integer".to_owned(),
        }),
        ended(4, 0),
    ];
    let entries = story(&lines, JobId(1));
    let text = story_lines(&entries, &LineTable::default());
    let header = text.iter().position(|line| line.starts_with("L9")).unwrap();
    assert_eq!(
        text[header + 1],
        "    repair 1: the result must be an integer"
    );
    assert_eq!(kinds(&entries)[2], "rejected 9");
}

#[test]
fn a_confidential_result_is_told_and_marked() {
    let mut ending = ended(3, 0);
    if let LogLine::Trace {
        event: TraceEvent::InstructionEnded { confidential, .. },
        ..
    } = &mut ending
    {
        *confidential = true;
    }
    let entries = story(&[started(3, 0, "Greet"), ending], JobId(1));
    let told = story_lines(&entries, &LineTable::default()).join("\n");
    assert!(told.contains("→ \"Hello\""), "{told}");
    let value = serde_json::to_value(&entries[0]).unwrap();
    assert_eq!(value["confidential"], json!(true));
}

#[test]
fn an_action_shows_its_call_and_what_the_operator_was_told() {
    let lines = vec![
        started(4, 0, "Read inbox/{file}"),
        run_tool(0, Some("inbox/a.txt")),
        ended(4, 0),
        started(5, 1, "Tell the operator {note}"),
        trace(TraceEvent::OperatorTold {
            job: JobId(1),
            line: 5,
            pid: None,
            text: "it rains\nbring a coat".to_owned(),
            confidential: true,
        }),
        ended(5, 1),
        trace(TraceEvent::OperatorTold {
            job: JobId(2),
            line: 5,
            pid: None,
            text: "another job".to_owned(),
            confidential: true,
        }),
    ];
    let entries = story(&lines, JobId(1));
    assert_eq!(
        entries[3],
        Entry::Told {
            line: Some(5),
            pid: Some(Pid(1)),
            text: "it rains\nbring a coat".to_owned(),
            confidential: true,
        }
    );
    assert_eq!(entries.len(), 4);
    let text = story_lines(&entries, &LineTable::default());
    assert!(text[0].starts_with("L4  ✓ Read inbox/{file}"), "{text:?}");
    assert!(
        text[1].starts_with("    call ") && text[1].ends_with(" inbox/a.txt"),
        "{text:?}"
    );
    assert_eq!(text[3..], ["    told: it rains", "          bring a coat"]);
}

#[test]
fn an_operation_that_the_step_does_not_have_is_listed_under_it() {
    let lines = vec![
        started(4, 0, "Look"),
        trace(TraceEvent::GrantDenied {
            pid: Pid(0),
            op: "mail.send".to_owned(),
            target: String::new(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        }),
        ended(4, 0),
    ];
    let entries = story(&lines, JobId(1));
    assert_eq!(kinds(&entries), ["instruction 4", "ungranted 4"]);
    assert_eq!(
        story_lines(&entries, &LineTable::default())[1],
        "    blocked: mail.send (not declared)"
    );
}

#[test]
fn a_leak_names_the_data_that_nobody_shared() {
    let leak = |sources: &[&str]| {
        let lines = [
            started(4, 0, "Send"),
            trace(TraceEvent::LeakBlocked {
                pid: Pid(0),
                tool: "mail.send".to_owned(),
                sources: sources.iter().map(|name| (*name).to_owned()).collect(),
            }),
        ];
        story_lines(&story(&lines, JobId(1)), &LineTable::default()).remove(1)
    };
    assert_eq!(
        leak(&["reports/", "city"]),
        "    leak blocked: mail.send, no Share covers reports/, city"
    );
    assert_eq!(leak(&[]), "    leak blocked: mail.send");
}

#[test]
fn a_step_that_used_untrusted_data_says_so() {
    for (trust, ending) in [
        (Trust::Untrusted, "$0.0000 · untrusted data"),
        (Trust::Trusted, "$0.0000"),
    ] {
        let mut line = ended(4, 0);
        if let LogLine::Trace {
            event: TraceEvent::InstructionEnded { trust: known, .. },
            ..
        } = &mut line
        {
            *known = trust;
        }
        let entries = story(&[started(4, 0, "Read"), line], JobId(1));
        let text = story_lines(&entries, &LineTable::default()).remove(0);
        assert!(text.ends_with(ending), "{text}");
        let value = serde_json::to_value(&entries[0]).unwrap();
        assert_eq!(value["trust"], json!(trust));
    }
}

fn started_item(pid: u64, number: u32) -> LogLine {
    trace(TraceEvent::InstructionStarted {
        job: JobId(1),
        line: 8,
        pid: Pid(pid),
        text: "Read inbox/{file}".to_owned(),
        item: Some(Item { number, total: 2 }),
    })
}

fn told(pid: Option<u64>, text: &str) -> LogLine {
    trace(TraceEvent::OperatorTold {
        job: JobId(1),
        line: 8,
        pid: pid.map(Pid),
        text: text.to_owned(),
        confidential: false,
    })
}

#[test]
fn every_item_of_a_loop_keeps_what_it_did() {
    let lines = vec![
        started_item(1, 1),
        started_item(2, 2),
        run_tool(1, Some("inbox/a.txt")),
        run_tool(2, Some("inbox/b.txt")),
        ended(8, 2),
        turn(1),
        ended(8, 1),
    ];
    let entries = story(&lines, JobId(1));
    assert_eq!(
        story_lines(&entries, &LineTable::default()),
        [
            "L8  ✓ Read inbox/{file} (item 1 of 2) → \"Hello\" · local · 0.8 s · $0.0000",
            "    call fs.read inbox/a.txt",
            "    turn 3 on local · 1200 tokens · $0.0001",
            "L8  ✓ Read inbox/{file} (item 2 of 2) → \"Hello\" · local · 0.8 s · $0.0000",
            "    call fs.read inbox/b.txt",
        ]
    );
    let value = serde_json::to_value(&entries[0]).unwrap();
    assert_eq!(value["item"], json!({ "number": 1, "total": 2 }));
    let plain = story(&[started(4, 0, "Read")], JobId(1));
    let value = serde_json::to_value(&plain[0]).unwrap();
    assert_eq!(value.get("item"), None);
}

#[test]
fn what_each_item_told_the_operator_stays_with_it() {
    let lines = vec![
        started_item(1, 1),
        started_item(2, 2),
        told(Some(2), "two"),
        told(Some(1), "one"),
        ended(8, 2),
        ended(8, 1),
    ];
    let drawn = story_lines(&story(&lines, JobId(1)), &LineTable::default());
    assert_eq!(drawn[1], "    told: one");
    assert_eq!(drawn[3], "    told: two");
}

#[test]
fn an_older_log_gives_what_was_told_to_the_first_item_that_runs_the_line() {
    let lines = vec![
        started_item(1, 1),
        started_item(2, 2),
        told(None, "one"),
        ended(8, 1),
        told(None, "two"),
        ended(8, 2),
    ];
    let drawn = story_lines(&story(&lines, JobId(1)), &LineTable::default());
    assert_eq!(drawn[1], "    told: one");
    assert_eq!(drawn[3], "    told: two");
}

fn action(target: &str, outcome: Option<ActionOutcome>, left: Option<u32>) -> LogLine {
    let (pid, op, target) = (Pid(1), "game.place".to_owned(), target.to_owned());
    let confidentiality = grusmi_abi::Confidentiality::Public;
    trace(match outcome {
        None => TraceEvent::ActionStarted {
            pid,
            op,
            target,
            left,
            confidentiality,
        },
        Some(outcome) => TraceEvent::ActionEnded {
            pid,
            op,
            target,
            outcome,
            left,
            confidentiality,
        },
    })
}

#[test]
fn the_actions_of_an_agent_are_listed_with_their_result_and_what_was_left() {
    let lines = [
        started(4, 1, "Play"),
        action("cell 1", None, Some(9)),
        run_tool(1, None),
        action("cell 1", Some(ActionOutcome::Done), Some(9)),
        action("cell 1", None, Some(8)),
        run_tool(1, None),
        action("cell 1", Some(ActionOutcome::Refused), Some(8)),
        trace(TraceEvent::GrantDenied {
            pid: Pid(1),
            op: "game.place".to_owned(),
            target: String::new(),
            confidentiality: grusmi_abi::Confidentiality::Public,
        }),
        action("cell 2", Some(ActionOutcome::Blocked), Some(7)),
        action("cell 3", None, None),
        run_tool(1, None),
    ];
    let entries = story(&lines, JobId(1));
    assert_eq!(
        story_lines(&entries, &LineTable::default()),
        [
            "L4  … Play (did not finish)",
            "    action game.place cell 1: done · 9 left",
            "    action game.place cell 1: refused · 8 left",
            "    blocked: game.place (not declared)",
            "    action game.place cell 2: blocked · 7 left",
            "    action game.place cell 3: did not finish",
        ]
    );
    let value = serde_json::to_value(&entries[2]).unwrap();
    assert_eq!(
        value,
        json!({
            "entry": "action",
            "line": 4,
            "pid": 1,
            "tool": "game.place",
            "target": "cell 1",
            "outcome": "refused",
            "left": 8,
        })
    );
}
