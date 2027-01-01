use std::collections::BTreeMap;

use grusmi_abi::Confidentiality;
use grusmi_abi::destinations::{
    Listed, WrittenDestination, addressee, admits, canonical, email, goes_to, listed,
    listed_places, setting_of, written_destinations,
};
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::{Executable, Limits, Piece, Scope, Step};
use grusmi_abi::flows::OpFacts;
use grusmi_abi::{EXE_FORMAT, Loop, Over, Schema};

fn facts(op: &str) -> Option<OpFacts> {
    let destinations: &[&str] = match op {
        "mail.send" => &["to"],
        "fs.write" => &["path"],
        "http.post" => &["url"],
        "desk.file" => &["path", "drawer"],
        _ => return None,
    };
    Some(OpFacts {
        class: OpClass::Emit,
        exports: true,
        ceiling: Confidentiality::Confidential,
        confidentiality: Confidentiality::Public,
        destinations: destinations.iter().map(ToString::to_string).collect(),
    })
}

fn text(text: &str) -> Vec<Piece> {
    vec![Piece::Text(text.to_owned())]
}

fn act(line: u32, op: &str, arguments: &[(&str, Vec<Piece>)]) -> Step {
    Step::Act {
        line,
        text: String::new(),
        op: op.to_owned(),
        arguments: arguments
            .iter()
            .map(|(name, pieces)| ((*name).to_owned(), pieces.clone()))
            .collect(),
        can: vec![op.parse().unwrap()],
        reads: Vec::new(),
        schema: Schema::Text,
        into: None,
    }
}

fn program(body: Vec<Step>) -> Executable {
    Executable {
        format: EXE_FORMAT,
        name: "p".to_owned(),
        goal: None,
        can: Vec::new(),
        shares: Vec::new(),
        commands: BTreeMap::new(),
        operations: BTreeMap::new(),
        inputs: Vec::new(),
        body,
        output: Schema::Text,
        line_table: grusmi_abi::LineTable::default(),
    }
}

fn to(line: u32, op: &str, parameter: &str, address: &str) -> WrittenDestination {
    WrittenDestination {
        line,
        op: op.to_owned(),
        parameter: parameter.to_owned(),
        address: address.to_owned(),
    }
}

#[test]
fn the_destinations_of_a_program_are_found_wherever_they_are_written() {
    let send = |line, address| act(line, "mail.send", &[("to", text(address))]);
    let body = vec![
        send(3, "a@x.com"),
        Step::Parallel {
            line: 4,
            branches: vec![send(5, "b@x.com"), send(6, "c@x.com")],
        },
        Step::If {
            line: 7,
            condition: serde_json::from_value(serde_json::json!({
                "of": { "var": "x" },
                "test": { "kind": "flag", "value": true }
            }))
            .unwrap(),
            then: vec![send(8, "d@x.com")],
            otherwise: vec![send(10, "e@x.com")],
        },
    ];
    assert_eq!(
        written_destinations(&program(body), &facts),
        [
            to(3, "mail.send", "to", "a@x.com"),
            to(5, "mail.send", "to", "b@x.com"),
            to(6, "mail.send", "to", "c@x.com"),
            to(8, "mail.send", "to", "d@x.com"),
            to(10, "mail.send", "to", "e@x.com"),
        ]
    );
}

#[test]
fn the_destinations_inside_a_loop_are_found() {
    let body = vec![Step::ForEach(Loop {
        line: 3,
        each: "city".to_owned(),
        over: Over::Items("cities".to_owned()),
        schema: Schema::Text,
        at_once: std::num::NonZeroU32::MIN,
        messages: None,
        collect: None,
        body: vec![act(4, "mail.send", &[("to", text("a@x.com"))])],
    })];
    assert_eq!(
        written_destinations(&program(body), &facts),
        [to(4, "mail.send", "to", "a@x.com")]
    );
}

