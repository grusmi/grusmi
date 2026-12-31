mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use grusmi_abi::control::{Access, Call, Client};
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::{CpuResponse, Finish, ToolCall, Usage};
use grusmi_proto::v1::job_event::Event;
use grusmi_proto::v1::kernel_client::KernelClient;
use grusmi_proto::v1::{
    EventsRequest, JobEvent, JobFinished, JobResult, LaunchRequest, WaitRequest,
};
use grusmid::{Service, launch_with_api, peer_client};
use serde_json::json;
use support::{Reply, Titled, WithHttp, call, exit, fork, install_program, pool, with_file};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tonic::Streaming;
use tonic::transport::{Channel, Endpoint};

const SECRET: &str = "hunter2";
const HIDDEN: &str = "the reason is confidential; wait for the job to read it";
const RULES: &str = "\n[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"no-denied\"\nop = \"fs.write\"\npath = \"out/denied/**\"\naction = \"deny\"\n[[profiles.guarded.rules]]\nname = \"asked\"\nop = \"fs.write\"\npath = \"out/asked/**\"\naction = \"ask\"\ntimeout = \"10m\"\n\n[users.cli]\ncapabilities = [\"tool:*\"]\nprofile = \"guarded\"\n";
const FAMILY: &str = "Program family\nCan fs.read, fs.write in out/, sys_clone\nInput topic (public): a topic\n\nWork on {topic}, into result\nReturn result\n";
const TWINS: &str = "Program twins\nCan fs.write in out/\nInput secret (public): a secret\nInput open (public): a topic\n\nIn parallel:\n  Work on {secret}\n  Work on {open}, into b\nReturn b\n";

const INVENTOR: &str = "Program inventor\nInput topic (public): a topic\n\nWork on {topic}, into result\nReturn result\n";
const CALLER: &str = "Program caller\nCan http.get on api.example.com, site.write\nInput topic (public): a topic\nShare topic with api.example.com\nWork on {topic}, into result\nReturn result\n";

fn single(name: &str) -> String {
    format!(
        "Program {name}\nCan fs.write in out/\nInput topic (public): a topic\n\nWork on {{topic}}, into result\nReturn result\n"
    )
}

fn write(step: usize, path: &str) -> Reply {
    call(step, "fs.write", json!({ "path": path, "content": "x" }))
}

fn failed(step: usize, reason: &str) -> Reply {
    call(
        step,
        "sys_exit",
        json!({ "outcome": "failed", "reason": reason }),
    )
}

fn over_the_budget(step: usize) -> Reply {
    Ok(CpuResponse {
        text: None,
        tool_calls: vec![ToolCall {
            id: format!("call_{step}_0"),
            name: "fs.write".to_owned(),
            arguments: json!({ "path": "out/ok.txt", "content": "x" }),
        }],
        finish: Finish::ToolCalls,
        usage: Usage {
            input: 250_000,
            output: 0,
            cached_input: None,
            cache_written: None,
        },
        echo: None,
    })
}

fn family(step: usize, answers: &[String]) -> Reply {
    let is_child = answers
        .iter()
        .any(|text| text.starts_with("clone returned 0"));
    match (is_child, step) {
        (false, 0) => fork(step, json!({})),
        (false, _) => exit(step, "all good"),
        (true, 1) => call(step, "fs.read", json!({ "path": "secret.txt" })),
        (true, 2) => write(step, "hunter2.txt"),
        (true, 3) => write(step, "out/denied/hunter2.txt"),
        (true, _) => failed(step, "hunter2 failed"),
    }
}

fn answer(prompt: &str, _: usize, step: usize, answers: &[String]) -> Reply {
    let is = |name: &str| prompt.starts_with(&format!("Program {name}."));
    match step {
        0 if is("caller") => call(
            step,
            "http.get",
            json!({ "url": "http://[2001:db8::7]:8080/hunter2" }),
        ),
        1 if is("caller") => call(
            step,
            "site.write",
            json!({ "path": "hunter2.txt", "content": "x" }),
        ),
        _ if is("family") => family(step, answers),
        0 if is("inventor") => call(step, "shell.hunter2", json!({})),
        1 if is("inventor") => over_the_budget(step),
        0 if is("asker") => write(step, "out/asked/hunter2.txt"),
        0 if is("blocked") || is("spender") => write(step, "hunter2.txt"),
        1 if is("spender") => over_the_budget(step),
        _ if is("twins") && prompt.contains("Variable open") => failed(step, "nothing here"),
        _ if is("twins") => exit(step, "fine"),
        _ => failed(step, "hunter2 is wrong"),
    }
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
    let (files, site) = (root.join("files"), root.join("site"));
    format!(
        "[[nodes]]\nname = \"wide\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"m\"\n[nodes.core]\nconcurrency = 4\n\n[[nodes]]\nname = \"files\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = {files:?}\n\n[[nodes]]\nname = \"site\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nconfidential = \"false\"\nroot = {site:?}\n\n[[nodes]]\nname = \"web\"\ndriver = \"http\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nhosts = \"api.example.com\"\n{RULES}"
    )
}

