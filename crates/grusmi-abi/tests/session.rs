use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use grusmi_abi::session::{
    Account, BrowserAnswer, Grant, PUBLIC_CLIENT, SecureAddress, SignedIn, Signing,
    authorization_url, client_document, decoded, encoded, is_a_document, read_scopes,
};
use serde_json::{Value, json};

fn address(text: &str) -> SecureAddress {
    text.parse().unwrap()
}

fn signing() -> Signing {
    Signing {
        issuer: "https://mcp.example".to_owned(),
        resource: "https://mcp.example/mcp".to_owned(),
        authorize: "https://sign.example/authorize".to_owned(),
        token: "https://sign.example/token".to_owned(),
        revoke: None,
        promises_issuer: true,
        takes_documents: true,
        registers: false,
        has_a_renewal_scope: false,
        methods: Vec::new(),
        asked: Vec::new(),
        offered: Vec::new(),
    }
}

fn named(user: &str, workspace: &str, title: &str) -> Account {
    Account::Named {
        user: user.to_owned(),
        workspace: Some(workspace.to_owned()),
        title: Some(title.to_owned()),
    }
}

fn signed_in(account: Account, scopes: &[&str]) -> SignedIn {
    SignedIn {
        issuer: "https://mcp.example".to_owned(),
        account,
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
    }
}

#[test]
fn only_an_encrypted_address_without_tricks_is_read() {
    for text in [
        "http://mcp.example/mcp",
        "https://user@mcp.example/",
        "https://mcp.example/#part",
        "https://mcp.example\\@evil.example/",
        "https://mcp.example/a b",
        "https://méxico.example/",
        "https:///path",
        "javascript:alert(1)",
        "",
    ] {
        assert!(text.parse::<SecureAddress>().is_err(), "{text}");
    }
    let plain = address("HTTPS://MCP.Example/mcp");
    assert_eq!(plain.to_string(), "https://mcp.example/mcp");
    assert_eq!(plain.place(), "mcp.example");
    assert_eq!(
        address("https://a.example:8443/x").place(),
        "a.example:8443"
    );
    assert!(address("https://a.example/x?y=1").has_query());
}

#[test]
fn a_resource_covers_its_server_and_nothing_beside_it() {
    for (resource, url, expected) in [
        ("https://a.example", "https://a.example/mcp", true),
        ("https://a.example/", "https://a.example/mcp", true),
        ("https://a.example/mcp", "https://a.example/mcp", true),
        ("https://a.example/mcp", "https://a.example/mcp/", true),
        ("https://a.example/mcp", "https://a.example/mcp/v2", true),
        ("https://a.example/mcp", "https://a.example/mcpevil", false),
        ("https://a.example/mcp", "https://a.example/", false),
        ("https://a.example", "https://b.example/mcp", false),
        ("https://a.example", "https://a.example:8443/mcp", false),
        ("https://a.example/?x=1", "https://a.example/mcp", false),
    ] {
        let covers = address(resource).covers(&address(url));
        assert_eq!(covers, expected, "{resource} {url}");
    }
}

#[test]
fn a_form_survives_any_text() {
    let pairs = [("a b", "1&2=3"), ("ñ", "+%/"), ("empty", "")];
    let text = encoded(&pairs);
    assert!(text.is_ascii() && !text.contains(' '), "{text}");
    let back = decoded(&text);
    let expected = pairs.map(|(name, value)| (name.to_owned(), value.to_owned()));
    assert_eq!(back, expected);
    assert_eq!(
        decoded("a+b=%zz%4"),
        [("a b".to_owned(), "%zz%4".to_owned())]
    );
}

#[test]
fn the_address_to_sign_in_says_all_the_server_must_check() {
    let scopes = ["files:read".to_owned(), "chat".to_owned()];
    let mut signing = signing();
    let url = |signing: &Signing| {
        authorization_url(
            signing,
            PUBLIC_CLIENT,
            "http://localhost:1/callback",
            "st",
            "ch",
            &scopes,
        )
    };
    let text = url(&signing);
    let (start, query) = text.split_once('?').unwrap();
    assert_eq!(start, signing.authorize);
    let expected = [
        ("response_type", "code"),
        ("client_id", PUBLIC_CLIENT),
        ("redirect_uri", "http://localhost:1/callback"),
        ("state", "st"),
        ("code_challenge", "ch"),
        ("code_challenge_method", "S256"),
        ("resource", "https://mcp.example/mcp"),
        ("scope", "files:read chat"),
    ];
    let expected = expected.map(|(name, value)| (name.to_owned(), value.to_owned()));
    assert_eq!(decoded(query), expected);
    signing.authorize = "https://sign.example/authorize?tenant=1".to_owned();
    assert!(url(&signing).contains("?tenant=1&response_type=code"));
}

