mod support;

use grusmi_abi::{Confidentiality, CoreId, Input, Pid, Ts};
use grusmi_core::Kernel;
use serde_json::json;
use support::{Run, Setup, call, completed, core, job_requiring, job_spec, tool_done};

fn kernel() -> Kernel {
    let mut small = core("small", 1);
    small.context_window = 4_000;
    small.max_confidentiality = Confidentiality::Public;
    let mut large = core("large", 1);
    large.features.push(grusmi_abi::Feature::new("vision"));
    Setup {
        cores: vec![small, large],
        ..Setup::default()
    }
    .build()
}

fn withdrawn(run: &mut Run, core: &str) {
    run.step(Input::CoreStatus {
        core: CoreId::new(core),
        online: false,
    });
}

fn stranded(run: &Run, attached: &[&str]) -> Vec<Pid> {
    run.kernel
        .stranded(Ts(run.now), |core| attached.contains(&core.0.as_str()))
}

#[test]
fn a_process_with_another_core_is_not_stranded() {
    let mut run = Run::new(kernel());
    withdrawn(&mut run, "small");
    withdrawn(&mut run, "large");
    run.step(job_spec(0));
    assert_eq!(stranded(&run, &["small"]), []);
    assert_eq!(stranded(&run, &["large"]), []);
    assert_eq!(stranded(&run, &[]), [Pid(0)]);
}

#[test]
fn a_core_that_lacks_a_feature_does_not_help() {
    let mut run = Run::new(kernel());
    withdrawn(&mut run, "large");
    run.step(job_requiring(0, &["vision"]));
    assert_eq!(stranded(&run, &["small"]), [Pid(0)]);
    assert_eq!(stranded(&run, &["large"]), []);
}

#[test]
fn a_core_below_the_label_of_the_process_does_not_help() {
    let mut run = Run::new(kernel());
    run.step(job_spec(0));
    run.call(0, "fs.read", json!({ "path": "a" }));
    withdrawn(&mut run, "large");
    run.step(tool_done(0, &format!("0-{}-0", run.turns[&0])));
    assert_eq!(stranded(&run, &["small"]), [Pid(0)]);
    assert_eq!(stranded(&run, &["small", "large"]), []);
}

#[test]
fn a_context_that_outgrows_the_cores_that_stay_is_stranded() {
    let mut run = Run::new(kernel());
    run.step(job_spec(0));
    withdrawn(&mut run, "large");
    let turn = run.turns[&0];
    let calls = vec![call("c1", "tests.run", json!({}))];
    run.step(completed(0, turn, Some(&"y".repeat(40_000)), calls, 10));
    run.step(tool_done(0, "c1"));
    assert_eq!(stranded(&run, &["small"]), [Pid(0)]);
}

#[test]
fn a_process_that_does_not_need_a_core_yet_is_not_stranded() {
    let mut run = Run::new(kernel());
    run.step(job_spec(0));
    run.call(0, "sys_request_human", json!({ "question": "Go on?" }));
    assert_eq!(stranded(&run, &[]), []);
}
