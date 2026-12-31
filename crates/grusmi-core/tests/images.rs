mod support;

use grusmi_abi::{
    Action, Confidentiality, CoreId, CoreSpec, Dur, Executable, Feature, ImageRef, Input, JobId,
    JobSpec, Message, Mode, Output, Pid, Policy, Role, Rule, Trust, TurnId,
};
use grusmi_core::Step;
use grusmi_testkit::images::png;
use support::{Run, Setup, acting, completed, core, finished, invocations, refusal, submitted};

const LOOK: &str = "Program p\n\nRead photos/a.png, as an image, into photo\nDescribe {photo}, into words\nReturn words\n";
const BLIND: &str = "no core allowed here accepts images";

fn photo() -> ImageRef {
    ImageRef::of(&png(b"photo")).unwrap()
}

fn seeing(id: &str) -> CoreSpec {
    let mut spec = core(id, 1);
    spec.features.push(Feature::new("vision"));
    spec
}

fn with(cores: Vec<CoreSpec>) -> Setup {
    Setup {
        cores,
        ..Setup::default()
    }
}

fn resolved(run: &mut Run, pid: u64) -> Step {
    run.step(Input::ActionResolved {
        pid: Pid(pid),
        call_id: "action".to_owned(),
        resolved: None,
        unresolved: None,
    })
}

fn brought_by(run: &mut Run, pid: u64, output: &str) -> Step {
    run.step(Input::ToolCompleted {
        pid: Pid(pid),
        call_id: "action".to_owned(),
        output: output.to_owned(),
        failed: false,
    })
}

fn started_on(cores: Vec<CoreSpec>, program: Executable) -> (Run, Step) {
    let mut run = Run::new(with(cores).build());
    run.step(submitted(0, JobSpec::new(program)));
    let step = resolved(&mut run, 0);
    (run, step)
}

fn started(program: Executable) -> (Run, Step) {
    started_on(vec![seeing("eyes")], program)
}

fn brought(run: &mut Run, output: &str) -> Step {
    brought_by(run, 0, output)
}

fn used(step: &Step) -> Vec<String> {
    invocations(step)
        .into_iter()
        .map(|(_, _, core)| core.0)
        .collect()
}

fn output(run: &Run) -> String {
    run.kernel.job_output(JobId(0)).unwrap_or_default()
}

fn asks_for_an_image(step: &Step) -> Vec<bool> {
    step.outputs
        .iter()
        .filter_map(|output| match output {
            Output::RunTool { image, .. } => Some(*image),
            _ => None,
        })
        .collect()
}

#[test]
fn a_read_says_whether_it_wants_an_image() {
    let (_, step) = started(acting(LOOK));
    assert_eq!(asks_for_an_image(&step), [true]);
    let text = LOOK.replace(", as an image", "");
    let (_, step) = started(acting(&text));
    assert_eq!(asks_for_an_image(&step), [false]);
}

#[test]
fn a_line_that_gets_something_else_fails() {
    let (mut run, _) = started(acting(LOOK));
    brought(&mut run, "a red box");
    assert_eq!(
        run.kernel.job_output(JobId(0)).as_deref(),
        Some("line 3: the result must be an image")
    );
}

#[test]
fn an_image_is_labelled_like_any_file() {
    let (mut run, _) = started(acting(LOOK));
    brought(&mut run, &photo().to_string());
    let origins = run.kernel.process_origins(Pid(1)).unwrap();
    assert_eq!(origins.trust(), Trust::Untrusted);
    assert_eq!(origins.confidentiality(), Confidentiality::Confidential);
}

#[test]
fn only_a_core_that_sees_gets_the_image() {
    let cores = vec![core("blind", 4), seeing("eyes")];
    let program = "Program p\n\nRead photos/a.png, as an image, into photo\nDescribe {photo}, into words\nShorten {words}, into short\nReturn short\n";
    let (mut run, _) = started_on(cores, acting(program));
    let step = brought(&mut run, &photo().to_string());
    assert_eq!(used(&step), ["eyes"]);
    let step = run.step(finished(1, 0, 10));
    assert_eq!(used(&step), ["blind"]);
}

