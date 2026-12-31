use std::time::{Duration, Instant};

use grusmi_abi::{JobId, JobSpec, LogLine, TraceEvent, to_jsonl};
use grusmi_hal::{Instr, encode_behavior};
use grusmi_lang::{Phrases, compile};
use grusmi_sched::default_registry;
use grusmi_sim::{Workload, replay, run_jobs};

const SMALL: &str = include_str!("../../../workloads/small.toml");
const PROGRAM: &str = "Program names\nInput notes: x, as a list of text\nInput manual: a long text\n\nIf manual is absent:\n  Return manual\nFor each note in {notes}, up to 4 at once, collecting title into titles:\n  Name {note}, into title\nCount {titles}, into count\nReturn count\n";
const BYTES_PER_ITEM: usize = 6_000;

fn workload() -> String {
    SMALL.replace(
        "soft_tokens = 150000, hard_tokens = 200000",
        "soft_tokens = 90000000, hard_tokens = 90000000",
    )
}

fn names(count: usize, manual: usize) -> JobSpec {
    let notes: Vec<String> = (0..count).map(|number| format!("note {number}")).collect();
    let answer = |contains: &str, result: &str| Instr::Answer {
        contains: contains.to_owned(),
        result: result.to_owned(),
        out: 5,
    };
    JobSpec {
        system_prompt: encode_behavior(&[
            answer("Name (variable note)", "a title"),
            answer("Count (variable titles)", "all of them"),
        ]),
        arguments: [
            ("notes".to_owned(), serde_json::to_string(&notes).unwrap()),
            ("manual".to_owned(), "m".repeat(manual)),
        ]
        .into(),
        ..JobSpec::new(compile(PROGRAM, &Phrases::builtin()).unwrap())
    }
}

fn simulated(count: usize, manual: usize) -> (Vec<LogLine>, Duration) {
    let source = workload();
    let workload = Workload::parse(&source).unwrap();
    let started = Instant::now();
    let log = run_jobs(
        &workload,
        &source,
        &default_registry(),
        vec![names(count, manual)],
    )
    .unwrap();
    (log, started.elapsed())
}

fn output(log: &[LogLine]) -> Option<(bool, String)> {
    log.iter().find_map(|line| match line {
        LogLine::Trace {
            event:
                TraceEvent::ProgramFinished {
                    job: JobId(0),
                    ok,
                    output,
                    ..
                },
            ..
        } => Some((*ok, output.clone())),
        _ => None,
    })
}

#[test]
fn a_thousand_items_run_to_the_end_without_copying_what_is_outside() {
    let manual = 2_000_000;
    let (log, elapsed) = simulated(1000, manual);
    eprintln!("1000 items beside {manual} bytes: {elapsed:?}");
    assert_eq!(output(&log), Some((true, "all of them".to_owned())));
    let written = to_jsonl(&log).len();
    assert!(
        written < manual + 1000 * BYTES_PER_ITEM,
        "the log takes {written} bytes"
    );
}

#[test]
fn a_loop_replays_byte_for_byte() {
    let (log, _) = simulated(12, 10);
    assert!(replay(&log, &default_registry()).unwrap() > 0);
}
