use std::time::Duration;

use grusmi_abi::control::{JobEvent, JobStatus, JobSummary};
use grusmi_abi::{ActionOutcome, Block, BlockCause, CoreId, Item, JobId, Pid};
use grusmi_cli::{JobView, Redraw, RowState, fitted, plain_line, rich_lines};

fn started(line: u32, pid: u64, text: &str) -> JobEvent {
    JobEvent::InstructionStarted {
        job: JobId(1),
        line,
        pid: Pid(pid),
        text: text.to_owned(),
        item: None,
    }
}

fn ended(line: u32, pid: u64, ok: bool, cost_micros: u64, excerpt: &str) -> JobEvent {
    JobEvent::InstructionEnded {
        job: JobId(1),
        line,
        pid: Pid(pid),
        ok,
        core: Some(CoreId::new("local")),
        elapsed_ms: 800,
        cost_micros,
        excerpt: excerpt.to_owned(),
        confidential: false,
        item: None,
    }
}

fn denied(line: Option<u32>, pid: u64) -> JobEvent {
    JobEvent::ScopeDenied {
        job: JobId(1),
        pid: Pid(pid),
        line,
        op: "fs.write".to_owned(),
        target: "note.txt".to_owned(),
        confidentiality: grusmi_abi::Confidentiality::Public,
        item: None,
    }
}

fn migrated(line: Option<u32>, pid: u64) -> JobEvent {
    JobEvent::Migrated {
        job: JobId(1),
        pid: Pid(pid),
        line,
        from: CoreId::new("cloud"),
        to: CoreId::new("local"),
        item: None,
    }
}

fn view(events: &[JobEvent]) -> JobView {
    let mut view = JobView::new(JobId(1), "notes");
    for event in events {
        view.apply(event);
    }
    view
}

fn lines(view: &JobView, color: bool, width: usize) -> Vec<String> {
    rich_lines(view, 0, Duration::from_secs(12), color, width)
}

fn summary(status: JobStatus) -> JobSummary {
    JobSummary {
        job: JobId(1),
        status,
        failure: None,
        dir: "/state/jobs/1".to_owned(),
        value: None,
        output: None,
        denied: Vec::new(),
        blocked: Vec::new(),
        confidential_failure: false,
    }
}

#[test]
fn a_finished_instruction_shows_check_excerpt_core_and_time() {
    let view = view(&[
        started(9, 1, "Read welcome.txt"),
        ended(9, 1, true, 0, "Hello"),
    ]);
    let row = &lines(&view, false, 120)[1];
    assert!(row.starts_with("  ✓ L9"), "{row}");
    for part in ["Read welcome.txt", "→ \"Hello\"", "local", "0.8 s"] {
        assert!(row.contains(part), "{part} missing in {row}");
    }
}

#[test]
fn an_instruction_without_an_excerpt_shows_no_empty_quotes() {
    let view = view(&[started(9, 1, "Read secrets"), ended(9, 1, true, 0, "")]);
    let row = &lines(&view, false, 120)[1];
    assert!(
        row.contains("Read secrets") && row.contains("local"),
        "{row}"
    );
    assert!(!row.contains('→'), "{row}");
}

#[test]
fn a_running_instruction_shows_the_spinner_frame() {
    let view = view(&[started(9, 1, "Read welcome.txt")]);
    let first = rich_lines(&view, 0, Duration::from_secs(1), false, 80);
    let second = rich_lines(&view, 1, Duration::from_secs(1), false, 80);
    assert!(first[1].starts_with("  ⠋ L9"), "{}", first[1]);
    assert!(second[1].starts_with("  ⠙ L9"), "{}", second[1]);
    assert!(first[0].contains("running"), "{}", first[0]);
}