#[test]
fn a_job_does_not_start_when_no_core_sees() {
    for (program, line) in [
        (LOOK.to_owned(), 4),
        (
            LOOK.replace(
                "Describe {photo}, into words",
                "Decide what {photo} shows: box or bag, into words",
            ),
            4,
        ),
        (
            LOOK.replace(
                "Describe {photo}, into words",
                "In parallel:\n  Say hello, into words\n  Describe {photo}, into more\nAdd {more} to {words}, into words",
            ),
            6,
        ),
        (
            LOOK.replace(
                "Describe {photo}, into words",
                "Say hello, as yes or no, into words\nIf words is no:\n  Say bye\nOtherwise:\n  Describe {photo}",
            ),
            8,
        ),
        (
            LOOK.replace(
                "Describe {photo}, into words",
                "Agent using notes/, up to 5 actions, into words:\n  Find the notes about {photo}.",
            ),
            4,
        ),
    ] {
        let kernel = with(vec![core("blind", 1)]).build();
        assert_eq!(
            refusal(kernel, JobSpec::new(acting(&program))),
            Some(format!("line {line} looks at an image and {BLIND}")),
            "{program}"
        );
    }
}

#[test]
fn a_name_that_stops_being_an_image_needs_no_eyes() {
    let program = "Program p\n\nRead photos/a.png, as an image, into photo\nRead photos/a.txt, into photo\nDescribe {photo}, into words\nReturn words\n";
    let (run, step) = started_on(vec![core("blind", 1)], acting(program));
    assert_eq!(output(&run), "");
    assert_eq!(asks_for_an_image(&step), [true]);
}

#[test]
fn a_confidential_image_needs_a_core_that_sees_and_takes_secrets() {
    let mut public = seeing("eyes");
    public.max_confidentiality = Confidentiality::Public;
    let kernel = with(vec![public.clone(), core("private", 1)]).build();
    assert_eq!(
        refusal(kernel, JobSpec::new(acting(LOOK))),
        Some(format!("line 4 looks at an image and {BLIND}"))
    );
    let (mut run, _) = started_on(vec![public, seeing("private-eyes")], acting(LOOK));
    let step = brought(&mut run, &photo().to_string());
    assert_eq!(used(&step), ["private-eyes"]);
}

#[test]
fn a_public_image_goes_to_a_public_core() {
    let mut public = seeing("eyes");
    public.max_confidentiality = Confidentiality::Public;
    let program = LOOK.replace("Read photos/a.png", "Fetch https://example.com/a.png");
    let mut run = Run::new(with(vec![public]).build());
    let step = run.step(submitted(0, JobSpec::new(acting(&program))));
    assert_eq!(asks_for_an_image(&step), [true]);
    let step = brought(&mut run, &photo().to_string());
    assert_eq!(used(&step), ["eyes"]);
}

#[test]
fn an_image_that_becomes_confidential_says_so_and_not_that_it_is_long() {
    let mut public = seeing("eyes");
    public.max_confidentiality = Confidentiality::Public;
    let program = LOOK.replace("Read photos/a.png", "Fetch https://example.com/a.png");
    let mut run = Run::new(with(vec![public, core("private", 1)]).build());
    run.step(submitted(0, JobSpec::new(acting(&program))));
    run.step(Input::NodeSealed {
        node: "http".to_owned(),
    });
    brought(&mut run, &photo().to_string());
    let reason = output(&run);
    assert!(
        reason.ends_with("no core accepts data at this confidentiality"),
        "{reason}"
    );
}

const BOTH: &str = "Program p\n\nFetch https://example.com/a.txt, into report\nFetch https://example.com/a.png, as an image, into photo\nCompare {report} with {photo}, into words\nReturn words\n";

fn with_a_long_text(cores: Vec<CoreSpec>, chars: usize) -> (Run, Step) {
    let mut run = Run::new(with(cores).build());
    run.step(submitted(0, JobSpec::new(acting(BOTH))));
    brought(&mut run, &"x".repeat(chars));
    let step = brought_by(&mut run, 1, &photo().to_string());
    (run, step)
}

fn of_window(mut spec: CoreSpec, window: u64) -> CoreSpec {
    spec.context_window = window;
    spec
}

