use std::collections::BTreeMap;
use std::net::IpAddr;

use grusmi_abi::network::{Host, NetworkRule, network_rules, split_authority};
use grusmi_abi::{Confidentiality, DriverClass, Isolation, NodeManifest};

fn rule(text: &str) -> NetworkRule {
    text.parse()
        .unwrap_or_else(|error| panic!("{text}: {error}"))
}

fn name(text: &str) -> Host {
    Host::Name(text.to_owned())
}

fn literal(text: &str) -> Host {
    Host::Address(text.parse::<IpAddr>().unwrap())
}

fn node(driver: &str, settings: &[(&str, &str)], network: &[&str]) -> NodeManifest {
    NodeManifest {
        name: "cloud".to_owned(),
        driver: driver.to_owned(),
        class: DriverClass::Device,
        max_confidentiality: Confidentiality::Public,
        settings: settings
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        secrets: Vec::new(),
        network: network.iter().map(|entry| (*entry).to_owned()).collect(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: None,
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    }
}

fn openai(base_url: &str, network: &[&str]) -> NodeManifest {
    node("openai", &[("base_url", base_url)], network)
}

fn shown(node: &NodeManifest) -> (Vec<String>, Option<&'static str>) {
    let network = network_rules(node).unwrap();
    let rules = network.rules.iter().map(NetworkRule::to_string).collect();
    (rules, network.derived_from)
}

#[test]
fn a_rule_round_trips() {
    let cases = [
        (
            "api.openai.com",
            name("api.openai.com"),
            443,
            false,
            "api.openai.com:443",
        ),
        (
            "api.openai.com:8443",
            name("api.openai.com"),
            8443,
            false,
            "api.openai.com:8443",
        ),
        (
            "ollama.lan:11434/private",
            name("ollama.lan"),
            11434,
            true,
            "ollama.lan:11434/private",
        ),
        (
            "ollama/private",
            name("ollama"),
            443,
            true,
            "ollama:443/private",
        ),
        (
            "127.0.0.1:11434",
            literal("127.0.0.1"),
            11434,
            true,
            "127.0.0.1:11434",
        ),
        (
            "10.0.0.1/private",
            literal("10.0.0.1"),
            443,
            true,
            "10.0.0.1:443",
        ),
        ("8.8.8.8", literal("8.8.8.8"), 443, false, "8.8.8.8:443"),
        ("[::1]:11434", literal("::1"), 11434, true, "[::1]:11434"),
        (
            "[2606:4700::1111]",
            literal("2606:4700::1111"),
            443,
            false,
            "[2606:4700::1111]:443",
        ),
    ];
    for (text, host, port, private, canonical) in cases {
        let parsed = rule(text);
        assert_eq!(
            parsed,
            NetworkRule {
                host,
                port,
                private
            },
            "{text}"
        );
        assert_eq!(parsed.to_string(), canonical);
        assert_eq!(rule(canonical), parsed);
    }
}

#[test]
fn a_rule_that_is_not_exact_is_not_a_rule() {
    for text in [
        "",
        ":443",
        "api.openai.com:",
        "api.openai.com:0",
        "api.openai.com:65536",
        "api.openai.com:+443",
        "api.openai.com:0443",
        "api.openai.com:https",
        "api.openai.com:443:443",
        "api.openai.com/public",
        "api.openai.com/PRIVATE",
        "api.openai.com/private/private",
        "8.8.8.8/private",
        "https://api.openai.com",
        "::1",
        "[::1",
        "[::1]443",
        "[127.0.0.1]",
        "[fe80::1%eth0]",
        "[api.openai.com]",
        "10.0.0.0/8",
    ] {
        assert!(text.parse::<NetworkRule>().is_err(), "{text}");
    }
}

#[test]
fn odd_spellings_of_an_address_are_not_hosts() {
    let long_label = "a".repeat(64);
    let long_name = format!("{}.test", ["a".repeat(63).as_str(); 4].join("."));
    for text in [
        "127.1",
        "0x7f000001",
        "0X7F000001",
        "2130706433",
        "0177.0.0.1",
        "127.0.0.0x1",
        "1.2.3.4.",
        "a..b",
        ".a",
        "a..",
        ".",
        "",
        "*.example.com",
        "user@host",
        "host/path",
        "host:443",
        "exämple.com",
        "ⓛocalhost",
        "exa mple.com",
        "example.com\n",
        "-a.test",
        "a-.test",
        "[::1",
        "::1",
        &long_label,
        &long_name,
    ] {
        assert!(Host::parse(text).is_err(), "{text:?}");
    }
}

#[test]
fn case_and_a_final_dot_do_not_matter() {
    assert_eq!(Host::parse("API.OpenAI.com."), Ok(name("api.openai.com")));
    assert_eq!(Host::parse("LOCALHOST."), Ok(name("localhost")));
    assert_eq!(
        Host::parse("xn--exmple-cua.com").unwrap().to_string(),
        "xn--exmple-cua.com"
    );
}

#[test]
fn a_service_name_with_an_underscore_is_a_host() {
    assert_eq!(Host::parse("ollama_server"), Ok(name("ollama_server")));
    assert_eq!(
        shown(&openai("http://ollama_server:11434/v1", &[])).0,
        ["ollama_server:11434"]
    );
}

#[test]
fn an_international_name_is_asked_for_in_punycode() {
    let error = Host::parse("bücher.test").unwrap_err();
    assert_eq!(
        error,
        "\"bücher.test\" is not a host name: write it in punycode (xn--...)"
    );
}

#[test]
fn a_mapped_address_is_its_ipv4() {
    assert_eq!(Host::parse("[::ffff:127.0.0.1]"), Ok(literal("127.0.0.1")));
    assert_eq!(rule("[::ffff:7f00:1]:80"), rule("127.0.0.1:80"));
}

#[test]
fn a_literal_private_address_is_declared_by_itself() {
    for text in [
        "127.0.0.1:1",
        "192.168.1.7:1",
        "169.254.169.254:80",
        "[::1]:1",
        "[64:ff9b::7f00:1]:1",
    ] {
        assert!(rule(text).private, "{text}");
    }
    assert!(!rule("1.1.1.1").private);
}

#[test]
fn localhost_is_private() {
    assert!(rule("localhost:11434").private);
    assert_eq!(rule("localhost:11434").to_string(), "localhost:11434");
    assert_eq!(rule("localhost/private"), rule("localhost"));
    assert!(!rule("db.localhost").private);
    assert!(!rule("ollama.lan").private);
}

#[test]
fn a_rule_admits_its_host_and_port_only() {
    let rule = rule("api.openai.com");
    assert!(rule.admits(&name("api.openai.com"), 443));
    assert!(!rule.admits(&name("api.openai.com"), 80));
    assert!(!rule.admits(&name("evil.api.openai.com"), 443));
    assert!(!rule.admits(&name("openai.com"), 443));
}

#[test]
fn an_authority_keeps_the_absence_of_a_port() {
    assert_eq!(split_authority("a.test"), Ok((name("a.test"), None)));
    assert_eq!(split_authority("[::1]:80"), Ok((literal("::1"), Some(80))));
    assert!(split_authority("user@a.test:80").is_err());
}

#[test]
fn an_existing_openai_node_derives_its_rule_from_base_url() {
    for (base_url, expected) in [
        ("https://api.openai.com/v1", "api.openai.com:443"),
        ("HTTPS://API.OpenAI.com", "api.openai.com:443"),
        ("http://api.openai.com/v1", "api.openai.com:80"),
        ("https://api.openai.com:8443?a=b", "api.openai.com:8443"),
        ("http://localhost:11434/v1", "localhost:11434"),
        ("http://127.0.0.1:18080/v1", "127.0.0.1:18080"),
        ("http://[::1]:11434/v1", "[::1]:11434"),
        ("http://ollama.lan:11434/v1", "ollama.lan:11434"),
        ("https://user:key@api.openai.com/v1", "api.openai.com:443"),
    ] {
        let expected = (vec![expected.to_owned()], Some("base_url"));
        assert_eq!(shown(&openai(base_url, &[])), expected, "{base_url}");
    }
}

#[test]
fn a_base_url_that_two_readers_could_understand_differently_is_an_error() {
    for base_url in [
        "",
        "api.openai.com/v1",
        "ftp://api.openai.com",
        "https:///v1",
        "https://api.openai.com\\@evil.test/v1",
        "https://api.openai.com\t.evil.test/v1",
        "https://127.1/v1",
        "https://exämple.com/v1",
        "https://hunter2@/v1",
        "https://user:hunter2/x@api.test/v1",
    ] {
        let error = network_rules(&openai(base_url, &[])).unwrap_err();
        assert!(
            error.starts_with("node \"cloud\": base_url"),
            "{base_url}: {error}"
        );
        assert!(!error.contains("hunter2"), "{error}");
    }
}

#[test]
fn an_http_node_derives_its_hosts() {
    let http = |hosts| node("http", &[("hosts", hosts)], &[]);
    let expected = ["a.test:80", "a.test:443", "b.test:8080"].map(str::to_owned);
    assert_eq!(
        shown(&http("a.test, B.test:8080")),
        (expected.to_vec(), Some("hosts"))
    );
    assert_eq!(
        shown(&http("a.test, a.test:443")).0,
        ["a.test:80", "a.test:443"]
    );
    assert_eq!(shown(&node("http", &[], &[])), (Vec::new(), None));
    let error = network_rules(&http("a.test, b.test/private")).unwrap_err();
    assert_eq!(
        error,
        "node \"cloud\": hosts entry \"b.test/private\": \"b.test/private\" is not a host name"
    );
}

#[test]
fn a_mail_node_derives_its_rule_from_its_server() {
    let mail = |server: &str, network: &[&str]| node("mail", &[("server", server)], network);
    let derived = Some("server");
    for (server, rule) in [
        ("smtp.example.com:465", "smtp.example.com:465"),
        (" SMTP.example.com:2465 ", "smtp.example.com:2465"),
        ("127.0.0.1:465", "127.0.0.1:465"),
    ] {
        assert_eq!(shown(&mail(server, &[])), (vec![rule.to_owned()], derived));
    }
    assert_eq!(shown(&node("mail", &[], &[])), (Vec::new(), None));
    let written = ["smtp.example.com:465"];
    assert_eq!(
        shown(&mail("smtp.example.com:465", &written)),
        (vec![written[0].to_owned()], None)
    );
    for (server, network, message) in [
        (
            "smtp.example.com",
            &[][..],
            "node \"cloud\": server cannot be read: it has no port, as in smtp.example.com:465",
        ),
        (
            "smtp://x",
            &[],
            "node \"cloud\": server cannot be read: \"//x\" is not a port",
        ),
        (
            "smtp.example.com:465",
            &["smtp.example.com:587"],
            "node \"cloud\": network does not cover smtp.example.com:465, which server needs",
        ),
        (
            "smtp.example.com:465",
            &["smtp.example.com:465", "extra.example:443"],
            "node \"cloud\": network has extra.example:443, and a mail node only reaches its server, smtp.example.com:465",
        ),
    ] {
        assert_eq!(network_rules(&mail(server, network)).unwrap_err(), message);
    }
}

#[test]
fn an_external_node_without_network_has_no_rules() {
    let settings = [("base_url", "https://a.test"), ("hosts", "b.test")];
    assert_eq!(shown(&node("acme", &settings, &[])), (Vec::new(), None));
    assert_eq!(
        shown(&node("acme", &settings, &["c.test"])),
        (vec!["c.test:443".to_owned()], None)
    );
}

#[test]
fn network_must_cover_the_settings() {
    let error = network_rules(&openai("https://api.openai.com/v1", &["a.test"])).unwrap_err();
    assert_eq!(
        error,
        "node \"cloud\": network does not cover api.openai.com:443, which base_url needs"
    );
    let covered = openai(
        "http://ollama.lan:11434/v1",
        &["a.test", "ollama.lan:11434/private"],
    );
    assert_eq!(
        shown(&covered),
        (
            vec![
                "a.test:443".to_owned(),
                "ollama.lan:11434/private".to_owned()
            ],
            None
        )
    );
    let http = node("http", &[("hosts", "a.test")], &["a.test"]);
    assert_eq!(
        network_rules(&http).unwrap_err(),
        "node \"cloud\": network does not cover a.test:80, which hosts needs"
    );
}

#[test]
fn an_unreadable_entry_is_named() {
    let error = network_rules(&node("acme", &[], &["a.test", "*.b.test"])).unwrap_err();
    assert_eq!(
        error,
        "node \"cloud\": network entry \"*.b.test\": \"*.b.test\" is not a host name"
    );
}

#[test]
fn deriving_does_not_change_the_digest() {
    let node = openai("https://api.openai.com/v1", &[]);
    let before = node.digest();
    network_rules(&node).unwrap();
    assert_eq!(node.digest(), before);
    assert_eq!(
        before,
        "37c9b4bdd36e70eb43d2ed6554ffb54217643c4dcc334f9bc41a62ce21ceaa53"
    );
}

#[test]
fn a_name_of_a_private_network_asks_to_be_marked() {
    let lines = |settings: &[(&str, &str)], network: &[&str]| {
        let driver = if settings[0].0 == "hosts" {
            "http"
        } else {
            "openai"
        };
        network_rules(&node(driver, settings, network))
            .unwrap()
            .with_private_names_marked()
    };
    let base_url = |url| lines(&[("base_url", url)], &[]);
    for url in [
        "https://api.example.com/v1",
        "http://localhost:11434/v1",
        "http://192.168.1.4:11434/v1",
        "https://lan.example.com/v1",
        "https://mylan/",
    ] {
        let expected = url
            .contains("mylan")
            .then(|| vec!["mylan:443/private".to_owned()]);
        assert_eq!(base_url(url), expected, "{url}");
    }
    assert_eq!(
        base_url("http://ollama.lan:11434/v1"),
        Some(vec!["ollama.lan:11434/private".to_owned()])
    );
    assert_eq!(
        base_url("http://gpu.home.arpa/v1"),
        Some(vec!["gpu.home.arpa:80/private".to_owned()])
    );
    let hosts = [("hosts", "example.com:443, wiki.internal:80, 10.0.0.3:80")];
    assert_eq!(
        lines(&hosts, &[]),
        Some(
            ["example.com:443", "wiki.internal:80/private", "10.0.0.3:80"]
                .map(str::to_owned)
                .to_vec()
        )
    );
    let url = [("base_url", "http://ollama.lan:11434/v1")];
    assert_eq!(lines(&url, &["ollama.lan:11434/private"]), None);
}

#[test]
fn only_the_bundled_models_derive_their_host_from_their_base_url() {
    let settings = [("base_url", "https://models.example.com/v1")];
    for driver in ["openai", "gemini", "anthropic"] {
        let (rules, from) = shown(&node(driver, &settings, &[]));
        assert_eq!(rules, ["models.example.com:443"], "{driver}");
        assert_eq!(from, Some("base_url"));
    }
    assert!(shown(&node("acme.core", &settings, &[])).0.is_empty());
}
