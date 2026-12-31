use grusmi_sched::default_registry;
use grusmi_sim::{Summary, Workload, run, summarize};

const BLOCKED_OPERATORS: &str = include_str!("../../../workloads/blocked-operators.toml");
const SLOW_TOOLS: &str = include_str!("../../../workloads/slow-tools.toml");

fn summary(source: &str) -> Summary {
    let workload = Workload::parse(source).unwrap();
    summarize(&run(&workload, source, &default_registry()).unwrap())
}

#[test]
fn counting_blocked_processes_lowers_throughput() {
    let free = summary(BLOCKED_OPERATORS);
    let held =
        summary(&BLOCKED_OPERATORS.replace("counts_blocked = false", "counts_blocked = true"));
    assert_eq!(free.jobs_done, 24);
    assert_eq!(held.jobs_done, 24);
    assert!(
        free.throughput_per_hour > held.throughput_per_hour,
        "{} vs {}",
        free.throughput_per_hour,
        held.throughput_per_hour
    );
    insta::assert_snapshot!(format!(
        "{}\n{}\n{}",
        Summary::CSV_HEADER,
        free.csv_row(),
        held.csv_row()
    ));
}

#[test]
fn a_model_serves_other_jobs_while_the_tools_run() {
    let released = summary(SLOW_TOOLS);
    let held = summary(&SLOW_TOOLS.replace("counts_blocked = false", "counts_blocked = true"));
    assert_eq!((released.jobs_done, held.jobs_done), (24, 24));
    println!(
        "{}\n{}\n{}",
        Summary::CSV_HEADER,
        held.csv_row(),
        released.csv_row()
    );
    assert!(held.core_occupancy < 0.2, "{}", held.core_occupancy);
    assert!(released.core_occupancy > 0.6, "{}", released.core_occupancy);
    assert!(released.throughput_per_hour > 3.0 * held.throughput_per_hour);
}
