use std::fs;
use std::path::{Path, PathBuf};

use grusmi_bench::{metrics_file, parse_seeds, replay_file, run_seeds};

fn small() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workloads/small.toml");
    fs::read_to_string(path).unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("grusmi-bench-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[test]
fn parses_seed_ranges() {
    assert_eq!(parse_seeds("7"), Ok(vec![7]));
    assert_eq!(parse_seeds("1..3"), Ok(vec![1, 2, 3]));
    assert!(parse_seeds("5..1").is_err());
    assert!(parse_seeds("a..3").is_err());
    assert!(parse_seeds("").is_err());
}

#[test]
fn runs_several_seeds_and_writes_logs_and_a_summary() {
    let out = scratch("run");
    let summaries = run_seeds(&small(), &[3, 1, 2], &out).unwrap();
    assert_eq!(
        summaries
            .iter()
            .map(|summary| summary.seed)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    let csv = fs::read_to_string(out.join("summary.csv")).unwrap();
    let rows: Vec<&str> = csv.lines().collect();
    assert_eq!(rows.len(), 4);
    assert!(rows[1].starts_with("1,"));
    assert!(out.join("seed-2.jsonl").exists());
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn replays_and_summarizes_a_written_log() {
    let out = scratch("replay");
    run_seeds(&small(), &[5], &out).unwrap();
    let log = out.join("seed-5.jsonl");
    assert!(replay_file(&log).unwrap() > 0);
    let metrics = metrics_file(&log).unwrap();
    assert!(metrics.lines().nth(1).unwrap().starts_with("5,"));
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn reports_missing_files_as_errors() {
    assert!(replay_file(Path::new("/nonexistent/grusmi.jsonl")).is_err());
    assert!(run_seeds("not toml", &[1], &scratch("bad")).is_err());
}