#[test]
fn a_path_a_site_a_content_and_an_unknown_operation_are_not_addresses() {
    let body = vec![
        act(3, "fs.write", &[("path", text("a.txt"))]),
        act(4, "http.post", &[("url", text("https://x.com"))]),
        act(5, "mail.nope", &[("to", text("a@x.com"))]),
        act(6, "mail.send", &[("text", text("hello"))]),
        act(
            7,
            "desk.file",
            &[("path", text("a.txt")), ("drawer", text("top"))],
        ),
    ];
    assert_eq!(
        written_destinations(&program(body), &facts),
        [to(7, "desk.file", "drawer", "top")]
    );
}

#[test]
fn a_destination_with_a_variable_is_not_a_written_address() {
    let mixed = vec![
        Piece::Text("team-".to_owned()),
        Piece::Var("city".to_owned()),
    ];
    let body = vec![act(3, "mail.send", &[("to", mixed)])];
    assert_eq!(written_destinations(&program(body), &facts), []);
}

#[test]
fn a_list_of_a_node_is_read_with_its_spaces() {
    assert_eq!(listed("a@x.com, b@x.com ,"), ["a@x.com", "b@x.com"]);
    assert_eq!(listed(" "), Vec::<String>::new());
}

#[test]
fn a_list_admits_what_it_names_and_nothing_else() {
    let list = listed("Team@Example.com, #general");
    for (address, admitted) in [
        ("Team@Example.com", true),
        ("Team@example.COM", true),
        ("team@example.com", false),
        ("Team@example.com.evil.com", false),
        ("#general", true),
        ("#General", false),
        ("", false),
    ] {
        assert_eq!(admits(&list, address), admitted, "{address}");
    }
}

#[test]
fn the_addresses_of_an_agent_are_written_destinations_too() {
    let can = ["mail.look", "mail.send to a@x.com", "mail.send to b@x.com"];
    let body = vec![Step::Agent {
        line: 3,
        objective: "Tell them.".to_owned(),
        can: can.map(|text| text.parse().unwrap()).to_vec(),
        limits: Limits::default(),
        reads: Vec::new(),
        schema: Schema::Text,
        into: None,
    }];
    assert_eq!(
        written_destinations(&program(body), &facts),
        [
            to(3, "mail.send", "to", "a@x.com"),
            to(3, "mail.send", "to", "b@x.com"),
        ]
    );
}

#[test]
fn an_operation_has_an_addressee_only_when_it_has_a_single_destination_of_its_own() {
    let of = |names: &[&str]| {
        let names: Vec<String> = names.iter().map(ToString::to_string).collect();
        addressee(&names).map(str::to_owned)
    };
    assert_eq!(of(&["to"]).as_deref(), Some("to"));
    for names in [&[][..], &["path"], &["url"], &["to", "cc"], &["path", "to"]] {
        assert_eq!(of(names), None, "{names:?}");
    }
}

#[test]
fn an_email_address_is_a_plain_name_and_a_domain_with_a_dot() {
    for (written, kept) in [
        ("team@example.com", "team@example.com"),
        ("Team.One@Mail.EXAMPLE.com", "Team.One@mail.example.com"),
        ("a.!#$%&'*+/=?^_{|}~-9@x.co", "a.!#$%&'*+/=?^_{|}~-9@x.co"),
        ("a@xn--bcher-kva.example", "a@xn--bcher-kva.example"),
        ("a@1.example", "a@1.example"),
    ] {
        assert_eq!(email(written).as_deref(), Some(kept));
    }
    let long_name = format!("{}@example.com", "a".repeat(65));
    let long_label = format!("a@{}.com", "b".repeat(64));
    let long_domain = format!("a@{}com", "b.".repeat(127));
    for refused in [
        "",
        "team",
        "@example.com",
        "team@",
        "team@example",
        "team@example.",
        "team@.com",
        "team@exam_ple.com",
        "team@-example.com",
        "team@example-.com",
        "team@example..com",
        "team@192.0.2.1",
        "team@[192.0.2.1]",
        "team@2001:db8::1",
        "bot@[IPv6:2001:db8::1]",
        "\"a,b\"@example.com",
        "\"victim@evil.com\"@example.com",
        "\"a<b>\"@example.com",
        "one@two@example.com",
        "a,b@example.com",
        "a b@example.com",
        "a`b@example.com",
        ".a@example.com",
        "a.@example.com",
        "a..b@example.com",
        "Ana <ana@example.com>",
        "ñu@example.com",
        "team@ñu.com",
        "team@example.com ",
        "team@example.com\n",
        &long_name,
        &long_label,
        &long_domain,
    ] {
        assert_eq!(email(refused), None, "{refused:?}");
    }
}

