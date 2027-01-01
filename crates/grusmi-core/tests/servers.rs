mod support;

use grusmi_abi::{Input, JobId, TraceEvent};
use grusmi_core::{Kernel, Step};
use support::{Setup, finished, job_spec};

fn kernel() -> Kernel {
    Setup::default().build()
}

fn starts(kernel: &mut Kernel, job: u64, node: &str) -> Step {
    kernel.handle(
        support::T0,
        Input::ServerStarted {
            job: JobId(job),
            node: node.to_owned(),
        },
    )
}

fn again(job: u64, node: &str) -> Step {
    Step {
        outputs: Vec::new(),
        trace: vec![TraceEvent::ServerStartedAgain {
            job: JobId(job),
            node: node.to_owned(),
        }],
    }
}

#[test]
fn only_a_server_that_the_job_already_had_started_again() {
    let mut kernel = kernel();
    for job in [1, 2] {
        kernel.handle(support::T0, job_spec(job));
    }
    assert_eq!(starts(&mut kernel, 1, "stock"), Step::default());
    assert_eq!(starts(&mut kernel, 2, "stock"), Step::default());
    assert_eq!(starts(&mut kernel, 1, "papers"), Step::default());
    for _ in 0..2 {
        assert_eq!(starts(&mut kernel, 1, "stock"), again(1, "stock"));
    }
}

#[test]
fn a_server_of_a_job_that_is_over_or_unknown_says_nothing() {
    let mut kernel = kernel();
    kernel.handle(support::T0, job_spec(1));
    starts(&mut kernel, 1, "stock");
    kernel.handle(support::T0, finished(0, 0, 10));
    assert!(kernel.job_end(JobId(1)).is_some());
    assert_eq!(starts(&mut kernel, 1, "stock"), Step::default());
    assert_eq!(starts(&mut kernel, 7, "stock"), Step::default());
}
