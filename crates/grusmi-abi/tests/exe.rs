use grusmi_abi::exe::{
    Capability, Condition, Input, Limits, Piece, Reference, Scope, Share, Test, is_file_op,
    references, show_references, valid_file_prefix, valid_op,
};
use std::collections::BTreeMap;
use std::num::NonZeroU32;

use grusmi_abi::{
    EXE_FORMAT, Executable, Grant, JobSpec, Loop, Over, PROGRAM_SYSCALLS, Permission, Prefer,
    Range, Schema, Step, Value,
};
use serde_json::json;

fn sample() -> Executable {
    Executable {
        format: EXE_FORMAT,
        name: "hello".to_owned(),
        goal: None,
        can: vec!["fs.read".parse().unwrap()],
        shares: Vec::new(),
        commands: BTreeMap::new(),
        operations: BTreeMap::new(),
        inputs: vec![Input {
            name: "who".to_owned(),
            description: "a name".to_owned(),
            public: false,
            schema: Schema::Text,
        }],
        body: vec![
            Step::Instruct {
                line: 5,
                text: "Greet who".to_owned(),
                schema: Schema::Text,
                into: Some("greeting".to_owned()),
                can: vec!["fs.read".parse().unwrap()],
                reads: vec!["who".to_owned()],
            },
            Step::Return {
                line: 6,
                value: Value::Var(Reference {
                    var: "greeting".to_owned(),
                    field: None,
                }),
            },
        ],
        output: Schema::Text,
        line_table: grusmi_abi::LineTable::default(),
    }
}

#[test]
fn an_executable_survives_a_json_round_trip() {
    let exe = sample();
    let json = serde_json::to_string(&exe).unwrap();
    assert_eq!(serde_json::from_str::<Executable>(&json).unwrap(), exe);
}

#[test]
fn steps_serialize_with_a_kind_tag() {
    let json = serde_json::to_value(&sample().body[1]).unwrap();
    assert_eq!(json["kind"], "return");
    assert_eq!(json["value"]["kind"], "var");
}

#[test]
fn the_digest_is_stable_and_content_sensitive() {
    let exe = sample();
    assert_eq!(exe.digest(), sample().digest());
    assert_eq!(exe.digest().len(), 64);
    let mut other = sample();
    other.can.push("http.get".parse().unwrap());
    assert_ne!(exe.digest(), other.digest());
    let mut scoped = sample();
    scoped.can = vec!["fs.read in docs/".parse().unwrap()];
    assert_ne!(exe.digest(), scoped.digest());
}

#[test]
fn a_capability_round_trips_its_canonical_text() {
    for text in [
        "fs.list",
        "fs.read in docs/",
        "fs.write in reports/a.txt",
        "http.get on api.example.com",
    ] {
        let capability: Capability = text.parse().unwrap();
        assert_eq!(capability.to_string(), text);
    }
    assert_eq!(
        "fs.read in docs/".parse::<Capability>().unwrap(),
        Capability {
            op: "fs.read".to_owned(),
            scope: Some(Scope::Path("docs/".to_owned())),
        }
    );
    assert!("fs.read in /etc/".parse::<Capability>().is_err());
    assert!("Fs.read".parse::<Capability>().is_err());
}

#[test]
fn an_executable_loads_from_its_json() {
    let exe = sample();
    let json = serde_json::to_string(&exe).unwrap();
    assert_eq!(Executable::from_json(&json).unwrap(), exe);
}

#[test]
fn a_format_one_executable_is_rejected_on_load() {
    let json = r#"{"format":1,"name":"hello","can":["fs.read"],"inputs":[],"body":[]}"#;
    assert_eq!(
        Executable::from_json(json).unwrap_err(),
        "program hello was compiled with format 1; reinstall it"
    );
}

