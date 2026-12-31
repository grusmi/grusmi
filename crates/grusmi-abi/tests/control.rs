use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use grusmi_abi::control::{
    Access, Call, Client, INVALID_PARAMS, INVALID_REQUEST, JobEvent, METHOD_NOT_FOUND, NO_SUCH_JOB,
    Outcome, PARSE_ERROR, Paths, Permit, Request, Response, RpcError, ServerLine, WatchEvent,
};
use grusmi_abi::{CoreId, JobId, Pid};
use serde_json::{Value, json};

fn error_of(line: &str) -> (Value, i64) {
    let response = Request::parse(line).unwrap_err();
    let Outcome::Error(error) = response.outcome else {
        panic!("expected an error: {response:?}");
    };
    (response.id, error.code)
}

#[test]
fn every_call_round_trips_through_its_line() {
    let calls = vec![
        Call::Ps,
        Call::Reply {
            job: JobId(2),
            text: "yes".to_owned(),
            question: None,
            pid: None,
            public: false,
        },
        Call::Kill { job: JobId(2) },
        Call::Trace { job: JobId(2) },
        Call::Attach { job: JobId(2) },
        Call::Watch,
        Call::Isolation,
        Call::Commands,
        Call::Approve {
            job: JobId(2),
            pid: Pid(4),
            request: "fs.write a.txt".to_owned(),
            call: "call_1".to_owned(),
            deny: true,
        },
        Call::ProgramCheck {
            source: "Program triage\nCan fs.read\n".to_owned(),
            parts: BTreeMap::new(),
        },
        Call::ProgramInstall {
            source: "Program triage\nCan fs.read\n".to_owned(),
            approve: Some("d".repeat(64)),
            parts: BTreeMap::new(),
        },
        Call::ProgramRemove {
            name: "triage".to_owned(),
        },
        Call::NodeRemove {
            name: "cloud".to_owned(),
        },
        Call::DriverRemove {
            name: "acme.thing".to_owned(),
        },
        Call::Allow {
            program: "triage".to_owned(),
            uid: 1000,
            exe: Some("/usr/bin/caller".to_owned()),
            access: Access::Launch,
        },
        Call::Programs,
    ];
    for (id, call) in calls.into_iter().enumerate() {
        let request = Request {
            id: id as u64,
            call,
        };
        let line = request.to_line();
        assert!(line.contains(r#""jsonrpc":"2.0""#), "{line}");
        assert_eq!(Request::parse(&line), Ok(request));
    }
}

#[test]
fn the_new_registry_calls_need_identity() {
    let calls = [
        Call::ProgramCheck {
            source: "Program triage\n".to_owned(),
            parts: BTreeMap::new(),
        },
        Call::ProgramInstall {
            source: "Program triage\n".to_owned(),
            approve: None,
            parts: BTreeMap::new(),
        },
        Call::ProgramRemove {
            name: "triage".to_owned(),
        },
        Call::NodeRemove {
            name: "cloud".to_owned(),
        },
        Call::DriverRemove {
            name: "acme.thing".to_owned(),
        },
    ];
    for call in calls {
        assert!(call.needs_identity(), "{call:?}");
    }
    assert!(
        !Call::Allow {
            program: "triage".to_owned(),
            uid: 1,
            exe: Some("/bin/x".to_owned()),
            access: Access::Launch,
        }
        .needs_identity()
    );
    assert!(!Call::Programs.needs_identity());
    let install = Request::parse(
        r#"{"jsonrpc":"2.0","id":1,"method":"program_install","params":{"source":"Program x\n"}}"#,
    )
    .unwrap();
    assert_eq!(
        install.call,
        Call::ProgramInstall {
            source: "Program x\n".to_owned(),
            approve: None,
            parts: BTreeMap::new(),
        }
    );
}

#[test]
fn check_is_no_longer_a_method() {
    let (_, code) = error_of(
        r#"{"jsonrpc":"2.0","id":1,"method":"check","params":{"repo":"/r","job_spec":""}}"#,
    );
    assert_eq!(code, METHOD_NOT_FOUND);
}

#[test]
fn the_run_method_is_gone() {
    let (_, code) =
        error_of(r#"{"jsonrpc":"2.0","id":1,"method":"run","params":{"repo":"/r","job_spec":""}}"#);
    assert_eq!(code, METHOD_NOT_FOUND);
}

#[test]
fn install_is_no_longer_a_method() {
    let (_, code) = error_of(
        r#"{"jsonrpc":"2.0","id":1,"method":"install","params":{"source":"Program x\n"}}"#,
    );
    assert_eq!(code, METHOD_NOT_FOUND);
}

#[test]
fn ps_ignores_params() {
    let parsed = Request::parse(r#"{"jsonrpc":"2.0","id":1,"method":"ps","params":{}}"#);
    assert_eq!(
        parsed,
        Ok(Request {
            id: 1,
            call: Call::Ps
        })
    );
}

#[test]
fn broken_json_is_a_parse_error_without_an_id() {
    assert_eq!(error_of("{ nope"), (Value::Null, PARSE_ERROR));
}

#[test]
fn requests_need_the_version_and_a_numeric_id() {
    assert_eq!(
        error_of(r#"{"id":4,"method":"ps"}"#),
        (json!(4), INVALID_REQUEST)
    );
    assert_eq!(
        error_of(r#"{"jsonrpc":"2.0","method":"ps"}"#),
        (Value::Null, INVALID_REQUEST)
    );
}

#[test]
fn unknown_methods_keep_the_request_id() {
    assert_eq!(
        error_of(r#"{"jsonrpc":"2.0","id":7,"method":"top"}"#),
        (json!(7), METHOD_NOT_FOUND)
    );
}

#[test]
fn malformed_params_are_invalid_params() {
    assert_eq!(
        error_of(r#"{"jsonrpc":"2.0","id":8,"method":"kill","params":{"job":"x"}}"#),
        (json!(8), INVALID_PARAMS)
    );
}

#[test]
fn error_responses_follow_json_rpc() {
    let line = Response::error(json!(3), RpcError::new(NO_SUCH_JOB, "no job 9")).to_line();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({ "jsonrpc": "2.0", "id": 3, "error": { "code": -32001, "message": "no job 9" } })
    );
}

#[test]
fn clients_tell_events_from_responses() {
    let event = JobEvent::TurnStarted {
        job: JobId(1),
        core: CoreId::new("c1"),
    };
    assert_eq!(
        ServerLine::parse(&event.to_line()),
        Ok(ServerLine::Event(event.into()))
    );
    let response = Response::result(5, json!({ "job": 1 }));
    assert_eq!(
        ServerLine::parse(&response.to_line()),
        Ok(ServerLine::Response(response))
    );
}

#[test]
fn the_socket_prefers_the_runtime_dir() {
    let paths = Paths::resolve(
        None,
        Some(Path::new("/run/user/1000")),
        Some(Path::new("/home/u")),
    )
    .unwrap();
    assert_eq!(
        paths.state_dir,
        PathBuf::from("/home/u/.local/share/grusmi")
    );
    assert_eq!(
        paths.socket,
        PathBuf::from("/run/user/1000/grusmi/grusmi.sock")
    );
    assert_eq!(
        paths.api_socket,
        PathBuf::from("/run/user/1000/grusmi/grusmi-api.sock")
    );
}

#[test]
fn without_a_runtime_dir_the_socket_lives_in_the_state_dir() {
    let paths = Paths::resolve(Some(Path::new("/data")), None, None).unwrap();
    assert_eq!(paths.state_dir, PathBuf::from("/data/grusmi"));
    assert_eq!(paths.socket, PathBuf::from("/data/grusmi/grusmi.sock"));
    assert_eq!(
        paths.api_socket,
        PathBuf::from("/data/grusmi/grusmi-api.sock")
    );
    assert!(Paths::resolve(None, None, None).is_err());
}

#[test]
fn lost_jobs_have_their_own_status() {
    use grusmi_abi::control::JobStatus;
    assert_eq!(
        serde_json::to_value(JobStatus::Lost).unwrap(),
        serde_json::json!("lost")
    );
}

#[test]
fn watch_events_are_their_own_lines() {
    let events = vec![
        WatchEvent::Admitted {
            job: JobId(1),
            title: "Fix".to_owned(),
        },
        WatchEvent::Question {
            job: JobId(1),
            pid: Pid(2),
            item: None,
            question: "Which file?".to_owned(),
            public_only: false,
        },
        WatchEvent::Suspended {
            job: JobId(1),
            pid: Pid(2),
        },
        WatchEvent::Resumed {
            job: JobId(1),
            pid: Pid(2),
        },
        WatchEvent::BudgetWarned { job: JobId(1) },
        WatchEvent::Approval {
            job: JobId(1),
            pid: Pid(2),
            item: None,
            request: "fs_write migrations/1.sql (rule migrations)".to_owned(),
            call: "call_0_0".to_owned(),
        },
        WatchEvent::Leak {
            job: JobId(1),
            tool: "http.get".to_owned(),
        },
        WatchEvent::Stalled {
            job: JobId(1),
            pid: Pid(2),
        },
        WatchEvent::Finished {
            job: JobId(1),
            ok: true,
            tokens: 41_000,
            calls: 37,
            cost_micros: 12_000,
        },
    ];
    for event in events {
        assert_eq!(event.job(), JobId(1));
        let line = event.to_line();
        assert!(line.contains(r#""method":"watch_event""#), "{line}");
        assert_eq!(ServerLine::parse(&line), Ok(ServerLine::Watch(event)));
    }
}

#[test]
fn a_summary_carries_the_program_output_only_when_there_is_one() {
    use grusmi_abi::control::{JobStatus, JobSummary};
    let mut summary = JobSummary {
        job: JobId(1),
        status: JobStatus::Done,
        failure: None,
        dir: "/state/jobs/1".to_owned(),
        value: None,
        output: None,
        denied: Vec::new(),
        blocked: Vec::new(),
        confidential_failure: false,
    };
    let plain = serde_json::to_value(&summary).unwrap();
    assert!(plain.get("output").is_none(), "{plain}");
    assert_eq!(
        serde_json::from_value::<JobSummary>(plain).unwrap(),
        summary
    );
    summary.output = Some("routed".to_owned());
    let value = serde_json::to_value(&summary).unwrap();
    assert_eq!(value["output"], "routed");
    assert_eq!(
        serde_json::from_value::<JobSummary>(value).unwrap(),
        summary
    );
}

#[test]
fn an_approval_without_every_field_that_names_it_is_refused() {
    let whole =
        json!({ "job": 1, "pid": 2, "request": "fs.write a", "call": "call_1", "deny": false });
    let parse = |params: &serde_json::Value| {
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "approve", "params": params });
        Request::parse(&line.to_string())
    };
    assert!(parse(&whole).is_ok());
    for field in ["pid", "request", "call"] {
        let mut partial = whole.clone();
        partial.as_object_mut().unwrap().remove(field);
        let Outcome::Error(error) = parse(&partial).unwrap_err().outcome else {
            panic!("`{field}` was not needed");
        };
        assert_eq!(error.code, INVALID_PARAMS, "{field}");
        assert!(error.message.contains(field), "{}", error.message);
    }
}

#[test]
fn the_new_job_events_round_trip_through_a_server_line() {
    let events = [
        JobEvent::Resolved {
            job: JobId(0),
            id: "question-0-abcdef".to_owned(),
        },
        JobEvent::InstructionStarted {
            job: JobId(0),
            line: 9,
            pid: grusmi_abi::Pid(2),
            text: "Read welcome.txt".to_owned(),
            item: None,
        },
        JobEvent::InstructionEnded {
            job: JobId(0),
            line: 9,
            pid: grusmi_abi::Pid(2),
            ok: false,
            core: None,
            elapsed_ms: 2_400,
            cost_micros: 100,
            excerpt: "Hello, Ana…".to_owned(),
            confidential: false,
            item: None,
        },
        JobEvent::ScopeDenied {
            job: JobId(0),
            pid: grusmi_abi::Pid(2),
            line: None,
            op: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
            item: None,
        },
        JobEvent::Migrated {
            job: JobId(0),
            pid: grusmi_abi::Pid(2),
            line: Some(9),
            from: CoreId::new("cloud"),
            to: CoreId::new("local"),
            item: None,
        },
    ];
    for event in events {
        assert_eq!(event.job(), JobId(0));
        assert_eq!(
            ServerLine::parse(&event.to_line()),
            Ok(ServerLine::Event(event.into()))
        );
    }
}

#[test]
fn run_program_needs_identity() {
    let request = Request::parse(
        r#"{"jsonrpc":"2.0","id":1,"method":"run_program","params":{"name":"notes"}}"#,
    )
    .unwrap();
    assert_eq!(
        request.call,
        Call::RunProgram {
            name: "notes".to_owned(),
            digest: None,
            arguments: Default::default(),
            confidential: Vec::new(),
            request_id: None,
        }
    );
    assert!(request.call.needs_identity());
    assert_eq!(grusmi_abi::control::INVALID_INPUT, -32_008);
}

#[test]
fn an_allow_call_without_access_lets_the_client_launch() {
    let request = Request::parse(
        r#"{"jsonrpc":"2.0","id":1,"method":"allow","params":{"program":"triage","uid":1,"exe":"/bin/x"}}"#,
    )
    .unwrap();
    assert!(
        matches!(
            request.call,
            Call::Allow {
                access: Access::Launch,
                ..
            }
        ),
        "{request:?}"
    );
    assert!(Access::Describe < Access::Launch);
}

#[test]
fn a_permit_adds_its_access_to_the_client() {
    let permit = Permit {
        client: Client {
            uid: 1,
            exe: Some("/bin/x".to_owned()),
        },
        access: Access::Describe,
    };
    let text = serde_json::to_string(&permit).unwrap();
    assert_eq!(text, r#"{"uid":1,"exe":"/bin/x","access":"describe"}"#);
    assert_eq!(serde_json::from_str::<Permit>(&text).unwrap(), permit);
    let old: Permit = serde_json::from_str(r#"{"uid":1,"exe":"/bin/x"}"#).unwrap();
    assert_eq!(old.access, Access::Launch);
}

fn client(uid: u32, exe: Option<&str>) -> Client {
    Client {
        uid,
        exe: exe.map(str::to_owned),
    }
}

#[test]
fn a_permit_without_an_executable_covers_the_uid() {
    let whole = client(1002, None);
    assert!(whole.covers(&client(1002, None)));
    assert!(whole.covers(&client(1002, Some("/bin/x"))));
    assert!(!whole.covers(&client(1003, Some("/bin/x"))));
}

#[test]
fn a_permit_with_an_executable_needs_to_see_it() {
    let narrow = client(1002, Some("/bin/x"));
    assert!(narrow.covers(&client(1002, Some("/bin/x"))));
    assert!(!narrow.covers(&client(1002, Some("/bin/y"))));
    assert!(!narrow.covers(&client(1002, None)));
    assert!(!narrow.covers(&client(1003, Some("/bin/x"))));
}

#[test]
fn two_clients_are_the_same_owner_unless_both_executables_are_known_and_differ() {
    let known = client(1002, Some("/bin/x"));
    assert!(known.is_same_owner(&client(1002, Some("/bin/x"))));
    assert!(!known.is_same_owner(&client(1002, None)));
    assert!(!client(1002, None).is_same_owner(&known));
    assert!(client(1002, None).is_same_owner(&client(1002, None)));
    assert!(!known.is_same_owner(&client(1002, Some("/bin/y"))));
    assert!(!known.is_same_owner(&client(1003, None)));
}

#[test]
fn a_client_without_an_executable_leaves_it_out() {
    let text = serde_json::to_string(&client(1002, None)).unwrap();
    assert_eq!(text, r#"{"uid":1002}"#);
    assert_eq!(
        serde_json::from_str::<Client>(&text).unwrap(),
        client(1002, None)
    );
}
