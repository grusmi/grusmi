mod support;

use grusmi_abi::{
    CoreId, CoreSpec, CpuRequest, Feature, Input, JobId, JobSpec, Output, Pid, Role, TurnId,
};
use grusmi_core::{Budget, Placement, PlacementView, Step};
use serde_json::{Map, Value, json};
use support::compile;
use support::{Oldest, Run, Setup, T0, completed, job_spec};

fn first_request(input: grusmi_abi::Input) -> grusmi_abi::CpuRequest {
    let mut kernel = Setup::default().build();
    let step = kernel.handle(T0, input);
    match step.outputs.into_iter().next() {
        Some(Output::InvokeCpu { request, .. }) => request,
        other => panic!("expected an invocation, got {other:?}"),
    }
}

#[test]
fn tools_carry_their_declared_schemas() {
    let request = first_request(job_spec(0));
    let read = request
        .tools
        .iter()
        .find(|tool| tool.name == "fs.read")
        .unwrap();
    assert_eq!(
        read.parameters,
        json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] })
    );
}

const DIAGNOSE: &str = "Program p\n\nDiagnose it, as a diagnosis with cause and severity from 1 to 5, into diagnosis\nReturn diagnosis\n";
const DECIDE: &str = "Program p\n\nDecide what to do: act or wait, into choice\nReturn choice\n";
const STORY: &str = "Program p\n\nNarrate a story, into story\nReturn story\n";
const COUNT: &str = "Program p\n\nCount it, as an integer, into count\nReturn count\n";

struct Alternate(usize);

impl Placement for Alternate {
    fn place(&mut self, view: &PlacementView) -> Option<CoreId> {
        let index = self.0 % view.candidates.len();
        self.0 += 1;
        Some(view.candidates[index].core.clone())
    }
}

fn core(id: &str, structured: bool) -> CoreSpec {
    let mut spec = support::core(id, 1);
    if structured {
        spec.features.push(Feature::new("structured_output"));
    }
    spec
}

fn program(source: &str, cores: Vec<CoreSpec>) -> (Run, Step) {
    watched_program(source, cores, None, None)
}

fn watched_program(
    source: &str,
    cores: Vec<CoreSpec>,
    stall_after: Option<u32>,
    budget: Option<Budget>,
) -> (Run, Step) {
    let mut run = Run::new(
        Setup {
            cores,
            placement: Box::new(Alternate(0)),
            dispatch: Box::new(Oldest(1)),
            stall_after,
            ..Setup::default()
        }
        .build(),
    );
    let step = run.step(Input::JobSubmitted {
        job: JobId(0),
        job_spec: Box::new(JobSpec {
            budget,
            ..JobSpec::new(compile(source).unwrap())
        }),
    });
    (run, step)
}

fn sent(step: &Step) -> (String, TurnId, CpuRequest) {
    step.outputs
        .iter()
        .find_map(|output| match output {
            Output::InvokeCpu {
                core,
                turn,
                request,
                ..
            } => Some((core.0.clone(), *turn, request.clone())),
            _ => None,
        })
        .expect("a turn started")
}