#[test]
fn the_answer_of_the_browser_is_read_from_an_address_or_its_end() {
    for text in [
        "http://localhost:47631/callback?code=c1&state=s1&iss=https%3A%2F%2Fmcp.example",
        "  /callback?state=s1&code=c1&iss=https%3A%2F%2Fmcp.example\n",
        "code=c1&state=s1&iss=https%3A%2F%2Fmcp.example#x",
    ] {
        let answer = BrowserAnswer::read(text).unwrap();
        assert_eq!(answer.code.as_deref(), Some("c1"), "{text}");
        assert_eq!(answer.state, "s1");
        assert!(answer.is_from(&signing()), "{text}");
    }
    for text in [
        "",
        "http://localhost/callback",
        "code=c1",
        "state=s1",
        "code=c1&state=",
        "code=c1&code=c2&state=s1",
        "code=c1&state=s1&state=s2",
        "code=c1&state=s1&iss=a&iss=b",
    ] {
        assert!(BrowserAnswer::read(text).is_none(), "{text}");
    }
}

#[test]
fn an_answer_says_which_server_it_is_from_letter_by_letter() {
    let of = |iss: &str| BrowserAnswer::read(&format!("code=c&state=s{iss}")).unwrap();
    let promising = signing();
    let silent = Signing {
        promises_issuer: false,
        ..signing()
    };
    for (iss, when_promised, when_silent) in [
        ("&iss=https%3A%2F%2Fmcp.example", true, true),
        ("&iss=https%3A%2F%2Fmcp.example%2F", false, false),
        ("&iss=https%3A%2F%2FMCP.example", false, false),
        ("&iss=https%3A%2F%2Fevil.example", false, false),
        ("", false, true),
    ] {
        assert_eq!(of(iss).is_from(&promising), when_promised, "{iss}");
        assert_eq!(of(iss).is_from(&silent), when_silent, "{iss}");
    }
}

#[test]
fn permissions_are_read_and_odd_ones_are_refused() {
    let read = |text: &str| read_scopes(text).map(|scopes| scopes.join("|"));
    assert_eq!(read("a:b  c.d"), Ok("a:b|c.d".to_owned()));
    assert_eq!(
        read("users:read,chat:write"),
        Ok("users:read|chat:write".to_owned())
    );
    assert_eq!(read(""), Ok(String::new()));
    for text in [
        "a\u{1b}[2J",
        "a\"b",
        "é",
        &"x".repeat(201),
        &"a ".repeat(101),
    ] {
        assert!(read(text).is_err(), "{text:?}");
    }
}

#[test]
fn an_account_is_who_it_is_and_not_how_it_is_called() {
    let bakery = named("u1", "w1", "Bakery");
    assert_eq!(bakery, named("u1", "w1", "Bakery and sons"));
    assert_ne!(bakery, named("u2", "w1", "Bakery"));
    assert_ne!(bakery, named("u1", "w2", "Bakery"));
    let unnamed = |since_ms| Account::Unnamed { since_ms };
    assert_eq!(unnamed(1), unnamed(1));
    assert_ne!(unnamed(1), unnamed(2));
    assert_ne!(unnamed(0), bakery);
    for (user, workspace, expected) in [
        (None, None, false),
        (Some("u1"), None, false),
        (Some("u1"), Some("w1"), false),
        (Some("u2"), None, true),
        (None, Some("w2"), true),
    ] {
        assert_eq!(bakery.is_another(user, workspace), expected);
    }
    assert!(!unnamed(1).is_another(Some("u1"), None));
}

#[test]
fn what_changed_in_a_sign_in_is_told_with_names() {
    let before = signed_in(named("u1", "w1", "Bakery"), &["read"]);
    assert!(before.changes_since(&before).is_empty());
    let other = signed_in(named("u1", "w2", "Home"), &["read", "write"]);
    assert_eq!(
        other.changes_since(&before),
        [
            "its account was Bakery and is Home",
            "its permissions were read and are read and write",
        ]
    );
    let same_title = signed_in(named("u2", "w1", "Bakery"), &["read"]);
    assert_eq!(
        same_title.changes_since(&before),
        ["its account was user u1, workspace \"Bakery\" and is user u2, workspace \"Bakery\""]
    );
    let unnamed = signed_in(Account::Unnamed { since_ms: 3 }, &["read"]);
    assert_eq!(
        unnamed.changes_since(&before),
        ["someone signed in again, and the server does not say with which account"]
    );
    let elsewhere = SignedIn {
        issuer: "https://other.example".to_owned(),
        scopes: BTreeSet::new(),
        ..before.clone()
    };
    assert_eq!(
        elsewhere.changes_since(&before),
        [
            "it signed in at https://mcp.example and now at https://other.example",
            "its permissions were read and are none named",
        ]
    );
    assert_eq!(
        before.to_string(),
        "user u1, workspace \"Bakery\" at https://mcp.example, permissions read"
    );
}

#[test]
fn a_grant_never_shows_its_tokens() {
    let grant = Grant {
        access: "at-hunter2".to_owned(),
        refresh: Some("rt-hunter2".to_owned()),
        lasts_secs: Some(1),
        scopes: None,
        user: None,
        workspace: None,
        title: None,
    };
    assert!(!format!("{grant:?}").contains("hunter2"));
}

#[test]
fn the_published_client_is_the_one_that_the_code_sends() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../site/public/oauth/client.json");
    let text = fs::read_to_string(file).unwrap();
    let published: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(published, client_document());
    assert_eq!(published["client_id"], json!(PUBLIC_CLIENT));
    assert!(text.len() < 5 * 1024);
    assert!(is_a_document(PUBLIC_CLIENT));
    assert!(!is_a_document("2141029472.691202649728"));
    assert!(!is_a_document("https://grusmi.com/"));
}