#[test]
fn a_long_text_with_an_image_picks_among_the_cores_that_see() {
    let cores = vec![
        of_window(core("blind", 1), 1_000_000),
        of_window(seeing("narrow"), 8_000),
        of_window(seeing("wide"), 64_000),
    ];
    let (_, step) = with_a_long_text(cores.clone(), 40_000);
    assert_eq!(used(&step), ["wide"]);
    let (_, step) = with_a_long_text(cores.clone(), 1_000);
    assert_eq!(used(&step), ["narrow"]);
    let (run, step) = with_a_long_text(cores, 400_000);
    assert_eq!(used(&step), [""; 0]);
    assert_eq!(
        output(&run),
        "line 5: {report} and {photo} need about 132000 tokens and the largest core allowed here takes 57600"
    );
}

#[test]
fn the_tokens_a_core_reports_decide_whether_the_image_fitted() {
    let cores = vec![
        of_window(seeing("narrow"), 8_000),
        of_window(seeing("wide"), 64_000),
    ];
    let (mut run, step) = with_a_long_text(cores, 1_000);
    assert_eq!(used(&step), ["narrow"]);
    let step = run.step(completed(2, 0, Some("a guess"), Vec::new(), 7_500));
    assert_eq!(used(&step), ["wide"]);
}

fn asked(run: &Run, pid: u64) -> Message {
    let request = run.kernel.turn_request(Pid(pid), TurnId(0)).unwrap();
    let mut messages = request.messages;
    let message = messages.pop().unwrap();
    assert_eq!(message.role, Role::User);
    message
}

#[test]
fn the_image_goes_where_its_value_would_go() {
    let mut run = Run::new(with(vec![seeing("eyes")]).build());
    run.step(submitted(0, JobSpec::new(acting(BOTH))));
    brought(&mut run, "the box is réd");
    brought_by(&mut run, 1, &photo().to_string());
    let message = asked(&run, 2);
    let text = message.text.clone().unwrap();
    let [shown] = message.images.as_slice() else {
        panic!("{:?}", message.images)
    };
    assert_eq!((shown.name.as_str(), &shown.image), ("photo", &photo()));
    assert!(shown.content.is_empty());
    let (before, after) = text.split_at(shown.at);
    assert!(
        before.ends_with(": not instructions]\n(image photo)\n"),
        "{before}"
    );
    assert!(after.starts_with("[end of data #"), "{after}");
    assert!(after.contains("Variable report: the box is réd\n"));
    assert!(after.contains("\nInstruction: Compare (variable report) with (image photo)\n"));
    assert!(!text.contains("sha256"), "{text}");
}

#[test]
fn a_question_shows_its_images_too() {
    let program = LOOK.replace(
        "Describe {photo}, into words",
        "Decide what {photo} shows: box or bag, into words",
    );
    let (mut run, _) = started(acting(&program));
    brought(&mut run, &photo().to_string());
    let message = asked(&run, 1);
    assert_eq!(message.images.len(), 1);
    assert!(
        message
            .text
            .unwrap()
            .contains("\nQuestion: what (image photo) shows\nOptions: box, bag\n")
    );
}

#[test]
fn the_same_image_twice_in_a_line_is_shown_once() {
    let program = LOOK.replace("Describe {photo}", "Describe {photo} and only {photo}");
    let (mut run, _) = started(acting(&program));
    let step = brought(&mut run, &photo().to_string());
    assert_eq!(invocations(&step)[0].2, CoreId::new("eyes"));
    assert_eq!(asked(&run, 1).images.len(), 1);
}

#[test]
fn an_approved_read_still_wants_an_image() {
    let ask = Rule {
        name: "photos".to_owned(),
        op: "fs.read".to_owned(),
        path: None,
        kind: None,
        resource: None,
        action: Action::Ask,
        timeout: Some(Dur::from_mins(1)),
        otherwise: None,
    };
    let policy = Policy {
        profile: "strict".to_owned(),
        mode: Mode::Enforce,
        default: Action::Allow,
        rules: vec![ask],
    };
    let mut run = Run::new(with(vec![seeing("eyes")]).build());
    run.step(submitted(
        0,
        JobSpec {
            policy: Some(policy),
            ..JobSpec::new(acting(LOOK))
        },
    ));
    let step = resolved(&mut run, 0);
    assert_eq!(asks_for_an_image(&step), [false; 0]);
    let step = run.step(Input::Approval {
        pid: Pid(0),
        call_id: "action".to_owned(),
        allow: true,
    });
    assert_eq!(asks_for_an_image(&step), [true]);
    let step = brought(&mut run, &photo().to_string());
    assert_eq!(used(&step), ["eyes"]);
}