#[test]
fn a_record_result_travels_to_a_core_that_supports_it() {
    let (_, step) = program(DIAGNOSE, vec![core("a", true)]);
    let output = sent(&step).2.output.unwrap();
    assert_eq!(output.name, "sys_exit");
    assert_eq!(
        serde_json::to_value(&output.schema).unwrap(),
        json!({
            "type": "object",
            "properties": {
                "outcome": { "type": "string", "enum": ["done", "failed"] },
                "result": { "anyOf": [
                    {
                        "type": "object",
                        "title": "diagnosis",
                        "properties": {
                            "cause": { "type": "string" },
                            "severity": { "type": "integer", "minimum": 1, "maximum": 5 }
                        },
                        "required": ["cause", "severity"],
                        "additionalProperties": false
                    },
                    { "type": "null" }
                ] },
                "reason": { "type": ["string", "null"] },
                "despite": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["outcome", "result", "reason", "despite"],
            "additionalProperties": false
        })
    );
}

fn answered(run: &mut Run, step: &Step, values: [(&str, Value); 4]) -> Step {
    let (_, turn, request) = sent(step);
    let asked = serde_json::to_value(request.output.expect("a schema was requested")).unwrap();
    let names: Vec<&str> = values.iter().map(|(name, _)| *name).collect();
    assert_eq!(asked["schema"]["required"], json!(names));
    let answer: Value = values
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect::<Map<String, Value>>()
        .into();
    run.step(completed(
        0,
        turn.0,
        Some(&answer.to_string()),
        Vec::new(),
        10,
    ))
}

#[test]
fn a_structured_answer_closes_the_step() {
    for (source, result, output) in [
        (
            DIAGNOSE,
            json!({ "cause": "a null", "severity": 4 }),
            "{\"cause\":\"a null\",\"severity\":4}",
        ),
        (COUNT, json!(3), "3"),
        (DECIDE, json!("wait"), "wait"),
        (STORY, json!("Once upon a time."), "Once upon a time."),
        (LIST, json!([]), "[]"),
    ] {
        let (mut run, step) = program(source, vec![core("a", true)]);
        answered(
            &mut run,
            &step,
            [
                ("outcome", json!("done")),
                ("result", result),
                ("reason", Value::Null),
                ("despite", json!([])),
            ],
        );
        assert!(run.kernel.job_end(JobId(0)).unwrap().ok, "{source}");
        assert_eq!(run.kernel.job_output(JobId(0)).as_deref(), Some(output));
    }
}

#[test]
fn a_structured_answer_can_say_it_failed() {
    let (mut run, step) = program(COUNT, vec![core("a", true)]);
    answered(
        &mut run,
        &step,
        [
            ("outcome", json!("failed")),
            ("result", Value::Null),
            ("reason", json!("there is nothing to count")),
            ("despite", json!([])),
        ],
    );
    assert!(!run.kernel.job_end(JobId(0)).unwrap().ok);
    assert_eq!(
        run.kernel.job_output(JobId(0)).as_deref(),
        Some("line 3: there is nothing to count")
    );
}

#[test]
fn a_core_without_the_feature_gets_no_schema() {
    let (_, step) = program(DIAGNOSE, vec![core("a", false)]);
    let request = sent(&step).2;
    assert_eq!(request.output, None);
    let text = serde_json::to_string(&request).unwrap();
    assert!(!text.contains("\"output\""), "{text}");
}

#[test]
fn a_simple_type_is_in_the_requested_ending_and_in_the_exit_tool() {
    let (_, step) = program(COUNT, vec![core("a", true)]);
    let request = sent(&step).2;
    let output = serde_json::to_value(request.output.unwrap()).unwrap();
    assert_eq!(
        output["schema"]["properties"]["result"],
        json!({ "anyOf": [{ "type": "integer" }, { "type": "null" }] })
    );
    let (_, step) = program(COUNT, vec![core("a", false)]);
    let exit = sent(&step)
        .2
        .tools
        .into_iter()
        .find(|tool| tool.name == "sys_exit")
        .unwrap();
    assert_eq!(
        exit.parameters["properties"]["result"],
        json!({ "type": "integer" })
    );
}

#[test]
fn a_repair_turn_on_another_core_follows_that_core() {
    let (mut run, step) = program(DIAGNOSE, vec![core("a", true), core("b", false)]);
    let (id, turn, first) = sent(&step);
    assert_eq!((id.as_str(), first.output.is_some()), ("a", true));
    assert_eq!(run.kernel.turn_request(Pid(0), turn), Some(first));
    let step = run.call(0, "sys_exit", json!({ "result": "no idea" }));
    let (id, turn, second) = sent(&step);
    assert_eq!((id.as_str(), second.output.is_some()), ("b", false));
    assert_eq!(run.kernel.turn_request(Pid(0), turn), Some(second));
}

const LIST: &str = "Program p\n\nList the risks, as a list of text, into risks\nReturn risks\n";
const EMPTY_LIST: &str = "If there is nothing to list, the result is the empty list [].";

fn last_text(request: &CpuRequest) -> String {
    let message = request.messages.last().unwrap();
    message.text.clone().unwrap_or_default()
}

#[test]
fn a_step_that_gives_a_list_is_told_that_an_empty_one_is_a_result() {
    let (mut run, step) = program(LIST, vec![core("a", false)]);
    let asked = last_text(&sent(&step).2);
    assert!(asked.contains(EMPTY_LIST), "{asked}");

    let step = run.call(0, "sys_exit", json!({ "result": "no risks" }));
    let (_, turn, request) = sent(&step);
    let repair = last_text(&request);
    assert!(
        repair.starts_with("error: EINVAL: ") && repair.ends_with(EMPTY_LIST),
        "{repair}"
    );

    let text = Some("There are no risks.");
    let step = run.step(completed(0, turn.0, text, Vec::new(), 10));
    let repair = last_text(&sent(&step).2);
    assert!(
        repair.starts_with("error: EINVAL: the step is still open") && repair.ends_with(EMPTY_LIST),
        "{repair}"
    );

    run.call(0, "sys_exit", json!({ "outcome": "done", "result": [] }));
    assert!(run.kernel.job_end(JobId(0)).unwrap().ok);
    assert_eq!(run.kernel.job_output(JobId(0)).as_deref(), Some("[]"));
}

#[test]
fn only_a_step_that_gives_a_list_hears_of_an_empty_one() {
    for source in [COUNT, DIAGNOSE, DECIDE] {
        let (mut run, step) = program(source, vec![core("a", false)]);
        let asked = last_text(&sent(&step).2);
        let step = run.call(0, "sys_exit", json!({ "result": [] }));
        let repair = last_text(&sent(&step).2);
        for text in [asked, repair] {
            assert!(!text.contains("empty list"), "{text}");
        }
    }
}

fn told(request: &CpuRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter(|message| matches!(message.role, Role::User | Role::Tool))
        .filter_map(|message| message.text.clone())
        .collect()
}

fn names_the_call(request: &CpuRequest) -> bool {
    told(request).iter().any(|text| text.contains("sys_exit"))
}

#[test]
fn a_thinking_step_closes_by_its_format_alone_when_the_core_supports_it() {
    for source in [STORY, COUNT, DECIDE, DIAGNOSE, LIST] {
        let (_, step) = program(source, vec![core("a", true)]);
        let request = sent(&step).2;
        assert!(request.output.is_some(), "{source}");
        assert_eq!(request.tools, [], "{source}");
        let asked = last_text(&request);
        assert!(!asked.contains("sys_exit"), "{asked}");
        assert!(asked.contains("JSON object"), "{asked}");
        assert_eq!(asked.contains(EMPTY_LIST), source == LIST, "{asked}");

        let (_, step) = program(source, vec![core("a", false)]);
        let request = sent(&step).2;
        assert_eq!(request.output, None, "{source}");
        assert_eq!(request.tools.len(), 1, "{source}");
        assert!(names_the_call(&request));
    }
}

#[test]
fn a_step_with_tools_keeps_them_and_gets_no_format() {
    let source =
        "Program p\nCan fs.read\n\nCount the files, as an integer, into count\nReturn count\n";
    let (_, step) = program(source, vec![core("a", true)]);
    let request = sent(&step).2;
    assert_eq!(request.output, None);
    let names: Vec<&str> = request.tools.iter().map(|tool| &tool.name[..]).collect();
    assert_eq!(names, ["sys_exit", "fs.read"]);
    assert!(names_the_call(&request));
}

#[test]
fn every_attempt_is_told_to_close_in_the_way_of_its_core() {
    for structured_first in [true, false] {
        let cores = vec![core("a", structured_first), core("b", !structured_first)];
        let (mut run, mut step) = program(LIST, cores);
        for attempt in 0..3 {
            let (_, turn, request) = sent(&step);
            let by_format = structured_first == (attempt % 2 == 0);
            assert_eq!(request.output.is_some(), by_format);
            assert_eq!(request.tools.is_empty(), by_format);
            assert_eq!(names_the_call(&request), !by_format, "{:?}", told(&request));
            assert_eq!(told(&request).len(), attempt + 1);
            let texts = told(&request);
            assert!(
                by_format || texts.iter().all(|text| text.contains("sys_exit")),
                "{texts:?}"
            );
            assert_eq!(run.kernel.turn_request(Pid(0), turn), Some(request));
            let answer = [
                Some("There are no risks."),
                Some(r#"{"outcome":"done"}"#),
                None,
            ];
            step = run.step(completed(0, turn.0, answer[attempt], Vec::new(), 10));
        }
        assert!(!run.kernel.job_end(JobId(0)).unwrap().ok);
    }
}

#[test]
fn a_repair_by_format_asks_for_the_object_again() {
    let (mut run, step) = program(LIST, vec![core("a", true)]);
    let (_, turn, _) = sent(&step);
    let wrong = r#"{"outcome":"done","result":3,"reason":null,"despite":[]}"#;
    let step = run.step(completed(0, turn.0, Some(wrong), Vec::new(), 10));
    let repair = last_text(&sent(&step).2);
    assert!(
        repair.starts_with("error: EINVAL: the result must be")
            && repair.contains("JSON object")
            && repair.ends_with(EMPTY_LIST),
        "{repair}"
    );
}

#[test]
fn a_blocked_call_is_accounted_for_in_the_format_of_the_core() {
    let (mut run, _) = program(COUNT, vec![core("a", true)]);
    let step = run.call(0, "fs.write", json!({ "path": "a.txt", "content": "x" }));
    assert!(!names_the_call(&sent(&step).2));
    let answer = |despite: Value| {
        json!({ "outcome": "done", "result": 3, "reason": null, "despite": despite }).to_string()
    };
    let turn = sent(&step).1;
    let step = run.step(completed(
        0,
        turn.0,
        Some(&answer(json!([]))),
        Vec::new(),
        10,
    ));
    let (_, turn, request) = sent(&step);
    let repair = last_text(&request);
    assert!(
        repair.starts_with("error: EPERM: some operations were blocked")
            && repair.contains("`despite`")
            && repair.contains("fs.write a.txt")
            && !repair.contains("sys_exit"),
        "{repair}"
    );
    let named = answer(json!(["fs.write a.txt"]));
    run.step(completed(0, turn.0, Some(&named), Vec::new(), 10));
    assert!(run.kernel.job_end(JobId(0)).unwrap().ok);
}

#[test]
fn an_invented_despite_does_not_stop_a_step_without_blocks() {
    let (mut run, step) = program(COUNT, vec![core("a", true)]);
    answered(
        &mut run,
        &step,
        [
            ("outcome", json!("done")),
            ("result", json!(3)),
            ("reason", Value::Null),
            ("despite", json!(["fs.write note.txt", "nothing"])),
        ],
    );
    assert!(run.kernel.job_end(JobId(0)).unwrap().ok);
    assert_eq!(run.kernel.job_output(JobId(0)).as_deref(), Some("3"));
}

#[test]
fn the_warnings_of_the_kernel_follow_the_way_of_the_core() {
    let budget = Budget {
        soft_tokens: 5,
        hard_tokens: 1_000,
    };
    for structured in [true, false] {
        let cores = vec![core("a", structured)];
        let (mut run, _) = watched_program(COUNT, cores, Some(1), Some(budget));
        let wrong = || json!({ "path": "a.txt", "content": "x" });
        run.call(0, "fs.write", wrong());
        let step = run.call(0, "fs.write", wrong());
        let request = sent(&step).2;
        let texts = told(&request);
        for warning in ["SIGXCPU", "WATCHDOG"] {
            let text = texts.iter().find(|text| text.starts_with(warning));
            let text = text.unwrap_or_else(|| panic!("{warning}: {texts:?}"));
            assert_eq!(text.contains("call sys_exit"), !structured, "{text}");
        }
    }
}
