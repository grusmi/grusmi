mod support;

use std::collections::BTreeMap;

use grusmi_abi::{
    CoreId, DomainId, FailReason, Feature, Input, JobId, JobSpec, Output, Pid, ProcessState,
    RunPhase, TraceEvent, Ts, TurnId,
};
use grusmi_core::{Dispatch, DispatchView, DomainSetup, Kernel, Policies, ToolInfo};
use support::{
    FirstCore, FirstDomain, NeverSwap, Oldest, Setup, T0, TakeAll, compile, config, core,
    invocations, job_requiring, job_spec, policies, submitted,
};

#[test]
fn admits_up_to_multiprogramming_and_queues_the_rest() {
    let mut kernel = Setup {
        multiprogramming: 2,
        ..Setup::default()
    }
    .build();
    let mut invoked = Vec::new();
    for job in 0..3 {
        invoked.extend(invocations(&kernel.handle(T0, job_spec(job))));
    }
    assert_eq!(kernel.queued_jobs(), 1);
    assert_eq!(invoked, vec![(Pid(0), TurnId(0), CoreId::new("c1"))]);
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Running(RunPhase::Calling {
            core: CoreId::new("c1")
        }))
    );
    assert_eq!(kernel.process_state(Pid(1)), Some(ProcessState::Ready));
    assert_eq!(kernel.process_state(Pid(2)), None);
}

#[test]
fn fails_processes_whose_requirements_no_core_meets() {
    let mut kernel = Setup::default().build();
    let step = kernel.handle(T0, job_requiring(0, &["vision"]));
    assert_eq!(
        kernel.process_state(Pid(0)),
        Some(ProcessState::Failed(FailReason::NoCapableCore))
    );
    assert!(step.trace.contains(&TraceEvent::JobFinished {
        job: JobId(0),
        pid: Pid(0),
        ok: false
    }));
    assert!(invocations(&step).is_empty());
    assert_eq!(kernel.live_processes(), 0);
}

#[test]
fn requests_carry_history_syscalls_and_tools() {
    let mut kernel = Setup::default().build();
    let step = kernel.handle(T0, job_spec(0));
    let Some(Output::InvokeCpu { request, .. }) = step.outputs.first() else {
        panic!("expected an invocation");
    };
    let names: Vec<&str> = request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "sys_exit",
            "sys_request_human",
            "sys_acquire",
            "sys_release",
            "sys_clone",
            "sys_wait",
            "sys_pipe",
            "sys_close",
            "sys_send",
            "sys_recv",
            "sys_mem_write",
            "fs.read",
            "fs.write",
            "http.get",
            "tests.run"
        ]
    );
    assert_eq!(request.messages.len(), 2);
}

#[test]
fn spreads_turns_across_free_cores() {
    let mut kernel = Setup {
        cores: vec![core("c1", 1), core("c2", 1)],
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
    let step = kernel.handle(T0, job_spec(1));
    assert_eq!(
        invocations(&step),
        vec![(Pid(1), TurnId(1), CoreId::new("c2"))]
    );
    assert_eq!(kernel.core_in_flight(&CoreId::new("c2")), Some(1));
}

#[test]
fn processes_land_in_a_domain_whose_cores_can_run_them() {
    let mut vision = core("v1", 1);
    vision.features.push(Feature::new("vision"));
    let domain = |id: &str, core: &str| DomainSetup {
        id: DomainId::new(id),
        cores: vec![CoreId::new(core)],
        dispatch: Box::new(Oldest(1)),
        placement: Box::new(FirstCore),
    };
    let policies = Policies {
        admission: Box::new(TakeAll),
        swapper: Box::new(NeverSwap),
        domain_select: Box::new(FirstDomain),
        domains: vec![domain("text", "c1"), domain("vision", "v1")],
        pager: Box::new(grusmi_core::LruPager),
    };
    let mut kernel = Kernel::new(config(4, false, vec![core("c1", 1), vision]), policies).unwrap();
    let step = kernel.handle(T0, job_requiring(0, &["vision"]));
    assert!(step.trace.contains(&TraceEvent::DomainAssigned {
        pid: Pid(0),
        domain: DomainId::new("vision")
    }));
    assert_eq!(
        invocations(&step),
        vec![(Pid(0), TurnId(0), CoreId::new("v1"))]
    );
    let step = kernel.handle(T0, job_spec(1));
    assert!(step.trace.contains(&TraceEvent::DomainAssigned {
        pid: Pid(1),
        domain: DomainId::new("text")
    }));
}

#[test]
fn rejects_inconsistent_configurations() {
    assert!(
        Setup {
            multiprogramming: 0,
            ..Setup::default()
        }
        .try_build()
        .is_err()
    );
    let two_cores = config(1, false, vec![core("c1", 1), core("c2", 1)]);
    let error = Kernel::new(
        two_cores,
        policies(
            vec![CoreId::new("c1")],
            Box::new(NeverSwap),
            Box::new(Oldest(1)),
        ),
    )
    .err()
    .unwrap();
    assert!(error.contains("core `c2` belongs to no domain"), "{error}");
    let mut reserved = config(1, false, vec![core("c1", 1)]);
    reserved.tools.push(ToolInfo {
        name: "sys_hack".to_owned(),
        description: String::new(),
        parameters: serde_json::json!({ "type": "object" }),
        confidentiality: grusmi_abi::Confidentiality::Public,
        exports: false,
        effects: false,
        ceiling: grusmi_abi::Confidentiality::Confidential,
        class: grusmi_abi::device::OpClass::Observe,
        destinations: Vec::new(),
        lists_a_folder: false,
    });
    let error = Kernel::new(
        reserved,
        policies(
            vec![CoreId::new("c1")],
            Box::new(NeverSwap),
            Box::new(Oldest(1)),
        ),
    )
    .err()
    .unwrap();
    assert!(error.contains("reserved sys_ prefix"), "{error}");
}

struct Rogue;

impl Dispatch for Rogue {
    fn pick(&mut self, _view: &DispatchView) -> Option<Pid> {
        Some(Pid(99))
    }

    fn quantum_turns(&self) -> u32 {
        1
    }
}

#[test]
#[should_panic(expected = "dispatch policy picked an process that is not eligible")]
fn invalid_dispatch_decisions_panic() {
    let mut kernel = Setup {
        dispatch: Box::new(Rogue),
        ..Setup::default()
    }
    .build();
    kernel.handle(T0, job_spec(0));
}

const PARALLEL: &str = "Program p\nInput notes: x, as a list of text\n\nFor each note in {notes}, up to 2 at once, collecting title into titles:\n  Name {note}, into title\nReturn titles\n";

fn looping(id: u64) -> Input {
    let notes = "[\"a\",\"b\",\"c\"]".to_owned();
    let job_spec = JobSpec {
        arguments: BTreeMap::from([("notes".to_owned(), notes)]),
        ..JobSpec::new(compile(PARALLEL).unwrap())
    };
    submitted(id, job_spec)
}

#[test]
fn a_loop_admitted_first_leaves_no_place_for_the_next_job() {
    let mut kernel = Setup {
        multiprogramming: 2,
        ..Setup::default()
    }
    .build();
    for id in 0..3 {
        kernel.handle(T0, looping(id));
        kernel.check_invariants().unwrap();
    }
    assert_eq!(kernel.queued_jobs(), 2);
    kernel.handle(Ts(10), Input::KillJob { job: JobId(0) });
    assert_eq!(kernel.check_invariants(), Ok(()));
    assert_eq!(kernel.queued_jobs(), 1);
}
