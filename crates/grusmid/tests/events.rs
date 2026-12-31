mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use grusmi_abi::JobId;
use grusmi_abi::control::{self, Access, Call, Client, Launched, ServerLine};
use grusmi_proto::MAX_MESSAGE_BYTES;
use grusmi_proto::v1::job_event::Event;
use grusmi_proto::v1::kernel_client::KernelClient;
use grusmi_proto::v1::{
    ActionOutcome, Agent, Block, BlockCause, Blocked, DescribeReply, DescribeRequest,
    EventsRequest, Item, JobEvent, JobFinished, JobState, LaunchRequest, ModelStep, Resource,
    ToolFinished, ToolStarted, WaitRequest, Waiting,
};
use grusmi_runtime::Cores;
use grusmid::{Arguments, Launch, Service, launch_with_api, peer_client};
use serde_json::json;
use support::{Pool, Reply, Titled, calls, exit, pool, wait_until, with_file};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Status, Streaming};

const TWO: &str = "Program two\n\nSay one\nSay two, into b\nReturn b\n";
const NOISY: &str = "Program noisy\nCan fs.read\n\nOpen a lot, into a\nReturn a\n";
const WRITER: &str = "Program writer\nCan fs.write in out/\n\nWrite it, into a\nReturn a\n";
const SPEAKER: &str =
    "Program speaker\nInput mood (public): a mood\n\nSpeak in {mood}, into a\nReturn a\n";
const ECHO: &str = "Program echo\nInput mood (public): a mood\n\nReturn mood\n";
const GREETER: &str =
    "Program greeter\nInput who (public): a person\n\nGreet {who}, into a\nReturn a\n";
const ASKER: &str =
    "Program asker\nCan sys_request_human\n\nConsult whether to go on, into a\nReturn a\n";
const EACH: &str = "Program each\nCan fs.write in out/\nInput notes (public): a list of text\n\nRead a.txt, into first\nFor each note in {notes}:\n  Read a.txt, into text\n  Write {note} after {first} and {text}\nReturn \"ok\"\n";
const TIDY: &str = "Program tidy\n\nAgent using a.txt, out/ to change, up to 5 actions, into it:\n  Tidy up.\nReturn it\n";
const CALLS: usize = 200;
const TURNS: usize = 6;

const LONG: usize = 5 * 1024 * 1024;
const LONG_REASON: usize = 20_000;

fn speech(prompt: &str, step: usize) -> Reply {
    if prompt.contains("angry") {
        let reason = "é".repeat(LONG_REASON);
        let failed = json!({ "outcome": "failed", "reason": reason });
        return calls(step, vec![("sys_exit", failed)]);
    }
    exit(step, "calm")
}

fn answer(prompt: &str, _: usize, step: usize, _: &[String]) -> Reply {
    if prompt.starts_with("Program noisy") && step < CALLS * TURNS {
        let read = ("fs.read", json!({ "path": "a.txt" }));
        return calls(step, vec![read; CALLS]);
    }
    if prompt.contains("Tidy up.") {
        let next = match step {
            0 => ("fs.read", json!({ "path": "a.txt" })),
            1 => ("fs.read", json!({ "path": "a.txt" })),
            2 => ("fs.write", json!({ "path": "a.txt", "content": "x" })),
            3 => ("shell.hunter2", json!({})),
            _ => (
                "sys_exit",
                json!({ "outcome": "done", "result": "ok", "despite": ["fs.write a.txt"] }),
            ),
        };
        return calls(step, vec![next]);
    }
    if prompt.starts_with("Program speaker") {
        return speech(prompt, step);
    }
    if prompt.starts_with("Program asker") && step == 0 {
        let question = json!({ "question": "is hunter2 the password?" });
        return calls(step, vec![("sys_request_human", question)]);
    }
    if prompt.starts_with("Program each") && step == 0 {
        let write = json!({ "path": "note.txt", "content": "x" });
        return calls(step, vec![("fs.write", write)]);
    }
    if prompt.starts_with("Program each") {
        let ended = json!({ "result": "ok", "despite": ["fs.write note.txt"] });
        return calls(step, vec![("sys_exit", ended)]);
    }
    if prompt.starts_with("Program writer") {
        let next = match step {
            0 => ("fs.write", json!({ "path": "note.txt", "content": "x" })),
            1 => ("fs.write", json!({ "path": "out/a.txt", "content": "x" })),
            _ => (
                "sys_exit",
                json!({ "result": "ok", "despite": ["fs.write note.txt"] }),
            ),
        };
        return calls(step, vec![next]);
    }
    exit(step, "said")
}