struct Fixture {
    state: TempDir,
    root: TempDir,
    service: Service,
    client: KernelClient<Channel>,
}

struct Seen {
    live: Vec<JobEvent>,
    replayed: Vec<JobEvent>,
    result: JobResult,
    control: String,
}

fn control(state: &TempDir) -> PathBuf {
    state.path().join("grusmi.sock")
}

async fn serve(state: &TempDir, root: &TempDir) -> (Service, KernelClient<Channel>) {
    let file = configuration(root.path());
    let (cores, _) = pool(&file, answer as Titled);
    let api = state.path().join("api.sock");
    let service = launch_with_api(
        with_file(state, &file),
        &control(state),
        &api,
        WithHttp(cores),
    )
    .await
    .unwrap();
    let endpoint = Endpoint::from_shared(format!("unix://{}", api.display())).unwrap();
    let client = KernelClient::new(endpoint.connect().await.unwrap());
    (service, client)
}

async fn next(stream: &mut Streaming<JobEvent>) -> Option<JobEvent> {
    tokio::time::timeout(Duration::from_secs(20), stream.message())
        .await
        .expect("no event in time")
        .unwrap()
}

fn is_final(event: &JobEvent) -> bool {
    matches!(event.event, Some(Event::Finished(_)))
}

async fn until_the_end(stream: &mut Streaming<JobEvent>, job: u64) -> Vec<JobEvent> {
    let mut seen = Vec::new();
    while !seen.last().is_some_and(is_final) {
        let event = next(stream).await.expect("the stream ended early");
        if event.job == job {
            seen.push(event);
        }
    }
    seen
}

fn end_of(events: &[JobEvent]) -> &JobFinished {
    match &events.last().unwrap().event {
        Some(Event::Finished(finished)) => finished,
        other => panic!("{other:?}"),
    }
}

impl Fixture {
    async fn start() -> Fixture {
        let (state, root) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        for folder in ["files", "site"] {
            std::fs::create_dir(root.path().join(folder)).unwrap();
        }
        std::fs::write(root.path().join("files/secret.txt"), "top secret").unwrap();
        let (service, client) = serve(&state, &root).await;
        let me = this_client().await;
        let sources = [
            FAMILY.to_owned(),
            TWINS.to_owned(),
            CALLER.to_owned(),
            INVENTOR.to_owned(),
            single("asker"),
            single("blocked"),
            single("spender"),
        ];
        for source in &sources {
            let name = support::compile(source).unwrap().name;
            install_program(&service.handle, source).await;
            service
                .handle
                .call(Call::Allow {
                    program: name,
                    uid: me.uid,
                    exe: me.exe.clone(),
                    access: Access::Launch,
                })
                .await
                .unwrap();
        }
        Fixture {
            state,
            root,
            service,
            client,
        }
    }

    async fn restart(self) -> Fixture {
        let Fixture {
            state,
            root,
            service,
            ..
        } = self;
        service.stop().await.unwrap();
        let (service, client) = serve(&state, &root).await;
        Fixture {
            state,
            root,
            service,
            client,
        }
    }

    async fn events(&mut self, job: Option<u64>) -> Streaming<JobEvent> {
        let request = EventsRequest { job };
        self.client.events(request).await.unwrap().into_inner()
    }

    async fn replayed(&mut self, job: u64) -> Vec<JobEvent> {
        let mut stream = self.events(Some(job)).await;
        until_the_end(&mut stream, job).await
    }

