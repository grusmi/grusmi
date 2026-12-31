mod support;

use grusmi_abi::control::{Access, Call, Client};
use grusmi_proto::v1::job_event::Event;
use grusmi_proto::v1::kernel_client::KernelClient;
use grusmi_proto::v1::{Block, BlockCause, EventsRequest, JobState, LaunchRequest};
use grusmid::launch_with_api;
use serde_json::{Value, json};
use support::{WithHttp, call, scripted, with_file};
use tempfile::TempDir;
use tokio::net::{UnixListener, UnixStream};
use tonic::Code;
use tonic::transport::Channel;

const FETCHER: &str = "Program fetcher\nCan http.get on 127.0.0.1\nInput url (public): the page\nShare url with 127.0.0.1\nLoad {url}, into page\nReturn page\n";
const SHARER: &str = "Program fetcher\nCan http.get on 127.0.0.1\nInput url: the page\nShare url with 127.0.0.1\nLoad {url}, into page\nReturn page\n";
const LEAK: &str = "error: EPERM: confidential data cannot leave through `http.get`";
const CONFIG: &str = "[[nodes]]\nname = \"http\"\ndriver = \"http\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nhosts = \"127.0.0.1\"\n\n[users.cli]\ncapabilities = [\"tool:*\"]\n";