async fn this_client() -> Client {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("peer.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (accepted, connected) = tokio::join!(listener.accept(), UnixStream::connect(&socket));
    let _connected = connected.unwrap();
    peer_client(&accepted.unwrap().0).unwrap()
}

fn configuration(root: &Path) -> String {
    format!(
        "[[nodes]]\nname = \"wide\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"m\"\n[nodes.core]\ncontext_window = 1000000\n\n[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {root:?}\n"
    )
}

struct Fixture {
    _state: TempDir,
    _root: TempDir,
    service: Service,
    pool: std::sync::Arc<Pool>,
    client: KernelClient<Channel>,
    slow: KernelClient<Channel>,
    control: PathBuf,
}

const GUARDED: &str = "\n[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"writes\"\nop = \"fs.write\"\naction = \"ask\"\ntimeout = \"10m\"\n\n[users.cli]\ncapabilities = [\"tool:*\"]\nprofile = \"guarded\"\n";

const NOTICE: &str = "Program notice\n\nTell the operator \"it rains in Lima\"\nReturn \"told\"\n";

fn stranger() -> Client {
    Client {
        uid: 1,
        exe: Some("/usr/bin/other".to_owned()),
    }
}

fn digest(source: &str) -> String {
    support::compile(source).unwrap().digest()
}

async fn fixture() -> Fixture {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("a.txt"), "a").unwrap();
    let file = configuration(root.path()) + GUARDED;
    let (cores, pool): (Cores, _) = pool(&file, answer as Titled);
    let api = state.path().join("api.sock");
    let control = state.path().join("grusmi.sock");
    let service = launch_with_api(with_file(&state, &file), &control, &api, cores)
        .await
        .unwrap();
    for (source, program) in [
        (TWO, "two"),
        (NOISY, "noisy"),
        (WRITER, "writer"),
        (SPEAKER, "speaker"),
        (ECHO, "echo"),
        (ASKER, "asker"),
        (GREETER, "greeter"),
        (NOTICE, "notice"),
        (EACH, "each"),
        (TIDY, "tidy"),
    ] {
        support::install_program(&service.handle, source).await;
        for Client { uid, exe } in [this_client().await, stranger()] {
            let allow = Call::Allow {
                program: program.to_owned(),
                uid,
                exe,
                access: Access::Launch,
            };
            service.handle.call(allow).await.unwrap();
        }
    }
    let endpoint = Endpoint::from_shared(format!("unix://{}", api.display())).unwrap();
    let narrow = endpoint
        .clone()
        .initial_stream_window_size(1_024)
        .initial_connection_window_size(1_024);
    Fixture {
        _state: state,
        _root: root,
        service,
        pool,
        client: KernelClient::new(endpoint.connect().await.unwrap()),
        slow: KernelClient::new(narrow.connect().await.unwrap()),
        control,
    }
}

impl Fixture {
    async fn digest(&self, source: &str) -> String {
        support::install_program(&self.service.handle, source)
            .await
            .digest
    }

    async fn launch(&mut self, source: &str) -> u64 {
        let request = LaunchRequest {
            program: support::compile(source).unwrap().name,
            digest: self.digest(source).await,
            ..LaunchRequest::default()
        };
        self.client.launch(request).await.unwrap().into_inner().job
    }

    async fn describe(&mut self, program: &str) -> DescribeReply {
        let request = DescribeRequest {
            program: program.to_owned(),
        };
        self.client.describe(request).await.unwrap().into_inner()
    }

    async fn launch_tidy(&mut self) -> u64 {
        let request = LaunchRequest {
            program: "tidy".to_owned(),
            digest: self.describe("tidy").await.digest,
            ..LaunchRequest::default()
        };
        self.client.launch(request).await.unwrap().into_inner().job
    }