    async fn deny_what_waits(&self) {
        let operator = Client {
            uid: 1000,
            exe: None,
        };
        let items = self.service.handle.registry(operator, Call::Inbox).await;
        let items: Vec<InboxItem> = serde_json::from_value(items.unwrap()).unwrap();
        let [
            InboxItem::Approval {
                job,
                pid,
                request,
                call,
                ..
            },
        ] = &items[..]
        else {
            panic!("{items:?}");
        };
        self.service
            .handle
            .call(Call::Approve {
                job: *job,
                pid: *pid,
                request: request.clone(),
                call: call.clone(),
                deny: true,
            })
            .await
            .unwrap();
    }

    async fn seen_by_the_operator(&self, job: u64) -> String {
        let mut stream = UnixStream::connect(control(&self.state)).await.unwrap();
        let attach =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "attach", "params": { "job": job } });
        stream
            .write_all(format!("{attach}\n").as_bytes())
            .await
            .unwrap();
        let mut lines = BufReader::new(stream).lines();
        let mut seen = String::new();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line());
            let line = line.await.unwrap().unwrap().unwrap();
            seen.push_str(&line);
            if line.contains("\"result\"") {
                return seen;
            }
        }
    }

    async fn run(&mut self, name: &str, source: &str, public: &[&str]) -> Seen {
        let executable = support::compile(source).unwrap();
        let mut stream = self.events(None).await;
        let request = LaunchRequest {
            program: name.to_owned(),
            digest: support::install_program(&self.service.handle, source)
                .await
                .digest,
            arguments_json: executable
                .inputs
                .iter()
                .map(|input| (input.name.clone(), "\"x\"".to_owned()))
                .collect(),
            confidential: executable
                .inputs
                .iter()
                .map(|input| input.name.clone())
                .filter(|name| !public.contains(&name.as_str()))
                .collect(),
            ..LaunchRequest::default()
        };
        let job = self.client.launch(request).await.unwrap().into_inner().job;
        let mut live = Vec::new();
        while !live.last().is_some_and(is_final) {
            let event = next(&mut stream).await.unwrap();
            if event.job != job {
                continue;
            }
            if matches!(event.event, Some(Event::Waiting(_))) {
                self.deny_what_waits().await;
            }
            live.push(event);
        }
        let result = self.client.wait(WaitRequest { job }).await.unwrap();
        Seen {
            live,
            replayed: self.replayed(job).await,
            result: result.into_inner(),
            control: self.seen_by_the_operator(job).await,
        }
    }
}

fn blocked_targets(events: &[JobEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            Some(Event::Blocked(blocked)) => Some(blocked.block.clone().unwrap().target),
            _ => None,
        })
        .collect()
}

fn requests(events: &[JobEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            Some(Event::Waiting(waiting)) => Some(waiting.request.clone()),
            _ => None,
        })
        .collect()
}

fn hides_the_secret(seen: &Seen) {
    for events in [&seen.live, &seen.replayed] {
        assert!(!format!("{events:?}").contains(SECRET), "{events:?}");
    }
    assert!(seen.control.contains(SECRET), "{}", seen.control);
}

#[tokio::test]
async fn the_blocks_of_a_confidential_child_never_reach_an_event() {
    let mut fixture = Fixture::start().await;
    let seen = fixture.run("family", FAMILY, &["topic"]).await;
    assert_eq!(blocked_targets(&seen.live), ["", ""]);
    assert_eq!(blocked_targets(&seen.replayed), ["", ""]);
    hides_the_secret(&seen);
}

#[tokio::test]
async fn the_ipv6_host_of_a_confidential_process_is_hidden_from_a_client() {
    let mut fixture = Fixture::start().await;
    let seen = fixture.run("caller", CALLER, &[]).await;
    let host = "2001:db8::7";
    for events in [&seen.live, &seen.replayed] {
        assert_eq!(blocked_targets(events), ["", ""]);
        assert!(!format!("{events:?}").contains(host), "{events:?}");
    }
    assert!(seen.control.contains(host), "{}", seen.control);
    assert_eq!(seen.result.blocked[0].target, format!("[{host}]"));
    hides_the_secret(&seen);

    let open = fixture.run("caller", CALLER, &["topic"]).await;
    assert_eq!(blocked_targets(&open.live), [format!("[{host}]")]);
}

#[tokio::test]
async fn an_approval_of_a_confidential_process_names_only_its_operation() {
    let mut fixture = Fixture::start().await;
    let seen = fixture.run("asker", &single("asker"), &[]).await;
    assert_eq!(requests(&seen.live), ["fs.write"]);
    hides_the_secret(&seen);
}