#[test]
fn a_scope_denial_is_drawn_under_its_instruction() {
    let view = view(&[
        started(9, 1, "Read welcome.txt"),
        started(10, 2, "Write a note"),
        denied(Some(10), 2),
        denied(Some(9), 1),
    ]);
    let drawn = lines(&view, false, 120);
    assert!(drawn[1].contains("L9"));
    assert_eq!(drawn[2], "      blocked: fs.write note.txt (out of scope)");
    assert!(drawn[3].contains("L10"));
    assert_eq!(drawn[4], "      blocked: fs.write note.txt (out of scope)");
}

#[test]
fn a_migration_is_a_dim_line_under_its_instruction() {
    let view = view(&[started(9, 1, "Read welcome.txt"), migrated(Some(9), 1)]);
    let plain = lines(&view, false, 120);
    assert_eq!(plain[2], "      moved to local: confidential data");
    assert!(plain.iter().all(|line| !line.contains('\x1b')));
    let colored = lines(&view, true, 120);
    assert!(
        colored[2].starts_with("\x1b[2m") && colored[2].contains("moved to local"),
        "{:?}",
        colored[2]
    );
}

#[test]
fn running_rows_become_stopped_when_the_job_ends() {
    let mut view = view(&[
        started(9, 1, "Read welcome.txt"),
        started(10, 2, "Write a note"),
        ended(10, 2, false, 0, "exited with code 1: no"),
    ]);
    view.finish(&summary(JobStatus::Failed));
    let states: Vec<RowState> = view.rows().iter().map(|row| row.state).collect();
    assert_eq!(states, [RowState::Stopped, RowState::Failed]);
    let drawn = lines(&view, false, 120);
    assert!(drawn[0].contains("failed"), "{}", drawn[0]);
    assert!(drawn[2].starts_with("  ✗ L10"), "{}", drawn[2]);
}

#[test]
fn the_header_sums_the_cost_of_the_instructions() {
    let view = view(&[
        started(9, 1, "Read"),
        ended(9, 1, true, 100, "a"),
        started(10, 2, "Write"),
        ended(10, 2, true, 200, "b"),
    ]);
    assert_eq!(view.cost_micros(), 300);
    assert_eq!(
        lines(&view, false, 120)[0],
        "notes  ·  job 1  ·  running  ·  12 s  ·  $0.0003"
    );
}

#[test]
fn lines_are_cut_to_the_width() {
    let view = view(&[
        started(9, 1, &"a very long instruction text ".repeat(5)),
        denied(Some(9), 1),
        migrated(Some(9), 1),
    ]);
    for color in [false, true] {
        for line in lines(&view, color, 20) {
            let visible: String = strip(&line);
            assert!(visible.chars().count() <= 20, "{visible:?}");
        }
    }
}

fn strip(line: &str) -> String {
    let mut visible = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            visible.push(c);
        }
    }
    visible
}

#[test]
fn plain_lines_have_no_escape_sequences() {
    let cases = [
        (
            started(9, 1, "Read welcome.txt"),
            "L9 started  Read welcome.txt",
        ),
        (
            JobEvent::InstructionEnded {
                job: JobId(1),
                line: 9,
                pid: Pid(1),
                ok: true,
                core: Some(CoreId::new("cloud")),
                elapsed_ms: 2_400,
                cost_micros: 100,
                excerpt: "Hello, Ana…".to_owned(),
                confidential: false,
                item: None,
            },
            "L9 done     → \"Hello, Ana…\" · cloud · 2.4 s · $0.0001",
        ),
        (
            ended(9, 1, false, 0, "exited with code 1: no"),
            "L9 failed   → \"exited with code 1: no\" · local · 0.8 s · $0.0000",
        ),
        (
            ended(9, 1, true, 0, ""),
            "L9 done     local · 0.8 s · $0.0000",
        ),
        (
            denied(Some(9), 1),
            "L9 blocked  fs.write note.txt (out of scope)",
        ),
        (
            denied(None, 1),
            "job blocked  fs.write note.txt (out of scope)",
        ),
        (
            migrated(Some(9), 1),
            "L9 moved    cloud → local: confidential data",
        ),
        (
            JobEvent::TurnStarted {
                job: JobId(1),
                core: CoreId::new("cloud"),
            },
            "turn started on cloud",
        ),
    ];
    for (event, expected) in cases {
        let line = plain_line(&event);
        assert!(!line.contains('\x1b'), "{line:?}");
        assert_eq!(line, expected);
    }
}

