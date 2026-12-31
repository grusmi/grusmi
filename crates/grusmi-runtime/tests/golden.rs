use std::fs;
use std::path::Path;

use grusmi_abi::{LogLine, TraceEvent, from_jsonl};
use grusmi_runtime::{External, WalConfig, build_devices};
use grusmi_sched::default_registry;
use grusmi_sim::replay_with;
use tempfile::TempDir;

const REFERENCE_ROOT: &str = "/reference";

fn reference(name: &str) -> Vec<LogLine> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/wal")
        .join(name);
    from_jsonl(&fs::read_to_string(&path).unwrap()).unwrap()
}

#[test]
fn the_reference_program_log_still_replays() {
    let log = reference("daemon-program.jsonl");
    let Some(LogLine::Header { workload, .. }) = log.first() else {
        panic!("no header");
    };
    let root = TempDir::new().unwrap();
    let workload = workload.replace(REFERENCE_ROOT, root.path().to_str().unwrap());
    let config = WalConfig::from_toml(&workload).unwrap();
    let devices = build_devices(&config.nodes, &External::default()).unwrap();
    let kernel = config
        .build_kernel_with_devices(&default_registry(), &devices)
        .unwrap();
    let inputs = log
        .iter()
        .filter(|line| matches!(line, LogLine::Input { .. }))
        .count();
    assert_eq!(replay_with(&log, kernel), Ok(inputs));
    assert!(log.iter().any(|line| matches!(
        line,
        LogLine::Trace {
            event: TraceEvent::Cloned { .. },
            ..
        }
    )));
    assert!(
        log.iter()
            .any(|line| matches!(line, LogLine::Invoked { .. }))
    );
}