#[tokio::test]
async fn a_failure_of_the_kernel_after_a_confidential_block_is_hidden() {
    let mut fixture = Fixture::start().await;
    let seen = fixture.run("spender", &single("spender"), &[]).await;
    assert_eq!(end_of(&seen.live).failure, HIDDEN);
    assert_eq!(end_of(&seen.replayed), end_of(&seen.live));
    hides_the_secret(&seen);
    assert!(seen.result.failure.contains("fs.write hunter2.txt"));
    assert!(seen.result.failure.contains("budget"));
    assert_eq!(seen.result.blocked[0].target, "hunter2.txt");
}

#[tokio::test]
async fn the_blocks_of_a_finished_event_are_hidden_with_its_reason() {
    let mut fixture = Fixture::start().await;
    let seen = fixture.run("blocked", &single("blocked"), &[]).await;
    let end = end_of(&seen.live);
    assert_eq!(end.failure, HIDDEN);
    assert_eq!(end.blocked.len(), 1);
    assert_eq!(
        (
            end.blocked[0].operation.as_str(),
            end.blocked[0].target.as_str()
        ),
        ("fs.write", "")
    );
    hides_the_secret(&seen);
    assert_eq!(seen.result.blocked[0].target, "hunter2.txt");
    assert!(seen.result.failure.contains("hunter2 is wrong"));
}

fn blocked_operations(events: &[JobEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            Some(Event::Blocked(blocked)) => Some(blocked.block.clone().unwrap().operation),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_operation_that_a_confidential_model_invents_is_never_named() {
    let mut fixture = Fixture::start().await;
    let seen = fixture.run("inventor", INVENTOR, &[]).await;
    for events in [&seen.live, &seen.replayed] {
        assert_eq!(blocked_operations(events), ["unknown operation"]);
        assert!(!format!("{events:?}").contains(SECRET), "{events:?}");
    }
    assert!(!format!("{:?}", seen.result).contains(SECRET));

    let open = fixture.run("inventor", INVENTOR, &["topic"]).await;
    assert_eq!(blocked_operations(&open.live), ["shell.hunter2"]);
}

#[tokio::test]
async fn a_restart_hides_the_same_as_before() {
    let mut fixture = Fixture::start().await;
    let mut jobs = Vec::new();
    for name in ["asker", "spender", "blocked"] {
        let seen = fixture.run(name, &single(name), &[]).await;
        jobs.push((seen.result.job, seen.replayed));
    }
    let seen = fixture.run("family", FAMILY, &["topic"]).await;
    jobs.push((seen.result.job, seen.replayed));
    let mut fixture = fixture.restart().await;
    for (job, before) in jobs {
        let after = fixture.replayed(job).await;
        assert_eq!(after, before);
        assert!(!format!("{after:?}").contains(SECRET), "{after:?}");
        assert!(fixture.seen_by_the_operator(job).await.contains(SECRET));
    }
}

#[tokio::test]
async fn nothing_of_a_public_process_is_hidden() {
    let mut fixture = Fixture::start().await;
    let spender = fixture.run("spender", &single("spender"), &["topic"]).await;
    let blocked = fixture.run("blocked", &single("blocked"), &["topic"]).await;
    let asker = fixture.run("asker", &single("asker"), &["topic"]).await;
    for seen in [&spender, &blocked] {
        assert_eq!(blocked_targets(&seen.live), ["hunter2.txt"]);
        assert_eq!(blocked_targets(&seen.replayed), ["hunter2.txt"]);
        assert_eq!(end_of(&seen.live).blocked[0].target, "hunter2.txt");
    }
    assert_eq!(
        requests(&asker.live),
        ["fs.write out/asked/hunter2.txt (rule asked)"]
    );
    for seen in [&spender, &blocked, &asker] {
        assert_eq!(end_of(&seen.live).failure, seen.result.failure);
    }
}

#[tokio::test]
async fn a_public_failure_next_to_a_confidential_success_is_shown() {
    let mut fixture = Fixture::start().await;
    let seen = fixture.run("twins", TWINS, &["open"]).await;
    assert_eq!(end_of(&seen.live).failure, "line 8: nothing here");
    assert_eq!(seen.result.failure, "line 8: nothing here");
}