    async fn events(&mut self, job: Option<u64>) -> Streaming<JobEvent> {
        let request = EventsRequest { job };
        self.client.events(request).await.unwrap().into_inner()
    }

    async fn launch_as_stranger(&self) -> JobId {
        let launch = Launch {
            program: "two".to_owned(),
            digest: digest(TWO),
            arguments: Arguments::Json(Default::default()),
            request_id: String::new(),
            public: Vec::new(),
            confidential: Vec::new(),
        };
        self.service
            .handle
            .launch(stranger(), launch)
            .await
            .unwrap()
    }

    async fn run_as_operator(&self) -> JobId {
        let operator = Client {
            uid: 1000,
            exe: Some("/usr/bin/grusmi".to_owned()),
        };
        let run = Call::RunProgram {
            name: "two".to_owned(),
            digest: None,
            arguments: Default::default(),
            confidential: Vec::new(),
            request_id: None,
        };
        let launched = self.service.handle.registry(operator, run).await.unwrap();
        serde_json::from_value::<Launched>(launched).unwrap().job
    }

    async fn until_done(&self, job: u64) {
        wait_until(&self.service.handle, |result| {
            result
                .jobs
                .iter()
                .any(|row| row.job == JobId(job) && row.state == "done")
        })
        .await;
    }
}

async fn next(stream: &mut Streaming<JobEvent>) -> Result<Option<JobEvent>, Status> {
    tokio::time::timeout(Duration::from_secs(20), stream.message())
        .await
        .expect("no event in time")
}

fn name(event: &JobEvent) -> String {
    match event.event.as_ref().expect("an event without a kind") {
        Event::Subscribed(_) => "subscribed".to_owned(),
        Event::InstructionStarted(event) => format!("start {}", event.line),
        Event::InstructionEnded(event) => format!("end {}", event.line),
        Event::Finished(finished) => format!("finished {}", finished.state().as_str_name()),
        other => format!("{other:?}"),
    }
}

async fn rest(stream: &mut Streaming<JobEvent>) -> Vec<JobEvent> {
    let mut seen = Vec::new();
    while let Some(event) = next(stream).await.unwrap() {
        seen.push(event);
    }
    seen
}

fn names(events: &[JobEvent]) -> Vec<String> {
    events.iter().map(name).collect()
}

const WHOLE: [&str; 6] = [
    "subscribed",
    "start 3",
    "end 3",
    "start 4",
    "end 4",
    "finished JOB_STATE_DONE",
];

#[tokio::test]
async fn a_job_stream_ends_with_its_result() {
    let mut fixture = fixture().await;
    fixture.pool.hold("Program two, line 3");
    let job = fixture.launch(TWO).await;
    let mut stream = fixture.events(Some(job)).await;
    let first = next(&mut stream).await.unwrap().unwrap();
    assert_eq!((name(&first).as_str(), first.job), ("subscribed", job));

    fixture.pool.release("Program two, line 3");

    let seen = rest(&mut stream).await;
    assert_eq!(names(&seen), WHOLE[1..]);
    assert!(seen.iter().all(|event| event.job == job));
    let Some(Event::Finished(result)) = seen.last().and_then(|event| event.event.clone()) else {
        panic!("{seen:?}");
    };
    let waited = fixture.client.wait(WaitRequest { job }).await.unwrap();
    let waited = waited.into_inner();
    assert_eq!(waited.output_json, "\"said\"");
    assert_eq!(
        result,
        JobFinished {
            state: waited.state,
            failure: waited.failure,
            blocked: waited.blocked,
        }
    );
}