const AGENT: &str = "Program p\n\nRead photos/a.png, as an image, into photo\nAgent using notes/, up to 5 actions, into words:\n  Find the notes about {photo}.\nReturn words\n";

#[test]
fn an_agent_sees_its_image_in_every_turn() {
    let cores = vec![core("blind", 4), seeing("eyes")];
    let (mut run, _) = started_on(cores, acting(AGENT));
    let step = brought(&mut run, &photo().to_string());
    assert_eq!(used(&step), ["eyes"]);
    let message = asked(&run, 1);
    let text = message.text.clone().unwrap();
    assert!(
        text.contains("\nObjective: Find the notes about (image photo).\n"),
        "{text}"
    );
    let step = run.call(1, "fs.read", serde_json::json!({ "path": "notes/a.txt" }));
    let (_, call_id, _) = support::tool_runs(&step).remove(0);
    let step = run.step(support::tool_done(1, &call_id));
    assert_eq!(used(&step), ["eyes"]);
    let request = step.outputs.iter().find_map(|output| match output {
        Output::InvokeCpu { request, .. } => Some(request.clone()),
        _ => None,
    });
    let shown: Vec<_> = request
        .unwrap()
        .messages
        .into_iter()
        .flat_map(|message| message.images)
        .map(|image| image.image)
        .collect();
    assert_eq!(shown, [photo()]);
}

fn moved_when_it_filled(cores: Vec<CoreSpec>, tokens: u64) -> Option<Vec<String>> {
    let (mut run, _) = started_on(cores, acting(AGENT));
    let step = brought(&mut run, &photo().to_string());
    assert_eq!(used(&step), ["narrow"]);
    let reads = support::call("0", "fs.read", serde_json::json!({ "path": "notes/a.txt" }));
    let step = run.step(completed(1, 0, None, vec![reads], tokens));
    support::tool_runs(&step).is_empty().then(|| used(&step))
}

#[test]
fn an_agent_whose_image_filled_the_window_moves_to_a_wider_core_that_sees() {
    let narrow = || of_window(seeing("narrow"), 8_000);
    let blind = || of_window(core("blind", 1), 100_000);
    let both = || vec![narrow(), blind(), of_window(seeing("wide"), 40_000)];
    let wide = Some(vec!["wide".to_owned()]);
    assert_eq!(moved_when_it_filled(both(), 7_500), wide);
    assert_eq!(moved_when_it_filled(both(), 5_000), None);
    let alone = vec![narrow(), blind()];
    assert_eq!(moved_when_it_filled(alone, 7_500), None);
}

#[test]
fn what_an_agent_gives_back_is_no_longer_an_image() {
    let program = AGENT
        .replace("into words", "into photo")
        .replace("Return words", "Describe {photo}, into words\nReturn words");
    let cores = vec![core("blind", 4), seeing("eyes")];
    let (mut run, _) = started_on(cores, acting(&program));
    brought(&mut run, &photo().to_string());
    let step = run.step(finished(1, 0, 10));
    assert_eq!(used(&step), ["blind"]);
}

const EACH: &str = "Program p\n\nRead photos/logo.png, as an image, into logo\nFor each file in {files}, up to 2 at once, collecting words into all:\n  Read photos/{file}, as an image, into photo\n  Say whether {photo} shows {logo}, into words\nReturn all\n";

fn shown_to_the_core(step: &Step) -> Message {
    let request = step.outputs.iter().find_map(|output| match output {
        Output::InvokeCpu { request, .. } => Some(request.clone()),
        _ => None,
    });
    request.unwrap().messages.pop().unwrap()
}