#[test]
fn redraw_moves_up_only_the_lines_it_wrote() {
    let mut buffer = Vec::new();
    {
        let mut redraw = Redraw::new(&mut buffer);
        redraw
            .draw(&["one".to_owned(), "two".to_owned(), "three".to_owned()])
            .unwrap();
    }
    assert_eq!(
        String::from_utf8(buffer.clone()).unwrap(),
        "one\ntwo\nthree\n"
    );
    let mut second = Vec::new();
    {
        let mut redraw = Redraw::new(&mut second);
        redraw
            .draw(&["a".to_owned(), "b".to_owned(), "c".to_owned()])
            .unwrap();
        let before = redraw.written();
        redraw.draw(&["d".to_owned()]).unwrap();
        redraw.keep().unwrap();
        redraw.draw(&["e".to_owned()]).unwrap();
        assert!(before > 0);
    }
    let text = String::from_utf8(second).unwrap();
    assert_eq!(text, "a\nb\nc\n\x1b[3F\x1b[Jd\ne\n");
}

#[test]
fn a_question_shows_the_command_that_answers_it() {
    let view = view(&[
        started(9, 1, "Ask"),
        JobEvent::Question {
            job: JobId(1),
            pid: Pid(2),
            item: None,
            question: "Which file?".to_owned(),
            public_only: false,
        },
    ]);
    let drawn = lines(&view, false, 70);
    let asked = drawn
        .iter()
        .position(|line| line == "  job 1 (notes) asks: Which file?")
        .unwrap();
    let id = grusmi_abi::inbox::question_id(JobId(1), Pid(2), "Which file?");
    assert_eq!(
        drawn[asked + 1],
        format!("      answer with: grusmi inbox answer {id} <text>")
    );
}

#[test]
fn control_characters_from_the_job_never_reach_the_terminal() {
    let hostile = [
        started(9, 1, "Read\x1b[3A it"),
        JobEvent::InstructionEnded {
            job: JobId(1),
            line: 9,
            pid: Pid(1),
            ok: true,
            core: Some(CoreId::new("local")),
            elapsed_ms: 800,
            cost_micros: 0,
            excerpt: "x\x1b[2Ay\x08".to_owned(),
            confidential: false,
            item: None,
        },
        JobEvent::ScopeDenied {
            job: JobId(1),
            pid: Pid(1),
            line: Some(9),
            op: "fs.write".to_owned(),
            target: "n\x1b[Jote".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
            item: None,
        },
        JobEvent::Question {
            job: JobId(1),
            pid: Pid(2),
            item: None,
            question: "why\x1b[1F?".to_owned(),
            public_only: false,
        },
        started(4, 2, "Play"),
        begun("game\x1b[2A", "cell\x1b[Jote", None),
        over("other\x1b[2A", "\x08", ActionOutcome::Blocked, None),
    ];
    let view = view(&hostile);
    for color in [false, true] {
        for line in lines(&view, color, 120) {
            let foreign = line
                .replace("\x1b[0m", "")
                .replace("\x1b[2m", "")
                .replace("\x1b[31m", "")
                .replace("\x1b[32m", "")
                .replace("\x1b[33m", "");
            assert!(!foreign.chars().any(char::is_control), "{line:?}");
        }
    }
    for event in &hostile {
        let line = plain_line(event);
        assert!(!line.chars().any(char::is_control), "{line:?}");
    }
}