#[tokio::test]
async fn subscribing_late_replays_the_instructions_once() {
    let mut fixture = fixture().await;
    fixture.pool.hold("Program two, line 4");
    let job = fixture.launch(TWO).await;
    for _ in 0..500 {
        if !fixture.pool.served("Program two, line 4").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let mut stream = fixture.events(Some(job)).await;
    let first = next(&mut stream).await.unwrap().unwrap();
    fixture.pool.release("Program two, line 4");

    let mut seen = vec![first];
    seen.extend(rest(&mut stream).await);
    assert_eq!(names(&seen), WHOLE);
}

#[tokio::test]
async fn the_stream_of_a_finished_job_replays_and_ends() {
    let mut fixture = fixture().await;
    let job = fixture.launch(TWO).await;
    fixture.until_done(job).await;

    let mut stream = fixture.events(Some(job)).await;

    assert_eq!(names(&rest(&mut stream).await), WHOLE);
}

#[tokio::test]
async fn a_client_stream_covers_jobs_launched_later() {
    let mut fixture = fixture().await;
    let before = fixture.launch(TWO).await;
    fixture.until_done(before).await;
    let mut stream = fixture.events(None).await;
    let first = next(&mut stream).await.unwrap().unwrap();
    assert_eq!((name(&first).as_str(), first.job), ("subscribed", 0));

    let jobs = [fixture.launch(TWO).await, fixture.launch(TWO).await];

    let mut seen = Vec::new();
    while seen
        .iter()
        .filter(|event| name(event).starts_with("finished"))
        .count()
        < 2
    {
        seen.push(next(&mut stream).await.unwrap().unwrap());
    }
    for job in jobs {
        let mine: Vec<JobEvent> = seen
            .iter()
            .filter(|event| event.job == job)
            .cloned()
            .collect();
        assert_eq!(names(&mine), WHOLE[1..]);
    }
    assert!(seen.iter().all(|event| event.job != before), "{seen:?}");
}

#[tokio::test]
async fn a_client_stream_never_carries_the_jobs_of_another() {
    let mut fixture = fixture().await;
    let mut stream = fixture.events(None).await;
    next(&mut stream).await.unwrap().unwrap();
    for job in [
        fixture.launch_as_stranger().await,
        fixture.run_as_operator().await,
    ] {
        fixture.until_done(job.0).await;
    }

    let mine = fixture.launch(TWO).await;

    let mut seen = Vec::new();
    while !seen.iter().any(|event| name(event).starts_with("finished")) {
        seen.push(next(&mut stream).await.unwrap().unwrap());
    }
    assert!(seen.iter().all(|event| event.job == mine), "{seen:?}");
}

#[tokio::test]
async fn the_stream_of_a_job_of_another_client_is_not_found() {
    let mut fixture = fixture().await;
    let theirs = fixture.launch_as_stranger().await.0;

    for job in [theirs, 99] {
        let request = EventsRequest { job: Some(job) };
        let status = fixture.client.events(request).await.unwrap_err();
        assert_eq!(status.code(), Code::NotFound);
        assert_eq!(status.message(), format!("no job {job}"));
    }
}

#[tokio::test]
async fn a_slow_client_is_cut_and_the_job_goes_on() {
    let mut fixture = fixture().await;
    fixture.pool.hold("Program noisy");
    let job = fixture.launch(NOISY).await;
    let mut streams = Vec::new();
    for job in [Some(job), None] {
        let request = EventsRequest { job };
        streams.push(fixture.slow.events(request).await.unwrap().into_inner());
    }

    fixture.pool.release("Program noisy");
    fixture.until_done(job).await;

    for mut stream in streams {
        let mut events = 0;
        let status = loop {
            match next(&mut stream).await {
                Ok(Some(_)) => events += 1,
                Ok(None) => panic!("the slow client kept up after {events} events"),
                Err(status) => break status,
            }
        };
        assert_eq!(status.code(), Code::ResourceExhausted, "{status:?}");
        assert_eq!(
            status.message(),
            "the client reads too slowly; subscribe again"
        );
        assert!((1_024..2 * CALLS * TURNS).contains(&events), "{events}");
    }
    let result = fixture.client.wait(WaitRequest { job }).await.unwrap();
    assert_eq!(result.into_inner().state, JobState::Done as i32);
}

impl Fixture {
    async fn echo(&self, length: usize) -> u64 {
        let mood = json!("x".repeat(length)).to_string();
        let launch = Launch {
            program: "echo".to_owned(),
            digest: digest(ECHO),
            arguments: Arguments::Json([("mood".to_owned(), mood)].into_iter().collect()),
            request_id: String::new(),
            public: vec!["mood".to_owned()],
            confidential: Vec::new(),
        };
        let client = this_client().await;
        self.service.handle.launch(client, launch).await.unwrap().0
    }

    async fn speak(&mut self, mood: &str, public: bool) -> u64 {
        let request = LaunchRequest {
            program: "speaker".to_owned(),
            digest: digest(SPEAKER),
            arguments_json: [("mood".to_owned(), json!(mood).to_string())].into(),
            confidential: (!public).then(|| "mood".to_owned()).into_iter().collect(),
            ..LaunchRequest::default()
        };
        self.client.launch(request).await.unwrap().into_inner().job
    }
}

async fn finished(stream: &mut Streaming<JobEvent>, job: u64) -> JobFinished {
    loop {
        let message = next(stream).await.unwrap().unwrap();
        if let (true, Some(Event::Finished(finished))) = (message.job == job, message.event) {
            return finished;
        }
    }
}

#[tokio::test]
async fn an_output_of_any_size_never_breaks_the_stream_of_the_client() {
    let mut fixture = fixture().await;
    let mut stream = fixture.events(None).await;
    let mut wide = fixture
        .client
        .clone()
        .max_decoding_message_size(MAX_MESSAGE_BYTES);

    let endless = fixture.echo(MAX_MESSAGE_BYTES).await;
    let calm = fixture.echo(LONG).await;
    let angry = fixture.speak("angry", true).await;

    assert_eq!(finished(&mut stream, endless).await.state(), JobState::Done);
    let refused = wide.wait(WaitRequest { job: endless }).await.unwrap_err();
    assert_eq!(refused.code(), Code::ResourceExhausted);
    let message = refused.message();
    let limit = format!(" bytes and a message carries at most {MAX_MESSAGE_BYTES}");
    let start = format!("the result of job {endless} takes ");
    let size = message
        .strip_prefix(&start)
        .and_then(|rest| rest.strip_suffix(&limit))
        .unwrap_or_else(|| panic!("{message}"));
    assert!(size.parse::<usize>().unwrap() > MAX_MESSAGE_BYTES);
    assert_eq!(finished(&mut stream, calm).await.state(), JobState::Done);
    let whole = wide.wait(WaitRequest { job: calm }).await.unwrap();
    assert_eq!(whole.into_inner().output_json.len(), LONG + 2);
    let failed = finished(&mut stream, angry).await;
    let whole = wide.wait(WaitRequest { job: angry }).await.unwrap();
    let whole = whole.into_inner().failure;
    let shown = failed.failure.strip_suffix('…').unwrap();
    assert!(whole.starts_with(shown) && whole.len() > 2 * LONG_REASON);
    assert!((1_000..=4_096).contains(&shown.len()), "{}", shown.len());
}

#[tokio::test]
async fn a_request_over_the_message_limit_is_refused() {
    let mut fixture = fixture().await;
    let mut request = LaunchRequest {
        program: "speaker".to_owned(),
        digest: digest(SPEAKER),
        ..LaunchRequest::default()
    };
    let mood = json!("x".repeat(LONG)).to_string();
    request.arguments_json.insert("mood".to_owned(), mood);
    fixture.client.launch(request.clone()).await.unwrap();

    let mood = "x".repeat(MAX_MESSAGE_BYTES);
    request.arguments_json.insert("mood".to_owned(), mood);
    let status = fixture.client.launch(request).await.unwrap_err();

    assert_eq!(status.code(), Code::OutOfRange, "{status:?}");
}

#[tokio::test]
async fn denials_and_approvals_reach_the_client() {
    let mut fixture = fixture().await;
    let mut stream = fixture.events(None).await;
    next(&mut stream).await.unwrap().unwrap();
    let job = fixture.launch(WRITER).await;

    let mut seen = Vec::new();
    while !seen
        .iter()
        .any(|event| matches!(event, Some(Event::Waiting(_))))
    {
        seen.push(next(&mut stream).await.unwrap().unwrap().event);
    }

    let blocked: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            Some(Event::Blocked(blocked)) => Some(blocked.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(blocked.len(), 1, "{seen:?}");
    assert_eq!(blocked[0].line, Some(4));
    assert_eq!(
        blocked[0].block,
        Some(Block {
            operation: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            cause: BlockCause::Scope as i32,
        })
    );
    let waiting = Event::Waiting(Waiting {
        request: "fs.write out/a.txt (rule writes)".to_owned(),
        approval: true,
        item: None,
    });
    assert_eq!(seen.last().unwrap(), &Some(waiting.clone()));
    let mut late = fixture.events(Some(job)).await;
    let mut replayed = Vec::new();
    while !replayed.contains(&Some(waiting.clone())) {
        replayed.push(next(&mut late).await.unwrap().unwrap().event);
    }
    assert!(replayed.contains(&Some(Event::Blocked(blocked[0].clone()))));
}

#[tokio::test]
async fn a_question_reaches_the_client_without_its_text() {
    let mut fixture = fixture().await;
    let job = fixture.launch(ASKER).await;
    let mut stream = fixture.events(Some(job)).await;
    let waiting = loop {
        let event = next(&mut stream).await.unwrap().unwrap().event;
        if let Some(Event::Waiting(waiting)) = event {
            break waiting;
        }
    };
    assert_eq!(
        waiting,
        Waiting {
            request: "sys_request_human".to_owned(),
            approval: false,
            item: None,
        }
    );
    let shown = support::ps(&fixture.service.handle).await;
    let row = shown.jobs.iter().find(|row| row.job == JobId(job)).unwrap();
    assert_eq!(row.question.as_deref(), Some("is hunter2 the password?"));
}

#[tokio::test]
async fn a_stopped_daemon_ends_the_stream_as_unavailable() {
    let mut fixture = fixture().await;
    let mut stream = fixture.events(None).await;
    next(&mut stream).await.unwrap().unwrap();

    fixture.service.handle.stop();

    let status = next(&mut stream).await.unwrap_err();
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
}

async fn seen_by_the_operator(control: &Path, job: u64) -> (String, bool) {
    let mut stream = UnixStream::connect(control).await.unwrap();
    let attach = json!({ "jsonrpc": "2.0", "id": 1, "method": "attach", "params": { "job": job } });
    let line = format!("{attach}\n");
    stream.write_all(line.as_bytes()).await.unwrap();
    let mut lines = BufReader::new(stream).lines();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line());
        let line = line.await.unwrap().unwrap().unwrap();
        if let ServerLine::Event(control::PlacedEvent {
            event:
                control::JobEvent::InstructionEnded {
                    excerpt,
                    confidential,
                    ..
                },
            ..
        }) = ServerLine::parse(&line).unwrap()
        {
            return (excerpt, confidential);
        }
    }
}