async fn this_client() -> Client {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("peer.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (accepted, connected) = tokio::join!(listener.accept(), UnixStream::connect(&socket));
    let (accepted, _) = accepted.unwrap();
    let _connected = connected.unwrap();
    grusmid::peer_client(&accepted).unwrap()
}

struct Setup {
    _state: TempDir,
    _service: grusmid::Service,
    script: std::sync::Arc<support::Script>,
    client: KernelClient<Channel>,
    digest: String,
}

async fn setup() -> Setup {
    setup_of(FETCHER).await
}

async fn setup_of(source: &str) -> Setup {
    let despite = ["http.get", "http.get 127.0.0.1:1"];
    let ended = json!({ "result": "fetched", "despite": despite });
    setup_with(source, CONFIG, ended).await
}

async fn setup_with(source: &str, config: &str, ended: Value) -> Setup {
    let state = TempDir::new().unwrap();
    let (cores, script) = scripted(vec![(
        "Program fetcher, line 5",
        vec![
            call(0, "http.get", json!({ "url": "http://127.0.0.1:1/" })),
            call(1, "sys_exit", ended),
        ],
    )]);
    let api_socket = state.path().join("api.sock");
    let service = launch_with_api(
        with_file(&state, config),
        &state.path().join("grusmi.sock"),
        &api_socket,
        WithHttp(cores),
    )
    .await
    .unwrap();
    let me = this_client().await;
    let installed = support::install_program(&service.handle, source).await;
    service
        .handle
        .call(Call::Allow {
            program: "fetcher".to_owned(),
            uid: me.uid,
            exe: me.exe,
            access: Access::Launch,
        })
        .await
        .unwrap();
    let client = KernelClient::connect(format!("unix://{}", api_socket.display()))
        .await
        .unwrap();
    Setup {
        _state: state,
        _service: service,
        script,
        client,
        digest: installed.digest,
    }
}

fn fetch(setup: &Setup, public: &[&str]) -> LaunchRequest {
    LaunchRequest {
        program: "fetcher".to_owned(),
        digest: setup.digest.clone(),
        arguments_json: [("url".to_owned(), "\"http://127.0.0.1:1/\"".to_owned())].into(),
        request_id: String::new(),
        public: public.iter().map(|name| (*name).to_owned()).collect(),
        confidential: Vec::new(),
    }
}

#[tokio::test]
async fn an_input_is_confidential_by_default() {
    let mut setup = setup_of(SHARER).await;

    let reply = setup
        .client
        .run(fetch(&setup, &[]))
        .await
        .unwrap()
        .into_inner();

    assert_eq!(reply.state, JobState::Done as i32, "{reply:?}");
    assert_eq!(
        setup.script.answers("Program fetcher, line 5"),
        vec![LEAK.to_owned()]
    );
}

#[tokio::test]
async fn a_public_input_can_reach_http_get() {
    let mut setup = setup().await;

    let reply = setup
        .client
        .run(fetch(&setup, &["url"]))
        .await
        .unwrap()
        .into_inner();

    assert_eq!(reply.state, JobState::Done as i32, "{reply:?}");
    let answers = setup.script.answers("Program fetcher, line 5");
    assert_eq!(answers.len(), 1);
    assert_ne!(answers[0], LEAK);
}

#[tokio::test]
async fn a_public_name_that_is_not_an_input_is_invalid_argument() {
    let mut setup = setup().await;

    let status = setup
        .client
        .run(fetch(&setup, &["missing"]))
        .await
        .unwrap_err();

    assert_eq!(status.code(), Code::InvalidArgument);
    assert!(status.message().contains("missing"), "{}", status.message());
}

#[tokio::test]
async fn a_live_block_shows_the_same_target_as_the_result() {
    let denied = "profile = \"guarded\"\n\n[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"web\"\nop = \"http.get\"\naction = \"deny\"\n";
    for (rules, target, cause) in [
        ("", "127.0.0.1:1", BlockCause::Scope),
        (denied, "127.0.0.1", BlockCause::Policy),
    ] {
        let failed = json!({ "outcome": "failed", "reason": "no" });
        let mut setup = setup_with(FETCHER, &format!("{CONFIG}{rules}"), failed).await;
        let request = fetch(&setup, &["url"]);
        let result = setup.client.run(request).await.unwrap().into_inner();
        let expected = Block {
            operation: "http.get".to_owned(),
            target: target.to_owned(),
            cause: cause.into(),
        };
        assert_eq!(result.blocked, vec![expected.clone()], "{result:?}");

        let job = Some(result.job);
        let stream = setup.client.events(EventsRequest { job }).await.unwrap();
        let mut stream = stream.into_inner();
        let mut live = Vec::new();
        while let Some(message) = stream.message().await.unwrap() {
            if let Some(Event::Blocked(blocked)) = message.event {
                live.extend(blocked.block);
            }
        }
        assert_eq!(live, [expected]);
    }
}

#[tokio::test]
async fn a_launch_cannot_make_an_input_public() {
    let mut setup = setup_of(SHARER).await;

    let status = setup.client.run(fetch(&setup, &["url"])).await.unwrap_err();

    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(
        status.message(),
        "input `url` is confidential and a launch cannot make it public: the program says it with Input url (public)"
    );
    assert_eq!(setup.script.calls(), 0);
}

#[tokio::test]
async fn a_launch_cannot_ask_for_an_input_both_public_and_confidential() {
    let mut setup = setup().await;
    let request = LaunchRequest {
        confidential: vec!["url".to_owned()],
        ..fetch(&setup, &["url"])
    };
    let status = setup.client.run(request).await.unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(
        status.message(),
        "input `url` cannot be both public and confidential"
    );
    assert_eq!(setup.script.calls(), 0);
}

#[tokio::test]
async fn a_launch_can_keep_a_public_input_confidential() {
    let mut setup = setup().await;
    let marked = |name: &str| LaunchRequest {
        confidential: vec![name.to_owned()],
        ..fetch(&setup, &[])
    };
    let (kept, unknown) = (marked("url"), marked("missing"));

    let reply = setup.client.run(kept).await.unwrap().into_inner();
    assert_eq!(reply.state, JobState::Done as i32, "{reply:?}");
    assert_eq!(
        setup.script.answers("Program fetcher, line 5"),
        vec![LEAK.to_owned()]
    );

    let status = setup.client.run(unknown).await.unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(
        status.message(),
        "confidential name `missing` is not an input"
    );
}
