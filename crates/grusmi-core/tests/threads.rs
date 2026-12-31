mod support;

use grusmi_abi::{FailReason, Input, JobId, Pid, ProcessState, Ts};
use support::{Setup, T0, job_spec};

#[test]
fn kernels_move_to_another_thread() {
    let mut kernel = Setup::default().build();
    kernel.handle(T0, job_spec(0));
    let moved = std::thread::spawn(move || {
        kernel.handle(Ts(5), Input::KillJob { job: JobId(0) });
        kernel.process_state(Pid(0))
    });
    assert_eq!(
        moved.join().unwrap(),
        Some(ProcessState::Failed(FailReason::Killed))
    );
}