#[tokio::test]
async fn a_confidential_excerpt_reaches_the_operator_and_never_a_client() {
    let mut fixture = fixture().await;
    for (confidential, sent) in [(vec!["who".to_owned()], ""), (Vec::new(), "said")] {
        let request = LaunchRequest {
            program: "greeter".to_owned(),
            digest: digest(GREETER),
            arguments_json: [("who".to_owned(), "\"Ana\"".to_owned())].into(),
            confidential,
            ..LaunchRequest::default()
        };
        let launched = fixture.client.launch(request).await.unwrap();
        let job = launched.into_inner().job;
        let mut stream = fixture.events(Some(job)).await;
        let excerpts: Vec<String> = rest(&mut stream)
            .await
            .into_iter()
            .filter_map(|event| match event.event {
                Some(Event::InstructionEnded(ended)) => Some(ended.excerpt),
                _ => None,
            })
            .collect();
        assert_eq!(excerpts, [sent]);
        assert_eq!(
            seen_by_the_operator(&fixture.control, job).await,
            ("said".to_owned(), sent.is_empty())
        );
    }
}

#[tokio::test]
async fn a_confidential_failure_reaches_the_result_and_never_an_event() {
    let mut fixture = fixture().await;
    let mut whole = fixture.events(None).await;
    let job = fixture.speak("angry", false).await;
    let mut single = fixture.events(Some(job)).await;
    for stream in [&mut whole, &mut single] {
        let event = finished(stream, job).await;
        assert_eq!(event.state(), JobState::Failed);
        assert_eq!(
            event.failure,
            "the reason is confidential; wait for the job to read it"
        );
    }
    let result = fixture.client.wait(WaitRequest { job }).await.unwrap();
    assert!(result.into_inner().failure.starts_with("line 4: "));
}