#[test]
fn a_job_without_instructions_shows_its_latest_activity() {
    let view = view(&[
        JobEvent::TurnStarted {
            job: JobId(1),
            core: CoreId::new("cloud"),
        },
        JobEvent::ToolStarted {
            job: JobId(1),
            tool: "tests_run".to_owned(),
        },
    ]);
    let drawn = lines(&view, false, 120);
    assert_eq!(drawn.len(), 2, "{drawn:?}");
    assert_eq!(drawn[1], "  tool tests_run started");
    let with_rows = self::view(&[
        started(9, 1, "Read"),
        JobEvent::ToolStarted {
            job: JobId(1),
            tool: "fs.read".to_owned(),
        },
    ]);
    assert!(
        lines(&with_rows, false, 120)
            .iter()
            .all(|line| !line.contains("tool fs.read"))
    );
}

fn numbered(count: usize) -> Vec<String> {
    (0..count).map(|line| format!("line {line}")).collect()
}

#[test]
fn a_view_taller_than_the_terminal_is_cut() {
    assert_eq!(
        fitted(numbered(10), 6),
        ["line 0", "  … 6 more lines", "line 7", "line 8", "line 9"]
    );
    assert_eq!(fitted(numbered(5), 6), numbered(5));
    assert_eq!(fitted(numbered(6), 6).len(), 5);
    for height in 0..12 {
        let drawn = fitted(numbered(30), height);
        assert!(!drawn.is_empty(), "{height}");
        assert!(drawn.len() <= height.saturating_sub(1).max(1), "{height}");
        assert_eq!(drawn[0], "line 0");
    }
}

#[test]
fn an_answered_question_leaves_the_view() {
    let question = JobEvent::Question {
        job: JobId(1),
        pid: Pid(2),
        item: None,
        question: "Which file?".to_owned(),
        public_only: false,
    };
    let mut view = view(&[started(9, 1, "Ask"), question]);
    view.answered(&grusmi_abi::inbox::question_id(
        JobId(1),
        Pid(2),
        "Which file?",
    ));
    assert!(
        lines(&view, false, 120)
            .iter()
            .all(|line| !line.contains("Which file?"))
    );
}

#[test]
fn a_question_resolved_elsewhere_leaves_every_view() {
    let id = grusmi_abi::inbox::question_id(JobId(1), Pid(2), "Which file?");
    let resolved = JobEvent::Resolved {
        job: JobId(1),
        id: id.clone(),
    };
    let question = JobEvent::Question {
        job: JobId(1),
        pid: Pid(2),
        item: None,
        question: "Which file?".to_owned(),
        public_only: false,
    };
    let asked = view(&[started(9, 1, "Ask"), question.clone()]);
    assert!(lines(&asked, false, 120).join("\n").contains("Which file?"));
    let answered = view(&[started(9, 1, "Ask"), question, resolved.clone()]);
    assert_eq!(lines(&answered, false, 120).len(), 2);
    assert_eq!(
        plain_line(&resolved),
        format!("{id} no longer waits for an answer")
    );
}

fn leaked(line: Option<u32>, pid: u64) -> JobEvent {
    JobEvent::Blocked {
        job: JobId(1),
        pid: Pid(pid),
        line,
        block: Block {
            op: "http.get".to_owned(),
            target: String::new(),
            cause: BlockCause::Leak,
        },
        confidentiality: grusmi_abi::Confidentiality::Public,
        item: None,
    }
}

#[test]
fn a_leak_is_drawn_and_printed_with_its_cause() {
    let view = view(&[started(9, 1, "Fetch it"), leaked(Some(9), 1)]);
    assert_eq!(
        lines(&view, false, 120)[2],
        "      blocked: http.get (confidential data)"
    );
    assert_eq!(
        plain_line(&leaked(Some(9), 1)),
        "L9 blocked  http.get (confidential data)"
    );
}

#[test]
fn a_server_that_started_again_is_told_while_the_job_goes_on() {
    let again = JobEvent::ServerStartedAgain {
        job: JobId(1),
        node: "stock".to_owned(),
    };
    let told = "`stock` started again: what it kept only in memory is gone";
    let view = view(&[started(9, 1, "Count"), again.clone()]);
    assert_eq!(lines(&view, false, 120)[1], format!("  {told}"));
    assert_eq!(plain_line(&again), format!("job server   {told}"));
}