#[test]
fn a_job_spec_needs_an_executable() {
    let error = serde_json::from_str::<JobSpec>(r#"{"system_prompt":"s"}"#).unwrap_err();
    assert!(error.to_string().contains("executable"), "{error}");
}

#[test]
fn a_job_spec_round_trips_its_executable() {
    let job_spec = JobSpec {
        arguments: BTreeMap::from([("who".to_owned(), "Ana".to_owned())]),
        ..JobSpec::new(sample())
    };
    let json = serde_json::to_string(&job_spec).unwrap();
    assert_eq!(serde_json::from_str::<JobSpec>(&json).unwrap(), job_spec);
}

#[test]
fn a_job_spec_only_carries_what_it_sets() {
    let plain = JobSpec::new(sample());
    let value = serde_json::to_value(&plain).unwrap();
    for absent in [
        "arguments",
        "max_processes",
        "prefer",
        "notes",
        "capabilities",
    ] {
        assert!(value.get(absent).is_none(), "{absent}: {value}");
    }
    assert_eq!(plain.user, "cli");
    let full = JobSpec {
        user: "jira".to_owned(),
        capabilities: Some(vec![Grant::parse("tool:*").unwrap()]),
        max_processes: Some(3),
        prefer: Some(Prefer::Small),
        ..plain
    };
    let value = serde_json::to_value(&full).unwrap();
    assert_eq!(value["user"], "jira");
    assert_eq!(value["capabilities"], serde_json::json!(["tool:*"]));
    assert_eq!(value["max_processes"], 3);
    assert_eq!(serde_json::from_value::<JobSpec>(value).unwrap(), full);
}

#[test]
fn a_format_two_executable_is_rejected_on_load() {
    let json = r#"{"format":2,"name":"hello","can":["fs.read"],"inputs":[],"body":[]}"#;
    assert_eq!(
        Executable::from_json(json).unwrap_err(),
        "program hello was compiled with format 2; reinstall it"
    );
}

fn typed() -> Executable {
    let mut exe = sample();
    exe.inputs.push(Input {
        name: "severity".to_owned(),
        description: "how bad".to_owned(),
        public: false,
        schema: Schema::Integer(Range {
            minimum: Some(1.into()),
            maximum: Some(5.into()),
        }),
    });
    exe
}

fn given(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn arguments_are_read_with_the_type_of_their_input() {
    let read = typed()
        .read_arguments(&given(&[("who", "4"), ("severity", "4.0")]))
        .unwrap();
    assert_eq!(read["who"], json!("4"));
    assert_eq!(read["severity"].to_string(), "4");
}

#[test]
fn a_wrong_argument_names_its_input_and_never_its_value() {
    let cases = [
        (vec![("severity", "4")], "missing input `who`"),
        (
            vec![("who", "a"), ("severity", "4"), ("extra", "1")],
            "unknown input `extra`",
        ),
        (
            vec![("who", "a"), ("severity", "nine")],
            "input `severity` must be an integer from 1 to 5",
        ),
    ];
    for (pairs, message) in cases {
        assert_eq!(typed().read_arguments(&given(&pairs)).unwrap_err(), message);
    }
}

#[test]
fn json_arguments_are_checked_without_conversions() {
    let checked = typed()
        .check_arguments(&given(&[("who", "\"Ana\""), ("severity", " 4.0 ")]))
        .unwrap();
    assert_eq!(checked["who"], json!("Ana"));
    assert_eq!(checked["severity"].to_string(), "4");
    for (who, severity, message) in [
        (
            "\"Ana\"",
            "\"4\"",
            "input `severity` must be an integer from 1 to 5",
        ),
        ("7", "4", "input `who` must be text"),
        ("\"Ana\"", "hunter2", "input `severity` is not valid JSON"),
        ("\"Ana\"", "", "input `severity` is not valid JSON"),
    ] {
        let given = given(&[("who", who), ("severity", severity)]);
        assert_eq!(typed().check_arguments(&given).unwrap_err(), message);
    }
    let missing = given(&[("severity", "4")]);
    assert_eq!(
        typed().check_arguments(&missing).unwrap_err(),
        "missing input `who`"
    );
    let extra = given(&[("who", "\"Ana\""), ("severity", "4"), ("extra", "1")]);
    assert_eq!(
        typed().check_arguments(&extra).unwrap_err(),
        "unknown input `extra`"
    );
}

#[test]
fn a_json_integer_is_never_rounded() {
    let mut exe = typed();
    exe.inputs[1].schema = Schema::Integer(Range::default());
    let check = |severity: &str| {
        exe.check_arguments(&given(&[("who", "\"Ana\""), ("severity", severity)]))
            .map(|values| values["severity"].to_string())
    };
    assert_eq!(
        check("9007199254740993.0"),
        Ok("9007199254740993".to_owned())
    );
    for text in [
        "9007199254740992.5",
        "4503599627370496.5",
        "4.00000000000000000001",
        "9223372036854775808",
    ] {
        let error = "input `severity` must be an integer".to_owned();
        assert_eq!(check(text), Err(error), "{text}");
    }
}

#[test]
fn a_program_can_declare_a_kernel_call() {
    for name in PROGRAM_SYSCALLS {
        let capability: Capability = name.parse().unwrap();
        assert_eq!(capability.op, name);
        assert_eq!(capability.scope, None);
        assert_eq!(capability.to_string(), name);
    }
}

#[test]
fn on_names_a_lock_class() {
    let capability: Capability = "sys_acquire on deploy".parse().unwrap();
    assert_eq!(capability.scope, Some(Scope::Resource("deploy".to_owned())));
    assert_eq!(capability.to_string(), "sys_acquire on deploy");
    let json = serde_json::to_string(&capability).unwrap();
    assert_eq!(
        json,
        r#"{"op":"sys_acquire","scope":{"resource":"deploy"}}"#
    );
    assert_eq!(
        serde_json::from_str::<Capability>(&json).unwrap(),
        capability
    );
    assert_eq!(
        "sys_acquire on job/build"
            .parse::<Capability>()
            .unwrap_err(),
        "lock class `job/build` must use letters, digits, `_`, `-` or `.`"
    );
}

#[test]
fn to_names_who_receives() {
    let capability: Capability = "mail.send to team@example.com".parse().unwrap();
    assert_eq!(
        capability.scope,
        Some(Scope::Address("team@example.com".to_owned()))
    );
    assert_eq!(capability.to_string(), "mail.send to team@example.com");
    let json = serde_json::to_string(&capability).unwrap();
    assert_eq!(
        json,
        r#"{"op":"mail.send","scope":{"address":"team@example.com"}}"#
    );
    let covers = |text: &str| capability.covers(&text.parse().unwrap());
    assert!(covers("mail.send to team@example.com"));
    assert!(!covers("mail.send to ana@example.com"));
    assert!(!covers("mail.send"));
    assert_eq!(
        "sys_acquire to deploy".parse::<Capability>().unwrap_err(),
        "`to` only applies to the operations of a node, not `sys_acquire`"
    );
}

#[test]
fn a_limit_of_messages_alone_does_not_stop_an_agent() {
    let messages = std::num::NonZeroU32::new(2);
    let alone = Limits {
        messages,
        ..Limits::default()
    };
    assert_eq!(
        with_agent("game.look", "game.look", alone)
            .check()
            .unwrap_err(),
        "line 5: an agent needs a limit of actions or time"
    );
    let both = Limits {
        messages,
        ..five_actions()
    };
    assert_eq!(with_agent("game.look", "game.look", both).check(), Ok(()));
}

#[test]
fn on_is_only_for_acquire_and_the_network() {
    for text in [
        "sys_clone on deploy",
        "fs.read on deploy",
        "docs.copy on deploy",
        "run.tests on deploy",
    ] {
        let op = text.split(' ').next().unwrap();
        assert_eq!(
            text.parse::<Capability>().unwrap_err(),
            format!("`on` only applies to network operations and sys_acquire, not `{op}`")
        );
    }
    for text in ["http.get on example.com", "web.get on example.com"] {
        let scope = text.parse::<Capability>().unwrap().scope;
        assert_eq!(scope, Some(Scope::Host("example.com".to_owned())), "{text}");
    }
    assert_eq!(
        "sys_acquire in docs/".parse::<Capability>().unwrap_err(),
        "`in` only applies to file operations, not `sys_acquire`"
    );
}

#[test]
fn a_retired_call_cannot_be_declared() {
    for name in [
        "sys_exec",
        "sys_spawn",
        "sys_barrier",
        "sys_open",
        "sys_yield",
        "sys_goal_push",
        "sys_exit",
    ] {
        assert_eq!(
            name.parse::<Capability>().unwrap_err(),
            format!("`{name}` is not a call a program can declare")
        );
    }
}

#[test]
fn the_prefix_of_the_kernel_is_only_for_its_calls() {
    for op in [
        "sys_admin.notify",
        "sys_docs.read",
        "sys_docs.read in a/",
        "sys_x",
    ] {
        let error = op.parse::<Capability>().unwrap_err();
        assert!(
            error.contains("is not a call a program can declare"),
            "{op}: {error}"
        );
    }
    for op in ["sys_admin.notify", "sys_docs.read"] {
        assert!(!valid_op(op), "{op}");
        assert!(!is_file_op(op), "{op}");
    }
    assert!(!valid_file_prefix("sys_docs"));
    for op in ["sys.read in a/", "system.notify"] {
        assert!(op.parse::<Capability>().is_ok(), "{op}");
    }
}

fn capability(text: &str) -> Capability {
    text.parse().unwrap()
}

#[test]
fn a_capability_covers_the_same_operation_with_the_same_or_a_narrower_scope() {
    let covers = |outer: &str, inner: &str| capability(outer).covers(&capability(inner));
    for (outer, inner) in [
        ("fs.read", "fs.read"),
        ("fs.read", "fs.read in docs/"),
        ("fs.read in docs/", "fs.read in docs/"),
        ("fs.read in docs/", "fs.read in docs/a/"),
        ("fs.read in docs/", "fs.read in docs/a.txt"),
        ("fs.read in docs/a.txt", "fs.read in docs/a.txt"),
        ("http.get on api.example.com", "http.get on api.example.com"),
        ("sys_acquire on db", "sys_acquire on db"),
        ("sys_clone", "sys_clone"),
    ] {
        assert!(covers(outer, inner), "{outer} should cover {inner}");
    }
    for (outer, inner) in [
        ("fs.read in docs/", "fs.read"),
        ("fs.read in docs/", "fs.read in other/"),
        ("fs.read in docs/", "fs.read in docs"),
        ("fs.read in docs/", "fs.read in docsX/a.txt"),
        ("fs.read in docs/a/", "fs.read in docs/"),
        ("fs.read in docs/a.txt", "fs.read in docs/"),
        ("fs.read in docs/a.txt", "fs.read in docs/a.txt/"),
        ("fs.read", "fs.write"),
        ("fs.read in docs/", "fs.write in docs/"),
        ("http.get on api.example.com", "http.get on evil.com"),
        ("http.get on api.example.com", "http.get"),
        ("sys_acquire on db", "sys_acquire on cache"),
        ("sys_clone", "sys_wait"),
    ] {
        assert!(!covers(outer, inner), "{outer} should not cover {inner}");
    }
}

fn with_step_can(program: &str, step: &str) -> Executable {
    let mut exe = sample();
    exe.can = program
        .split(", ")
        .filter(|text| !text.is_empty())
        .map(capability)
        .collect();
    if let Step::Instruct { can, .. } = &mut exe.body[0] {
        *can = step
            .split(", ")
            .filter(|text| !text.is_empty())
            .map(capability)
            .collect();
    }
    exe
}

#[test]
fn an_executable_whose_step_exceeds_the_program_is_refused() {
    for (program, step, refused) in [
        ("fs.read", "fs.write", "fs.write"),
        ("fs.read in docs/", "fs.read", "fs.read"),
        ("fs.read in docs/", "fs.read in other/", "fs.read in other/"),
        ("fs.read, fs.write", "fs.read, http.get", "http.get"),
    ] {
        let exe = with_step_can(program, step);
        let message = format!("line 5: `{refused}` is not covered by the program");
        assert_eq!(exe.check().unwrap_err(), message, "{program} / {step}");
        let json = serde_json::to_string(&exe).unwrap();
        assert_eq!(Executable::from_json(&json).unwrap_err(), message);
    }
}

#[test]
fn an_executable_whose_steps_fit_the_program_is_accepted() {
    for (program, step) in [
        ("fs.read", "fs.read"),
        ("fs.read in docs/", "fs.read in docs/a.txt"),
        ("fs.read, fs.write", "fs.read"),
        ("fs.read", ""),
    ] {
        let exe = with_step_can(program, step);
        assert_eq!(exe.check(), Ok(()), "{program} / {step}");
    }
}

#[test]
fn a_step_inside_a_branch_is_checked_too() {
    let instruct = |line: u32, can: &str| Step::Instruct {
        line,
        text: "Do it".to_owned(),
        schema: Schema::Text,
        into: None,
        can: vec![capability(can)],
        reads: Vec::new(),
    };
    let mut exe = sample();
    exe.body = vec![
        Step::If {
            line: 5,
            condition: Condition {
                of: Reference {
                    var: "who".to_owned(),
                    field: None,
                },
                test: Test::Word("ana".to_owned()),
            },
            then: vec![instruct(6, "fs.read")],
            otherwise: vec![Step::Parallel {
                line: 7,
                branches: vec![instruct(8, "fs.read"), instruct(9, "fs.write")],
            }],
        },
        Step::Return {
            line: 10,
            value: Value::Text("done".to_owned()),
        },
    ];
    assert_eq!(
        exe.check().unwrap_err(),
        "line 9: `fs.write` is not covered by the program"
    );
}

#[test]
fn a_reference_is_a_valid_variable_name_between_braces() {
    assert_eq!(
        references("Compare {first} with {second_1} and {first} again"),
        ["first", "second_1"]
    );
    assert_eq!(references("{a}{b}"), ["a", "b"]);
    assert_eq!(references("{city}."), ["city"]);
}

#[test]
fn any_other_brace_stays_text() {
    for text in [
        "",
        "no braces at all",
        "{}",
        "{ city }",
        "{City}",
        "{1st}",
        "{two words}",
        "{city.name}",
        "{\"city\": \"lima\"}",
        "{ unclosed",
        "closed}",
        "{city",
        "} {city",
    ] {
        assert!(references(text).is_empty(), "{text}");
        assert_eq!(show_references(text), text, "{text}");
    }
}

#[test]
fn a_reference_is_shown_as_a_named_variable() {
    assert_eq!(
        show_references("Summarize {report} for {team}, not {Other} or {}"),
        "Summarize (variable report) for (variable team), not {Other} or {}"
    );
    assert_eq!(
        show_references("{a} and {a}"),
        "(variable a) and (variable a)"
    );
}

#[test]
fn a_brace_inside_a_reference_is_read_once() {
    assert_eq!(references("{{a}}"), ["a"]);
    assert_eq!(show_references("{{a}}"), "{(variable a)}");
    assert_eq!(references("{a{b}}"), ["b"]);
    assert_eq!(
        show_references("a {b} (variable c)"),
        "a (variable b) (variable c)"
    );
}

#[test]
fn the_reads_of_a_step_survive_a_json_round_trip() {
    let exe = sample();
    let json = serde_json::to_string(&exe).unwrap();
    assert!(json.contains(r#""reads":["who"]"#), "{json}");
    assert_eq!(Executable::from_json(&json).unwrap(), exe);
}

#[test]
fn a_step_without_reads_omits_them() {
    let mut exe = sample();
    if let Step::Instruct { reads, .. } = &mut exe.body[0] {
        reads.clear();
    }
    let json = serde_json::to_string(&exe).unwrap();
    assert!(!json.contains("reads"), "{json}");
    assert_eq!(Executable::from_json(&json).unwrap(), exe);
}

fn acting(program: &str, can: &str) -> Executable {
    let mut exe = with_step_can(program, "");
    exe.body[0] = Step::Act {
        line: 5,
        text: "Save {who} to docs/a.txt".to_owned(),
        op: "fs.write".to_owned(),
        arguments: BTreeMap::from([
            ("content".to_owned(), vec![Piece::Var("who".to_owned())]),
            (
                "path".to_owned(),
                vec![Piece::Text("docs/a.txt".to_owned())],
            ),
        ]),
        can: vec![capability(can)],
        reads: vec!["who".to_owned()],
        schema: Schema::Text,
        into: None,
    };
    exe
}

#[test]
fn an_action_round_trips_and_cannot_exceed_the_program() {
    let exe = acting("fs.write in docs/", "fs.write in docs/a.txt");
    let json = serde_json::to_string(&exe).unwrap();
    assert!(json.contains(r#""content":[{"var":"who"}]"#), "{json}");
    assert_eq!(Executable::from_json(&json).unwrap(), exe);
    assert_eq!(
        acting("fs.read", "fs.write in docs/a.txt")
            .check()
            .unwrap_err(),
        "line 5: `fs.write in docs/a.txt` is not covered by the program"
    );
}

fn granted(texts: &[&str]) -> Vec<Capability> {
    texts.iter().map(|text| capability(text)).collect()
}

fn thinking(line: u32) -> Step {
    Step::Instruct {
        line,
        text: "Think".to_owned(),
        schema: Schema::Text,
        into: None,
        can: Vec::new(),
        reads: Vec::new(),
    }
}

fn saving(line: u32) -> Step {
    let Step::Act {
        text,
        op,
        arguments,
        can,
        reads,
        schema,
        into,
        ..
    } = acting("", "fs.write in docs/a.txt").body.remove(0)
    else {
        panic!("not an action")
    };
    Step::Act {
        line,
        text,
        op,
        arguments,
        can,
        reads,
        schema,
        into,
    }
}

#[test]
fn tools_reach_every_instruction_and_nothing_else() {
    let decide = Step::Decide {
        line: 3,
        question: "What".to_owned(),
        options: vec!["a".to_owned(), "b".to_owned()],
        into: "choice".to_owned(),
        reads: Vec::new(),
    };
    let nested = Step::If {
        line: 4,
        condition: Condition {
            of: Reference {
                var: "choice".to_owned(),
                field: None,
            },
            test: Test::Word("a".to_owned()),
        },
        then: vec![thinking(5)],
        otherwise: vec![Step::Parallel {
            line: 7,
            branches: vec![thinking(8), saving(9)],
        }],
    };
    let mut exe = sample();
    exe.can = granted(&["fs.write in docs/a.txt"]);
    exe.body = vec![thinking(2), decide.clone(), nested];
    let exe = exe.with_tools(granted(&["http.get on a.com", "fs.read in b/", "fs.read"]));
    let tools = granted(&["fs.read", "fs.read in b/", "http.get on a.com"]);
    let can_of = |step: &Step| match step {
        Step::Instruct { can, .. } | Step::Act { can, .. } => can.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(can_of(&exe.body[0]), tools);
    assert_eq!(exe.body[1], decide);
    let Step::If {
        then, otherwise, ..
    } = &exe.body[2]
    else {
        panic!("not a condition")
    };
    assert_eq!(can_of(&then[0]), tools);
    let Step::Parallel { branches, .. } = &otherwise[0] else {
        panic!("not a parallel")
    };
    assert_eq!(can_of(&branches[0]), tools);
    assert_eq!(branches[1], saving(9));
    assert_eq!(
        exe.can_text(),
        [
            "fs.read",
            "fs.read in b/",
            "fs.write in docs/a.txt",
            "http.get on a.com"
        ]
    );
    assert_eq!(exe.check(), Ok(()));
}

#[test]
fn the_order_of_the_tools_does_not_change_the_digest() {
    let first = sample().with_tools(granted(&["http.get on a.com", "fs.read in b/", "fs.read"]));
    let second = sample().with_tools(granted(&["fs.read", "http.get on a.com", "fs.read in b/"]));
    assert_eq!(first, second);
    assert_eq!(first.digest(), second.digest());
}

#[test]
fn a_malformed_capability_is_refused() {
    for text in [
        "read files",
        "fs.read in",
        "http.get on",
        "fs.read in a/ b/",
        "fs.read at a/",
        "fs.read on api.example.com",
        "http.get in x/",
        "docs.fetch in api/",
        "http.read in x/",
        "docs.read on example.com",
    ] {
        assert!(text.parse::<Capability>().is_err(), "{text}");
    }
}

#[test]
fn a_path_scope_stays_in_its_node() {
    for path in ["/etc/", "../x/", "a//b/", "a/../b/", "./a/", "/"] {
        let text = format!("fs.write in {path}");
        assert!(text.parse::<Capability>().is_err(), "{text}");
    }
    for text in ["fs.write in notes.txt", "docs.read in api/"] {
        assert_eq!(capability(text).to_string(), text);
    }
}

#[test]
fn a_host_scope_is_a_plain_lowercase_host() {
    for host in [
        "api..example.com",
        "user@api.example.com",
        "api.example.com:443",
        "-api.com",
    ] {
        let text = format!("http.get on {host}");
        assert!(text.parse::<Capability>().is_err(), "{text}");
    }
    assert_eq!(
        capability("http.get on API.Example.COM").scope,
        Some(Scope::Host("api.example.com".to_owned()))
    );
}

fn permission(can: &str, lines: &[u32]) -> Permission {
    Permission {
        can: can.to_owned(),
        lines: lines.to_vec(),
        repeats: Vec::new(),
    }
}

#[test]
fn a_permission_names_every_line_that_uses_it() {
    let mut exe = sample();
    exe.can = granted(&["fs.write in docs/a.txt", "sys_clone"]);
    exe.body = vec![
        saving(9),
        Step::Parallel {
            line: 2,
            branches: vec![saving(3), thinking(4), saving(5)],
        },
        saving(9),
    ];
    assert_eq!(
        exe.permissions(),
        [
            permission("fs.write in docs/a.txt", &[3, 5, 9]),
            permission("sys_clone", &[]),
        ]
    );
    exe.can.clear();
    exe.body.clear();
    assert_eq!(exe.permissions(), []);
}

#[test]
fn what_a_program_shares_and_makes_public_counts_in_its_digest() {
    let plain = sample();
    let text = serde_json::to_string(&plain).unwrap();
    assert!(
        !text.contains("shares") && !text.contains("public"),
        "{text}"
    );
    let mut sharing = sample();
    sharing.shares.push(Share {
        line: 3,
        source: "who".to_owned(),
        source_node: None,
        destination: "a.com".to_owned(),
        destination_node: None,
    });
    let mut open = sample();
    open.inputs[0].public = true;
    for changed in [sharing, open] {
        assert_ne!(changed.digest(), plain.digest());
        let text = serde_json::to_string(&changed).unwrap();
        assert_eq!(Executable::from_json(&text).unwrap(), changed);
    }
}

fn with_agent(program: &str, can: &str, limits: Limits) -> Executable {
    let mut exe = with_step_can(program, can);
    let Step::Instruct { can, .. } = &exe.body[0] else {
        panic!("the sample starts with an instruction")
    };
    exe.body[0] = Step::Agent {
        line: 5,
        objective: "Win for {who}".to_owned(),
        can: can.clone(),
        limits,
        reads: vec!["who".to_owned()],
        schema: Schema::Text,
        into: Some("greeting".to_owned()),
    };
    exe
}

fn five_actions() -> Limits {
    Limits {
        actions: NonZeroU32::new(5),
        minutes: None,
        messages: None,
    }
}

#[test]
fn an_agent_survives_a_json_round_trip_with_its_limits() {
    let exe = with_agent("game.look, game.place", "game.look", five_actions());
    let json = serde_json::to_string(&exe).unwrap();
    assert_eq!(Executable::from_json(&json).unwrap(), exe);
    let step = serde_json::to_value(&exe.body[0]).unwrap();
    assert_eq!(step["kind"], "agent");
    assert_eq!(step["limits"], json!({ "actions": 5 }));
    assert!(Executable::from_json(&json.replace("\"actions\":5", "\"actions\":0")).is_err());
}

#[test]
fn an_altered_agent_is_refused() {
    for (program, can, limits, message) in [
        (
            "game.look",
            "game.place",
            five_actions(),
            "line 5: `game.place` is not covered by the program",
        ),
        (
            "game.look, sys_clone",
            "game.look, sys_clone",
            five_actions(),
            "line 5: an agent cannot use `sys_clone`",
        ),
        (
            "game.look",
            "",
            five_actions(),
            "line 5: an agent needs at least one resource",
        ),
        (
            "game.look",
            "game.look",
            Limits::default(),
            "line 5: an agent needs a limit of actions or time",
        ),
    ] {
        let exe = with_agent(program, can, limits);
        assert_eq!(exe.check().unwrap_err(), message);
    }
}

#[test]
fn a_permission_names_the_line_of_the_agent_that_uses_it() {
    let exe = with_agent("game.look", "game.look", five_actions());
    assert_eq!(exe.permissions()[0].lines, [5]);
}

fn repeating(body: Vec<Step>) -> Loop {
    Loop {
        line: 2,
        each: "file".to_owned(),
        over: Over::Items("files".to_owned()),
        schema: Schema::FileName,
        at_once: NonZeroU32::MIN,
        messages: None,
        collect: None,
        body,
    }
}

fn with_loop(found: Loop) -> Executable {
    let mut exe = sample();
    exe.can = granted(&["fs.write in docs/a.txt"]);
    exe.body = vec![saving(1), Step::ForEach(found)];
    exe
}

#[test]
fn a_permission_tells_which_of_its_lines_repeat() {
    let choosing = Step::If {
        line: 3,
        condition: Condition {
            of: Reference {
                var: "who".to_owned(),
                field: None,
            },
            test: Test::Word("x".to_owned()),
        },
        then: vec![saving(4)],
        otherwise: vec![saving(6)],
    };
    let mut exe = with_loop(repeating(vec![choosing.clone(), thinking(7)]));
    let expected = |lines: &[u32]| Permission {
        repeats: vec![4, 6],
        ..permission("fs.write in docs/a.txt", lines)
    };
    assert_eq!(exe.permissions(), [expected(&[1, 4, 6])]);
    let Step::If { condition, .. } = &choosing else {
        panic!("not a condition")
    };
    exe.body = vec![Step::If {
        line: 1,
        condition: condition.clone(),
        then: vec![saving(5)],
        otherwise: vec![Step::ForEach(repeating(vec![choosing]))],
    }];
    assert_eq!(exe.permissions(), [expected(&[4, 5, 6])]);
}

#[test]
fn a_loop_survives_a_json_round_trip() {
    let exe = with_loop(repeating(vec![saving(3)]));
    let json = serde_json::to_string(&exe).unwrap();
    assert_eq!(Executable::from_json(&json).unwrap(), exe);
    let step = serde_json::to_value(&exe.body[1]).unwrap();
    assert_eq!(step["kind"], "for_each");
    assert_eq!(step["over"], json!({ "items": "files" }));
    assert!(Executable::from_json(&json.replace("\"at_once\":1", "\"at_once\":0")).is_err());
}

#[test]
fn an_altered_loop_is_refused() {
    let returning = Step::Return {
        line: 3,
        value: Value::Text("x".to_owned()),
    };
    let parallel = Step::Parallel {
        line: 3,
        branches: vec![saving(4)],
    };
    let nested = Step::ForEach(Loop {
        line: 3,
        ..repeating(vec![saving(4)])
    });
    for (step, message) in [
        (returning, "line 3: Return cannot go inside a loop"),
        (parallel, "line 3: In parallel cannot go inside a loop"),
        (nested, "line 3: another loop cannot go inside a loop"),
    ] {
        let exe = with_loop(repeating(vec![step]));
        assert_eq!(exe.check().unwrap_err(), message);
    }
    let crowded = Loop {
        at_once: NonZeroU32::new(17).unwrap(),
        ..repeating(vec![saving(3)])
    };
    assert_eq!(
        with_loop(crowded).check().unwrap_err(),
        "line 2: a loop runs at most 16 items at once"
    );
    let mut greedy = with_loop(repeating(vec![saving(3)]));
    greedy.can.clear();
    greedy.body.remove(0);
    assert_eq!(
        greedy.check().unwrap_err(),
        "line 3: `fs.write in docs/a.txt` is not covered by the program"
    );
}

#[test]
fn an_altered_scope_is_refused_on_load() {
    let loaded = |scope: serde_json::Value| {
        let exe = with_step_can("fs.read in docs/", "fs.read in docs/");
        let mut json = serde_json::to_value(&exe).unwrap();
        json["can"][0]["scope"] = scope;
        Executable::from_json(&json.to_string())
    };
    for path in [
        "/",
        "",
        "/etc/",
        "..",
        "../x/",
        "docs/../secret.txt",
        "docs/..",
        "docs//",
        "./docs/",
        "a b/",
    ] {
        let expected = Scope::path(path).unwrap_err();
        let refused = loaded(serde_json::json!({ "path": path })).unwrap_err();
        assert!(refused.contains(&expected), "{path}: {refused}");
    }
    for host in [
        "",
        "api..example.com",
        "user@example.com",
        "example.com:443",
    ] {
        let expected = Scope::host(host).unwrap_err();
        let refused = loaded(serde_json::json!({ "host": host })).unwrap_err();
        assert!(refused.contains(&expected), "{host}: {refused}");
    }
    let refused = loaded(serde_json::json!({ "resource": "a b" })).unwrap_err();
    assert!(refused.contains("lock class `a b`"), "{refused}");
    for name in ["", "team eva"] {
        let expected = Scope::address(name).unwrap_err();
        let refused = loaded(serde_json::json!({ "address": name })).unwrap_err();
        assert!(refused.contains(&expected), "{name}: {refused}");
    }
    let address = serde_json::json!({ "address": "team@example.com" });
    let read: Scope = serde_json::from_value(address).unwrap();
    assert_eq!(read, Scope::address("team@example.com").unwrap());
    assert!(loaded(serde_json::json!({ "path": "docs/" })).is_ok());
}

#[test]
fn an_altered_scope_of_a_step_is_refused_on_load() {
    let exe = with_step_can("fs.read in docs/", "fs.read in docs/a.txt");
    let json = serde_json::to_string(&exe).unwrap();
    let altered = json.replace("docs/a.txt", "docs/../secret.txt");
    assert_ne!(altered, json);
    let refused = Executable::from_json(&altered).unwrap_err();
    assert!(
        refused.contains("cannot have empty, `.` or `..` segments"),
        "{refused}"
    );
}