#[tokio::test]
async fn a_client_never_receives_what_the_operator_was_told() {
    let mut fixture = fixture().await;
    let job = fixture.launch(NOTICE).await;
    fixture.until_done(job).await;
    let mut stream = fixture.events(Some(job)).await;
    let seen = rest(&mut stream).await;
    assert_eq!(
        names(&seen),
        ["subscribed", "start 3", "end 3", "finished JOB_STATE_DONE"]
    );
    let ended = seen.iter().find_map(|event| match &event.event {
        Some(Event::InstructionEnded(ended)) => Some(ended.excerpt.clone()),
        _ => None,
    });
    assert_eq!(ended.as_deref(), Some(""));
}

fn placed(event: &JobEvent) -> String {
    let of = |item: &Option<Item>| {
        item.as_ref()
            .map(|item| format!(" ({}/{})", item.number, item.total))
            .unwrap_or_default()
    };
    match event.event.as_ref().unwrap() {
        Event::InstructionStarted(started) => {
            format!("start {}{}", started.line, of(&started.item))
        }
        Event::InstructionEnded(ended) => format!("end {}{}", ended.line, of(&ended.item)),
        Event::Blocked(blocked) => format!("blocked {}{}", blocked.line(), of(&blocked.item)),
        Event::LoopAdvanced(moved) => format!(
            "advanced {} {:?} {}/{}",
            moved.line, moved.text, moved.done, moved.total
        ),
        _ => name(event),
    }
}