fn told(line: u32, text: &str) -> JobEvent {
    JobEvent::Told {
        job: JobId(1),
        line,
        pid: None,
        item: None,
        text: text.to_owned(),
        confidential: true,
    }
}

#[test]
fn what_the_operator_is_told_is_shown_whole_under_its_line() {
    let long = "a".repeat(30);
    let view = view(&[
        started(8, 1, "Tell the operator {report}"),
        told(8, &format!("sales fell\n{long}\x1b[2J")),
        ended(8, 1, true, 0, ""),
    ]);
    let shown = lines(&view, false, 32);
    assert_eq!(
        shown[2..],
        [
            "      told: sales fell".to_owned(),
            format!("            {}", "a".repeat(20)),
            format!("            {} [2J", "a".repeat(10)),
        ]
    );
}

#[test]
fn a_plain_message_cannot_pass_for_another_line() {
    assert_eq!(
        plain_line(&told(8, "it rains\nL9 done     fake\x1b[2J")),
        "L8 told     it rains\n            L9 done     fake [2J"
    );
}

fn looped(done: u32, total: u32) -> JobEvent {
    JobEvent::LoopAdvanced {
        job: JobId(1),
        line: 7,
        text: "For each file in {files}".to_owned(),
        done,
        total,
    }
}

fn started_item(line: u32, pid: u64, number: u32) -> JobEvent {
    JobEvent::InstructionStarted {
        job: JobId(1),
        line,
        pid: Pid(pid),
        text: "Name {file}".to_owned(),
        item: Some(Item { number, total: 12 }),
    }
}

#[test]
fn a_loop_shows_how_many_items_are_done_in_one_row_for_each_line() {
    let mut events = vec![started(6, 0, "List them"), ended(6, 0, true, 0, "a")];
    events.push(looped(0, 12));
    for number in 1..=4 {
        events.push(started_item(8, u64::from(number), number));
        events.push(ended(8, u64::from(number), true, 1_000_000, "a title"));
        events.push(looped(number, 12));
    }
    events.push(started_item(8, 5, 5));
    let mut view = view(&events);
    let drawn = lines(&view, false, 120);
    assert_eq!(drawn.len(), 4, "{drawn:#?}");
    assert!(drawn[0].contains("$4.0000"), "{}", drawn[0]);
    assert!(
        drawn[2].starts_with("  ⠋ L7") && drawn[2].contains("For each file in {files}"),
        "{}",
        drawn[2]
    );
    assert!(drawn[2].ends_with("4 of 12"), "{}", drawn[2]);
    assert!(
        drawn[3].starts_with("  ⠋ L8") && drawn[3].contains("Name {file}"),
        "{}",
        drawn[3]
    );
    view.finish(&summary(JobStatus::Failed));
    let drawn = lines(&view, false, 120);
    assert!(
        drawn[2].starts_with("  ■ L7") && drawn[2].ends_with("4 of 12"),
        "{}",
        drawn[2]
    );
}

#[test]
fn a_loop_ends_when_every_item_is_done() {
    for total in [0, 2] {
        let drawn = lines(&view(&[looped(0, total), looped(total, total)]), false, 120);
        assert!(drawn[1].starts_with("  ✓ L7"), "{}", drawn[1]);
        assert!(
            drawn[1].ends_with(&format!("{total} of {total}")),
            "{}",
            drawn[1]
        );
    }
}

#[test]
fn what_happens_to_any_item_is_drawn_under_its_line() {
    let view = view(&[
        looped(0, 12),
        started_item(8, 1, 1),
        started_item(8, 2, 2),
        denied(Some(8), 1),
        migrated(Some(8), 2),
        ended(8, 1, true, 0, "one"),
    ]);
    assert_eq!(view.rows()[1].state, RowState::Running);
    let drawn = lines(&view, false, 120);
    assert_eq!(drawn[3], "      blocked: fs.write note.txt (out of scope)");
    assert_eq!(drawn[4], "      moved to local: confidential data");
}