#[test]
fn only_the_domain_of_an_email_address_is_the_same_in_any_case() {
    assert_eq!(canonical("Team@EXAMPLE.com"), "Team@example.com");
    for other in ["Ana", "@Channel", "Room@Server", "IBAN-1"] {
        assert_eq!(canonical(other), other);
    }
    let list = ["Ana".to_owned(), "team@example.com".to_owned()];
    assert!(admits(&list, "team@EXAMPLE.com"));
    assert!(!admits(&list, "Team@example.com"));
    assert!(!admits(&list, "ana"));
}

#[test]
fn a_destination_keeps_its_domain_in_lowercase_wherever_it_is_written() {
    let body = vec![act(3, "mail.send", &[("to", text("a@X.com"))])];
    assert_eq!(
        written_destinations(&program(body), &facts),
        [to(3, "mail.send", "to", "a@x.com")]
    );
    let scope = Scope::address("a@X.com").unwrap();
    assert_eq!(scope, Scope::Address("a@x.com".to_owned()));
    let read: Scope = serde_json::from_str(r#"{"address":"a@X.com"}"#).unwrap();
    assert_eq!(read, scope);
}

#[test]
fn a_place_is_compared_with_the_rule_of_its_parameter() {
    let list =
        |places: &[&str]| -> Vec<String> { places.iter().map(ToString::to_string).collect() };
    let sites = list(&["metrics.example.com", "10.0.0.7:8080", "not a host"]);
    for (url, goes) in [
        ("https://metrics.example.com/a", true),
        ("http://METRICS.example.com", true),
        ("https://metrics.example.com:8443/a", false),
        ("http://10.0.0.7:8080/a?b", true),
        ("http://10.0.0.7/a", false),
        ("https://metrics.example.com.evil.example/", false),
        ("https://other.example/metrics.example.com", false),
    ] {
        assert_eq!(goes_to("url", &sites, url), goes, "{url}");
    }
    let people = list(&["ana@Example.com"]);
    assert!(goes_to("to", &people, "ana@example.com"));
    assert!(!goes_to("to", &people, "eva@example.com"));
    assert_eq!((setting_of("url"), setting_of("to")), ("hosts", "to"));
}

#[test]
fn the_places_of_an_operation_come_from_the_settings_of_its_node() {
    let spec = |class: OpClass, destination: &str| OpSpec {
        name: "node.act".to_owned(),
        description: String::new(),
        parameters: serde_json::json!({}),
        confidentiality: Confidentiality::Public,
        exports: true,
        effects: class != OpClass::Observe,
        class,
        mode: None,
        destinations: vec![destination.to_owned()],
        phrases: Vec::new(),
        returns: None,
    };
    let settings = [("site", "a.example, b.example"), ("hosts", "c.example")]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
    let places = |driver: &str, class: OpClass, destination: &str| {
        listed_places(driver, &spec(class, destination), &settings)
    };
    let only = |name: &str, places: &[&str]| {
        let places = places.iter().map(ToString::to_string).collect();
        Listed::from([(name.to_owned(), places)])
    };
    assert_eq!(
        places("mcp", OpClass::Observe, "site"),
        only("site", &["a.example", "b.example"])
    );
    assert_eq!(
        places("http", OpClass::Observe, "url"),
        only("url", &["c.example"])
    );
    assert_eq!(places("mine", OpClass::Observe, "url"), Listed::new());
    assert_eq!(places("mcp", OpClass::Observe, "repo"), Listed::new());
    assert_eq!(places("mail", OpClass::Emit, "to"), only("to", &[]));
    assert_eq!(places("files", OpClass::Change, "path"), Listed::new());
}
