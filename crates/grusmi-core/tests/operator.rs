mod support;

use grusmi_abi::{
    Confidentiality, CoreId, ExternalEvent, FailReason, Input, JobId, JobSpec, Output, Pid,
    ProcessState, SYS_REQUEST_HUMAN, TraceEvent,
};
use grusmi_core::Step;
use serde_json::json;
use support::compile;
use support::{Run, Setup, invocations};

const SOURCE: &str = "Program p\nCan sys_request_human, http.get on api.example.com\n\nConsult and fetch, into result\nReturn result\n";

fn asking_on(levels: &[(&str, Confidentiality)]) -> Run {
    let cores = levels
        .iter()
        .map(|(name, level)| grusmi_abi::CoreSpec {
            max_confidentiality: *level,
            ..support::core(name, 4)
        })
        .collect();
    let mut run = Run::new(
        Setup {
            cores,
            ..Setup::default()
        }
        .build(),
    );
    run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(JobSpec::new(compile(SOURCE).unwrap())),
    });
    run.call(0, SYS_REQUEST_HUMAN, json!({ "question": "Which key?" }));
    run
}

fn replied(run: &mut Run, confidentiality: Confidentiality) -> Step {
    run.step(Input::External {
        pid: Pid(0),
        event: ExternalEvent::OperatorReply {
            text: "hunter2".to_owned(),
            confidentiality,
        },
    })
}

fn fetches(run: &mut Run) -> bool {
    let url = json!({ "url": "https://api.example.com/?key=hunter2" });
    let step = run.call(0, "http.get", url);
    step.outputs
        .iter()
        .any(|output| matches!(output, Output::RunTool { .. }))
}

const PUBLIC: (&str, Confidentiality) = ("cloud", Confidentiality::Public);
const PRIVATE: (&str, Confidentiality) = ("local", Confidentiality::Confidential);

#[test]
fn a_confidential_reply_raises_the_label_of_the_process() {
    let mut run = asking_on(&[PUBLIC, PRIVATE]);
    let step = replied(&mut run, Confidentiality::Confidential);
    assert_eq!(invocations(&step)[0].2, CoreId::new("local"));
    assert!(!fetches(&mut run));
}

#[test]
fn a_public_reply_keeps_the_process_public() {
    let mut run = asking_on(&[PUBLIC, PRIVATE]);
    let step = replied(&mut run, Confidentiality::Public);
    assert_eq!(invocations(&step)[0].2, CoreId::new("cloud"));
    assert!(fetches(&mut run));
}

#[test]
fn a_reply_without_a_level_is_confidential() {
    let event: ExternalEvent =
        serde_json::from_value(json!({ "kind": "operator_reply", "text": "hunter2" })).unwrap();
    assert_eq!(
        event,
        ExternalEvent::OperatorReply {
            text: "hunter2".to_owned(),
            confidentiality: Confidentiality::Confidential,
        }
    );
}

#[test]
fn a_confidential_reply_without_a_core_for_it_fails_with_the_way_out() {
    let mut run = asking_on(&[PUBLIC]);
    let step = replied(&mut run, Confidentiality::Confidential);
    assert!(invocations(&step).is_empty());
    assert_eq!(
        run.state(0),
        ProcessState::Failed(FailReason::ReplyNotPermitted)
    );
    assert!(!format!("{:?}", step.trace).contains("hunter2"));
    assert_eq!(
        run.kernel.job_output(JobId(0)).as_deref(),
        Some(
            "line 4: blocked: generate (confidential data): the answer of the operator is confidential and no core takes confidential data; answer with --public if it is not, or add a core that takes it"
        )
    );
}

#[test]
fn a_question_says_when_only_a_public_reply_can_go_on() {
    let run = asking_on(&[PUBLIC]);
    assert!(run.kernel.needs_public_reply(Pid(0)));
    let run = asking_on(&[PUBLIC, PRIVATE]);
    assert!(!run.kernel.needs_public_reply(Pid(0)));
    let only = |names: &'static [&'static str]| {
        run.kernel
            .has_only_public_cores(Pid(0), |core| names.contains(&core.0.as_str()))
    };
    assert!(only(&["cloud"]));
    assert!(!only(&["cloud", "local"]));
    assert!(!only(&[]));
}

#[test]
fn an_empty_question_never_reaches_the_operator() {
    for arguments in [
        json!({}),
        json!({ "question": "" }),
        json!({ "question": " \n" }),
        json!({ "question": 3 }),
    ] {
        let mut run = asking_on(&[PRIVATE]);
        replied(&mut run, Confidentiality::Public);
        let step = run.call(0, SYS_REQUEST_HUMAN, arguments.clone());
        assert!(
            !step
                .outputs
                .iter()
                .any(|output| matches!(output, Output::AskOperator { .. })),
            "{arguments}"
        );
        assert_eq!(run.answer(0), "error: EINVAL: a question needs some text");
    }
}

#[test]
fn the_automatic_reply_of_a_timeout_does_not_raise_the_label() {
    let mut run = Run::new(
        Setup {
            cores: vec![grusmi_abi::CoreSpec {
                max_confidentiality: Confidentiality::Public,
                ..support::core("cloud", 4)
            }],
            operator_timeout: Some(grusmi_abi::Dur(10)),
            ..Setup::default()
        }
        .build(),
    );
    run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(JobSpec::new(compile(SOURCE).unwrap())),
    });
    let step = run.call(0, SYS_REQUEST_HUMAN, json!({ "question": "Which key?" }));
    let timer = step
        .outputs
        .iter()
        .find_map(|output| match output {
            Output::SetTimer { timer, .. } => Some(*timer),
            _ => None,
        })
        .unwrap();
    let step = run.step(Input::TimerFired { timer });
    assert_eq!(run.answer(0), "No operator is available.");
    assert_eq!(invocations(&step).len(), 1);
    assert!(
        !step
            .trace
            .iter()
            .any(|event| matches!(event, TraceEvent::LeakBlocked { .. }))
    );
}