#[tokio::test]
async fn the_events_of_a_loop_tell_the_item_and_how_far_it_went() {
    let mut fixture = fixture().await;
    let request = DescribeRequest {
        program: "each".to_owned(),
    };
    let described = fixture.client.describe(request).await.unwrap().into_inner();
    let named = |public: bool| {
        if public {
            vec!["notes".to_owned()]
        } else {
            Vec::new()
        }
    };
    for public in [true, false] {
        let request = LaunchRequest {
            program: "each".to_owned(),
            digest: described.digest.clone(),
            arguments_json: [("notes".to_owned(), r#"["x","y"]"#.to_owned())].into(),
            public: named(public),
            confidential: named(!public),
            ..LaunchRequest::default()
        };
        let job = fixture.client.launch(request).await.unwrap();
        let mut stream = fixture.events(Some(job.into_inner().job)).await;
        let seen: Vec<String> = rest(&mut stream).await.iter().map(placed).collect();
        let advance = |done: u32| format!("advanced 6 \"For each note in {{notes}}\" {done}/2");
        assert_eq!(
            seen,
            [
                "subscribed",
                "start 5",
                "end 5",
                &advance(0),
                "start 7 (1/2)",
                "end 7 (1/2)",
                "start 8 (1/2)",
                "blocked 8 (1/2)",
                "end 8 (1/2)",
                &advance(1),
                "start 7 (2/2)",
                "end 7 (2/2)",
                "start 8 (2/2)",
                "blocked 8 (2/2)",
                "end 8 (2/2)",
                &advance(2),
                "finished JOB_STATE_DONE",
            ],
            "public: {public}"
        );
    }
}

#[tokio::test]
async fn a_description_tells_what_repeats() {
    let mut fixture = fixture().await;
    let request = DescribeRequest {
        program: "each".to_owned(),
    };
    let described = fixture.client.describe(request).await.unwrap().into_inner();

    let permissions: Vec<_> = described
        .permissions
        .iter()
        .map(|known| (known.can.as_str(), &known.lines[..], &known.repeats[..]))
        .collect();
    let expected: [(&str, &[u32], &[u32]); 2] = [
        ("fs.read in a.txt", &[5, 7], &[7]),
        ("fs.write in out/", &[8], &[8]),
    ];
    assert_eq!(permissions, expected);
    let actions: Vec<_> = described
        .actions
        .iter()
        .map(|action| (action.can.as_str(), &action.lines[..], &action.repeats[..]))
        .collect();
    assert_eq!(actions, expected);
    let models: Vec<_> = described
        .models
        .iter()
        .map(|model| (model.line, model.repeats))
        .collect();
    assert_eq!(models, [(8, true)]);
}

fn begun(tool: &str, target: &str, left: u32) -> Event {
    Event::ToolStarted(ToolStarted {
        tool: tool.to_owned(),
        line: Some(3),
        target: target.to_owned(),
        actions_left: Some(left),
        item: None,
    })
}

fn over(tool: &str, target: &str, left: u32, outcome: ActionOutcome) -> Event {
    Event::ToolFinished(ToolFinished {
        tool: tool.to_owned(),
        line: Some(3),
        target: target.to_owned(),
        actions_left: Some(left),
        outcome: outcome.into(),
        item: None,
    })
}

#[tokio::test]
async fn every_action_of_an_agent_is_an_event_and_a_secret_hides_its_target() {
    let mut fixture = fixture().await;
    let job = fixture.launch_tidy().await;
    fixture.until_done(job).await;
    let mut stream = fixture.events(Some(job)).await;
    let seen = rest(&mut stream).await;
    let actions: Vec<Event> = seen
        .into_iter()
        .filter_map(|event| event.event)
        .filter(|event| {
            matches!(
                event,
                Event::ToolStarted(_) | Event::ToolFinished(_) | Event::Blocked(_)
            )
        })
        .collect();
    assert_eq!(
        actions,
        [
            begun("fs.read", "a.txt", 4),
            over("fs.read", "a.txt", 4, ActionOutcome::Done),
            begun("fs.read", "", 3),
            over("fs.read", "", 3, ActionOutcome::Done),
            Event::Blocked(Blocked {
                line: Some(3),
                block: Some(Block {
                    operation: "fs.write".to_owned(),
                    target: String::new(),
                    cause: BlockCause::Scope.into(),
                }),
                item: None,
            }),
            over("fs.write", "", 2, ActionOutcome::Blocked),
            Event::Blocked(Blocked {
                line: Some(3),
                block: Some(Block {
                    operation: "unknown operation".to_owned(),
                    target: String::new(),
                    cause: BlockCause::Grant.into(),
                }),
                item: None,
            }),
            over("unknown operation", "", 1, ActionOutcome::Blocked),
        ]
    );
}

#[tokio::test]
async fn an_action_that_happens_now_is_told_only_once() {
    let mut fixture = fixture().await;
    let mut stream = fixture.events(None).await;
    next(&mut stream).await.unwrap().unwrap();
    fixture.launch_tidy().await;
    let mut told = Vec::new();
    loop {
        match next(&mut stream).await.unwrap().unwrap().event.unwrap() {
            Event::Finished(_) => break,
            Event::ToolStarted(event) => told.push((event.tool, event.actions_left)),
            _ => {}
        }
    }
    let read = |left| ("fs.read".to_owned(), Some(left));
    assert_eq!(told, [read(4), read(3)]);
}

#[tokio::test]
async fn describing_a_program_tells_what_its_agent_may_do() {
    let mut fixture = fixture().await;
    let resource = |place: &str, modes: &[&str]| Resource {
        place: place.to_owned(),
        modes: modes.iter().map(ToString::to_string).collect(),
        destinations: Vec::new(),
    };
    assert_eq!(
        fixture.describe("tidy").await.models,
        [ModelStep {
            line: 3,
            tools: vec![
                "fs.list in out/".to_owned(),
                "fs.read in a.txt".to_owned(),
                "fs.read in out/".to_owned(),
                "fs.write in out/".to_owned(),
            ],
            can_send: false,
            agent: Some(Agent {
                resources: vec![
                    resource("out/", &["observe", "change"]),
                    resource("a.txt", &["observe"]),
                ],
                actions: Some(5),
                minutes: None,
                messages: None,
                sends_to: Vec::new(),
            }),
            repeats: false,
        }]
    );
}