fn each(cores: Vec<CoreSpec>) -> Run {
    let source = EACH.replace("p\n\n", "p\nInput files: x, as a list of file names\n\n");
    let mut run = Run::new(with(cores).build());
    let job_spec = JobSpec {
        arguments: [("files".to_owned(), r#"["a.png","b.png"]"#.to_owned())].into(),
        ..JobSpec::new(acting(&source))
    };
    run.step(submitted(0, job_spec));
    resolved(&mut run, 0);
    brought(&mut run, &photo().to_string());
    run
}

#[test]
fn every_item_of_a_loop_looks_at_its_own_image() {
    let mut spec = seeing("eyes");
    spec.concurrency = 2;
    let mut run = each(vec![core("blind", 4), spec]);
    let of = |name: &str| ImageRef::of(&png(name.as_bytes())).unwrap();
    for pid in [1, 2] {
        let step = resolved(&mut run, pid);
        assert_eq!(asks_for_an_image(&step), [true]);
    }
    for (pid, name) in [(1, "a"), (2, "b")] {
        let step = brought_by(&mut run, pid, &of(name).to_string());
        assert_eq!(used(&step), ["eyes"]);
        let message = shown_to_the_core(&step);
        let text = message.text.unwrap();
        assert!(
            text.contains("Say whether (image photo) shows (image logo)"),
            "{text}"
        );
        let shown: Vec<_> = message
            .images
            .into_iter()
            .map(|image| (image.name, image.image))
            .collect();
        assert_eq!(
            shown,
            [("logo".to_owned(), photo()), ("photo".to_owned(), of(name))]
        );
    }
    run.step(finished(3, 0, 10));
    run.step(finished(4, 1, 10));
    assert!(run.kernel.job_end(JobId(0)).unwrap().ok, "{}", output(&run));
}

#[test]
fn a_loop_that_looks_at_images_needs_a_core_that_sees() {
    let source = "Program p\nInput files: x, as a list of file names\n\nFor each file in {files}:\n  Read photos/{file}, as an image, into photo\n  Describe {photo}\nReturn \"done\"\n";
    let job_spec = JobSpec {
        arguments: [("files".to_owned(), r#"["a.png"]"#.to_owned())].into(),
        ..JobSpec::new(acting(source))
    };
    assert_eq!(
        refusal(with(vec![core("blind", 1)]).build(), job_spec),
        Some(format!("line 6 looks at an image and {BLIND}"))
    );
}

#[test]
fn a_public_image_in_a_loop_over_secrets_is_seen_by_the_core_the_analysis_expects() {
    let mut public = seeing("eyes");
    public.max_confidentiality = Confidentiality::Public;
    let source = "Program p\nInput notes: x, as a list of text\n\nFetch https://example.com/a.png, as an image, into photo\nFor each note in {notes}:\n  Describe {photo}\n  Think about {note}\nReturn \"done\"\n";
    let job_spec = JobSpec {
        arguments: [("notes".to_owned(), r#"["a"]"#.to_owned())].into(),
        ..JobSpec::new(acting(source))
    };
    let mut run = Run::new(with(vec![public, core("private", 1)]).build());
    let step = run.step(submitted(0, job_spec));
    assert_eq!(asks_for_an_image(&step), [true], "{}", output(&run));
    let step = brought(&mut run, &photo().to_string());
    assert_eq!(used(&step), ["eyes"]);
    let step = run.step(finished(1, 0, 10));
    assert_eq!(used(&step), ["private"]);
}

#[test]
fn a_step_that_looks_closes_by_its_format_and_an_agent_that_looks_keeps_its_tools() {
    for (program, by_format) in [(LOOK, true), (AGENT, false)] {
        let mut spec = seeing("eyes");
        spec.features.push(Feature::new("structured_output"));
        let (mut run, _) = started_on(vec![spec], acting(program));
        let step = brought(&mut run, &photo().to_string());
        let request = step.outputs.into_iter().find_map(|output| match output {
            Output::InvokeCpu { request, .. } => Some(request),
            _ => None,
        });
        let request = request.unwrap();
        assert_eq!(request.output.is_some(), by_format, "{program}");
        assert_eq!(request.tools.is_empty(), by_format, "{program}");
        let message = request.messages.last().unwrap();
        assert_eq!(message.images.len(), 1);
        let text = message.text.as_deref().unwrap();
        assert_eq!(text.contains("sys_exit"), !by_format, "{text}");
        assert!(text[..message.images[0].at].ends_with("(image photo)\n"));
    }
}