#[test]
fn a_line_whose_item_failed_stays_failed() {
    let view = view(&[
        looped(0, 12),
        started_item(8, 1, 1),
        started_item(8, 2, 2),
        ended(8, 2, false, 0, "no"),
        ended(8, 1, false, 0, "killed"),
    ]);
    assert_eq!(view.rows()[1].state, RowState::Failed);
    assert_eq!(view.rows()[1].excerpt, "no");
}

#[test]
fn a_turn_beside_a_loop_marks_the_core_of_the_only_running_line() {
    let turn = JobEvent::TurnStarted {
        job: JobId(1),
        core: CoreId::new("local"),
    };
    let view = view(&[looped(0, 12), started_item(8, 1, 1), turn]);
    assert_eq!(view.rows()[1].core, Some(CoreId::new("local")));
    assert_eq!(view.rows()[0].core, None);
}

#[test]
fn plain_lines_name_the_item_and_the_progress() {
    assert_eq!(plain_line(&looped(4, 12)), "L7 repeats  4 of 12");
    assert_eq!(
        plain_line(&started_item(8, 5, 5)),
        "L8 started  item 5 of 12: Name {file}"
    );
}

fn begun(op: &str, target: &str, left: Option<u32>) -> JobEvent {
    JobEvent::ActionStarted {
        job: JobId(1),
        pid: Pid(2),
        line: Some(4),
        op: op.to_owned(),
        target: target.to_owned(),
        left,
        confidentiality: grusmi_abi::Confidentiality::Public,
        item: None,
    }
}

fn over(op: &str, target: &str, outcome: ActionOutcome, left: Option<u32>) -> JobEvent {
    JobEvent::ActionEnded {
        job: JobId(1),
        pid: Pid(2),
        line: Some(4),
        op: op.to_owned(),
        target: target.to_owned(),
        outcome,
        left,
        confidentiality: grusmi_abi::Confidentiality::Public,
        item: None,
    }
}

fn move_of(cell: u32, outcome: ActionOutcome) -> [JobEvent; 2] {
    let target = format!("cell {cell}");
    let left = Some(20 - cell);
    [
        begun("game.place", &target, left),
        over("game.place", &target, outcome, left),
    ]
}

#[test]
fn an_agent_shows_what_it_does_now_and_what_it_has_left() {
    let view = view(&[
        started(4, 2, "Play"),
        begun("game.look", "", Some(19)),
        over("game.look", "", ActionOutcome::Done, Some(19)),
        begun("game.place", "cell 5", Some(18)),
        over("game.place", "cell 5", ActionOutcome::Refused, Some(18)),
        over("game.start", "", ActionOutcome::Blocked, Some(17)),
        begun("game.place", "cell 4", Some(16)),
    ]);
    assert_eq!(
        lines(&view, false, 120)[2..],
        [
            "      4 actions, 16 left, 1 refused, 1 blocked",
            "      ✗ game.place cell 5: refused",
            "      ✗ game.start: blocked",
            "      ⠋ game.place cell 4",
        ]
    );
    let next = rich_lines(&view, 1, Duration::from_secs(12), true, 120);
    assert_eq!(next[5], "      \x1b[33m⠙\x1b[0m game.place cell 4");
}

#[test]
fn the_agents_of_a_loop_count_their_actions_together_and_say_nothing_of_what_is_left() {
    let mut events = Vec::new();
    for number in 1..=2 {
        events.push(started_item(4, 2, number));
        events.extend(move_of(number, ActionOutcome::Done));
    }
    let drawn = lines(&view(&events), false, 120);
    assert_eq!(drawn[2], "      2 actions", "{drawn:#?}");
}

#[test]
fn a_long_agent_takes_no_more_lines_than_a_short_one() {
    let mut events = vec![started(4, 2, "Play")];
    events.extend((1..=9).flat_map(|cell| move_of(cell, ActionOutcome::Done)));
    let mut view = view(&events);
    let drawn = lines(&view, false, 120);
    assert_eq!(drawn.len(), 2 + 1 + 3, "{drawn:#?}");
    assert_eq!(drawn[2], "      9 actions, 11 left");
    assert_eq!(drawn[5], "      ✓ game.place cell 9");
    view.apply(&ended(4, 2, true, 0, "won"));
    let drawn = lines(&view, false, 120);
    assert_eq!(drawn[2..], ["      9 actions, 11 left"]);
}

#[test]
fn an_agent_without_a_number_of_actions_only_counts_them() {
    let view = view(&[started(4, 2, "Look"), begun("game.look", "", None)]);
    assert_eq!(lines(&view, false, 120)[2], "      1 action");
}

#[test]
fn equal_actions_that_run_at_once_end_one_by_one() {
    let view = view(&[
        started(4, 2, "Look"),
        begun("game.look", "", Some(1)),
        begun("game.look", "", Some(0)),
        over("game.look", "", ActionOutcome::Done, Some(0)),
    ]);
    assert_eq!(
        lines(&view, false, 120)[2..],
        [
            "      2 actions, 0 left",
            "      ✓ game.look",
            "      ⠋ game.look"
        ]
    );
}

#[test]
fn a_stopped_agent_shows_no_action_as_running() {
    let mut view = view(&[started(4, 2, "Look"), begun("game.look", "", Some(1))]);
    view.finish(&summary(JobStatus::Killed));
    assert_eq!(lines(&view, false, 120)[2..], ["      1 action, 1 left"]);
}

#[test]
fn the_same_block_many_times_is_drawn_once() {
    let mut events = vec![started(9, 1, "Read")];
    events.extend(vec![denied(Some(9), 1); 30]);
    let drawn = lines(&view(&events), false, 120);
    assert_eq!(
        drawn[2..],
        ["      blocked: fs.write note.txt (out of scope)"]
    );
}

#[test]
fn many_different_blocks_are_cut() {
    let mut events = vec![started(9, 1, "Read")];
    events.extend((0..8).map(|index| JobEvent::ScopeDenied {
        job: JobId(1),
        pid: Pid(1),
        line: Some(9),
        op: "fs.write".to_owned(),
        target: format!("{index}.txt"),
        confidentiality: grusmi_abi::Confidentiality::Public,
        item: None,
    }));
    let drawn = lines(&view(&events), false, 120);
    assert_eq!(drawn.len(), 2 + 5 + 1, "{drawn:#?}");
    assert_eq!(drawn[7], "      3 more: grusmi job trace 1");
}

#[test]
fn a_line_per_action_is_enough_without_a_terminal() {
    let mut view = JobView::new(JobId(1), "game");
    let turn = JobEvent::TurnStarted {
        job: JobId(1),
        core: CoreId::new("local"),
    };
    let events = [
        started(4, 2, "Play"),
        turn.clone(),
        begun("game.look", "", Some(19)),
        over("game.look", "", ActionOutcome::Done, Some(19)),
        turn.clone(),
        begun("game.place", "cell 5", Some(18)),
        over("game.place", "cell 5", ActionOutcome::Refused, Some(18)),
        turn.clone(),
        over("game.start", "", ActionOutcome::Blocked, Some(17)),
        ended(4, 2, true, 0, "won"),
        turn,
    ];
    let mut told = Vec::new();
    for event in &events {
        view.apply(event);
        told.extend(view.plain(event));
    }
    assert_eq!(
        told,
        [
            "L4 started  Play",
            "turn started on local",
            "L4 action   game.look · 19 left",
            "L4 action   game.place cell 5 · 18 left",
            "L4 refused  game.place cell 5",
            "L4 done     → \"won\" · local · 0.8 s · $0.0000",
            "turn started on local",
        ]
    );
}
