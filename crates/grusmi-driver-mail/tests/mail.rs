mod support;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use grusmi_abi::Confidentiality;
use grusmi_abi::device::{DriverClass, OpClass};
use grusmi_driver_mail::mail_manifest;
use grusmi_hal::{DeviceCall, DeviceDriver, Driver, DriverError};
use grusmi_lang::{Phrases, compile};
use mail_parser::MessageParser;
use serde_json::json;
use support::egress::{FakeNetwork, PUBLIC};
use support::postbox::Postbox;
use support::{
    Desk, FROM, KEY, PASSWORD, SERVER, Secrets, TEAM, call, letter, password, reason, settings,
};

const LIMIT: usize = 1024 * 1024;
const LONGEST_LINE: usize = 998;

struct Read {
    subject: String,
    text: String,
    id: String,
}

fn read(data: &str) -> Read {
    let message = MessageParser::default().parse(data.as_bytes()).unwrap();
    Read {
        subject: message.subject().unwrap().to_owned(),
        text: message.body_text(0).unwrap().into_owned(),
        id: message.message_id().unwrap().to_owned(),
    }
}

async fn delivered(call: &DeviceCall) -> String {
    let postbox = Postbox::open().await;
    let desk = Desk::open(&postbox).await;
    desk.send(call).await.unwrap();
    postbox.only().data
}

#[tokio::test]
async fn a_message_reaches_the_address_the_operator_allowed() {
    let postbox = Postbox::open().await;
    let desk = Desk::open(&postbox).await;

    let answer = desk.send(&letter("It rains.", "Rain")).await;

    assert_eq!(answer, Ok(format!("sent 9 bytes to {TEAM}")));
    let received = postbox.only();
    let verbs: Vec<&str> = received
        .commands
        .iter()
        .map(|command| command.split([' ', ':']).next().unwrap())
        .collect();
    assert_eq!(verbs, ["EHLO", "AUTH", "MAIL", "RCPT", "DATA", "QUIT"]);
    assert_eq!(received.commands[2], format!("MAIL FROM:<{FROM}>"));
    assert_eq!(received.commands[3], format!("RCPT TO:<{TEAM}>"));
    let message = MessageParser::default()
        .parse(received.data.as_bytes())
        .unwrap();
    let from = message.from().unwrap().mailboxes().next().unwrap();
    let to = message.to().unwrap().mailboxes().next().unwrap();
    assert_eq!(from.address(), Some(FROM));
    assert_eq!(to.address(), Some(TEAM));
    assert!(message.date().is_some());
    let read = read(&received.data);
    assert_eq!(
        (read.subject.as_str(), read.text.trim_end()),
        ("Rain", "It rains.")
    );
}

#[tokio::test]
async fn the_message_is_plain_text_in_utf8() {
    let data = delivered(&letter("Llueve en Bogotá", "Lluvia")).await;
    assert!(
        data.contains("Content-Type: text/plain; charset=utf-8\r\n"),
        "{data}"
    );
}

#[tokio::test]
async fn the_identifier_comes_from_the_idempotency_key() {
    let first = read(&delivered(&letter("one", "One")).await).id;
    let again = read(&delivered(&letter("one", "One")).await).id;
    let mut other = letter("one", "One");
    other.idempotency_key = Some("run-7:1:2:4".to_owned());
    let other = read(&delivered(&other).await).id;
    assert_eq!(first, again);
    assert_ne!(first, other);
    assert!(first.ends_with("@example.com"), "{first}");
    assert!(!first.contains(KEY), "{first}");
}

#[tokio::test]
async fn a_message_without_an_idempotency_key_is_refused() {
    let desk = Desk::open(&Postbox::open().await).await;
    let mut sent = letter("one", "One");
    sent.idempotency_key = None;
    assert_eq!(
        reason(desk.send(&sent).await),
        "a message needs an idempotency key"
    );
    assert!(desk.stayed_home());
}

#[tokio::test]
async fn a_message_without_a_subject_gets_a_general_one() {
    let data = delivered(&call(json!({ "text": "It rains.", "to": TEAM }))).await;
    assert_eq!(read(&data).subject, "A message from a program");
}

#[tokio::test]
async fn an_address_outside_the_list_is_out_of_scope_and_opens_no_connection() {
    let desk = Desk::open(&Postbox::open().await).await;
    for to in [
        "boss@example.com",
        "team@example.com.evil.com",
        "TEAM@example.com",
        "xteam@example.com",
    ] {
        let sent = call(json!({ "text": "hi", "to": to }));
        let refused = DriverError::OutOfScope {
            op: "mail.send".to_owned(),
            target: to.to_owned(),
        };
        assert_eq!(desk.send(&sent).await, Err(refused));
    }
    assert!(desk.stayed_home());
}

#[tokio::test]
async fn the_domain_of_an_address_ignores_case() {
    let postbox = Postbox::open().await;
    let listed = [("to", "ana@example.org, team@EXAMPLE.com")];
    let desk = Desk::towards(&postbox, &listed, password()).await;
    let sent = call(json!({ "text": "hi", "to": "team@Example.COM" }));
    desk.send(&sent).await.unwrap();
    assert_eq!(postbox.only().commands[3], format!("RCPT TO:<{TEAM}>"));
}

#[tokio::test]
async fn an_address_that_is_not_one_is_refused_without_repeating_it() {
    let desk = Desk::open(&Postbox::open().await).await;
    for to in [
        "team@example.com\r\nRCPT TO:<boss@example.com>",
        "team@example.com\n",
        "team@example.com,boss@example.com",
        "Team <team@example.com>",
        "team@example.com\0",
        "téam@example.com",
        "\"team\"@example.com",
        "\"victim@evil.com\"@example.com",
        "team@192.0.2.1",
        "team@example",
        "team",
        "",
    ] {
        let sent = call(json!({ "text": "hi", "to": to }));
        assert_eq!(
            reason(desk.send(&sent).await),
            "`to` is not an email address",
            "{to:?}"
        );
    }
    assert!(desk.stayed_home());
}

#[tokio::test]
async fn a_subject_with_a_line_break_or_a_control_character_is_refused() {
    let desk = Desk::open(&Postbox::open().await).await;
    for subject in [
        "Rain\r\nBcc: boss@example.com",
        "Rain\n",
        "Rain\rSnow",
        "Rain\u{2028}Snow",
        "Rain\u{85}Snow",
        "Rain\0",
        "Rain\u{1b}[31m",
        "Rain\tSnow",
    ] {
        assert_eq!(
            reason(desk.send(&letter("hi", subject)).await),
            "the subject has a line break or a control character",
            "{subject:?}"
        );
    }
    assert!(desk.stayed_home());
}

#[tokio::test]
async fn a_subject_with_accents_and_emojis_arrives_whole() {
    let long = "Mañana lloverá en Bogotá 🌧️ y en Medellín 👨‍👩‍👧 ".repeat(8);
    for subject in ["¿Lloverá mañana?", "🌧️", "a: b; c <d>", long.trim_end()] {
        let data = delivered(&letter("hi", subject)).await;
        assert!(data.is_ascii(), "{data}");
        assert_eq!(read(&data).subject, subject);
        assert!(data.lines().all(|line| line.len() <= LONGEST_LINE));
    }
}

#[tokio::test]
async fn a_subject_too_long_for_one_line_is_refused() {
    let whole = "y".repeat(900);
    let data = delivered(&letter("hi", &whole)).await;
    assert_eq!(read(&data).subject, whole);
    assert!(data.lines().all(|line| line.len() <= LONGEST_LINE));
    let desk = Desk::open(&Postbox::open().await).await;
    let refused = desk.send(&letter("hi", &"y".repeat(901))).await;
    assert_eq!(reason(refused), "the subject is longer than 900 bytes");
}

#[tokio::test]
async fn any_text_arrives_as_it_was_written() {
    let long = "y".repeat(5000);
    for text in [
        "",
        ".",
        "one\n.\ntwo",
        "one\n..\n.two\n",
        "one\r\n.\r\nQUIT\r\n",
        "From the start",
        "=?utf-8?q?one?= =3D",
        "¿Lloverá? 🌧️\nSí.",
        "雨が降ります",
        "a nul \0 and an escape \u{1b}[31m",
        "trailing space \nand tab\t\n",
        &long,
    ] {
        let data = delivered(&letter(text, "Rain")).await;
        assert!(data.is_ascii(), "{data}");
        assert!(data.lines().all(|line| line.len() <= LONGEST_LINE));
        let arrived = read(&data).text.replace("\r\n", "\n");
        let written = text.replace("\r\n", "\n");
        assert_eq!(
            arrived.strip_suffix('\n').unwrap_or(&arrived),
            written.strip_suffix('\n').unwrap_or(&written),
            "{text:?}"
        );
    }
}

#[tokio::test]
async fn a_text_of_more_than_one_mebibyte_is_refused_and_never_cut() {
    let whole = "é".repeat(LIMIT / 2);
    let data = delivered(&letter(&whole, "Rain")).await;
    assert_eq!(read(&data).text.trim_end().len(), LIMIT);
    let desk = Desk::open(&Postbox::open().await).await;
    let refused = desk.send(&letter(&"y".repeat(LIMIT + 1), "Rain")).await;
    assert_eq!(reason(refused), "the text is larger than 1 MiB");
    assert!(desk.stayed_home());
}

#[tokio::test]
async fn confidential_data_only_leaves_through_a_node_that_admits_it() {
    let secret = DeviceCall {
        confidentiality: Confidentiality::Confidential,
        ..letter("the numbers", "Numbers")
    };
    let postbox = Postbox::open().await;
    for changes in [&[][..], &[("confidential", "false")]] {
        let desk = Desk::towards(&postbox, changes, password()).await;
        assert_eq!(
            reason(desk.send(&secret).await),
            "this node does not send confidential data"
        );
        assert!(desk.stayed_home());
    }
    let admits = [("confidential", "true")];
    let desk = Desk::towards(&postbox, &admits, password()).await;
    desk.send(&secret).await.unwrap();
    assert_eq!(read(&postbox.only().data).text.trim_end(), "the numbers");
}

#[tokio::test]
async fn a_bad_configuration_is_refused() {
    let desk = Desk::nowhere();
    let mut missing = settings(&[]);
    let mut cases = Vec::new();
    for name in ["server", "from", "to"] {
        let value = missing.remove(name).unwrap();
        cases.push((format!("no {name}"), missing.clone(), password()));
        missing.insert(name.to_owned(), value);
    }
    for (name, value) in [
        ("server", ""),
        ("server", "secure.test"),
        ("server", "smtps://secure.test:465"),
        ("server", "secure.test:0"),
        ("from", "kernel"),
        ("from", "Kernel <kernel@example.com>"),
        ("from", "kernel@example.com\r\nBcc: boss@example.com"),
        ("to", ""),
        ("to", "team@example.com,"),
        ("to", "team"),
        ("user", ""),
        ("user", "one\ntwo"),
        ("confidential", "no"),
        ("timeout_secs", "0"),
        ("timeout_secs", "51"),
        ("timeout_secs", "soon"),
        ("ca_file", "/srv/lost.pem"),
    ] {
        let changed = settings(&[(name, value)]);
        cases.push((format!("{name}={value}"), changed, password()));
    }
    let two: Secrets = [("a", PASSWORD), ("b", PASSWORD)]
        .map(|(name, value)| (name.to_owned(), value.as_bytes().to_vec()))
        .into();
    cases.push(("two secrets".to_owned(), settings(&[]), two));
    for value in [&b"hunter2\xff"[..], b"hunter2\0", b"hunter2\r\n"] {
        let secret = [("smtp".to_owned(), value.to_vec())].into();
        cases.push((format!("{value:?}"), settings(&[]), secret));
    }
    for (name, settings, secrets) in cases {
        match desk.mail.configure(&settings, &secrets).await {
            Err(DriverError::Permanent { reason }) => {
                assert!(!reason.contains("hunter2"), "{name}: {reason}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    let error = desk.send(&letter("hi", "Rain")).await;
    assert_eq!(reason(error), "the driver is not configured");
}

#[tokio::test]
async fn the_node_can_name_another_user_for_the_login() {
    for (changes, user) in [(&[][..], FROM), (&[("user", "apikey")], "apikey")] {
        let postbox = Postbox::open().await;
        let desk = Desk::towards(&postbox, changes, password()).await;
        desk.send(&letter("hi", "Rain")).await.unwrap();
        let login = postbox.only().commands[1].clone();
        let token = login.strip_prefix("AUTH PLAIN ").unwrap();
        let clear = STANDARD.decode(token).unwrap();
        assert_eq!(clear, format!("\0{user}\0{PASSWORD}").as_bytes());
    }
}

#[tokio::test]
async fn a_node_without_a_secret_sends_without_a_login() {
    let postbox = Postbox::open().await;
    let desk = Desk::towards(&postbox, &[], Secrets::new()).await;
    desk.send(&letter("hi", "Rain")).await.unwrap();
    assert!(postbox.only().commands[1].starts_with("MAIL FROM"));
}

#[tokio::test]
async fn missing_or_malformed_arguments_are_refused() {
    let desk = Desk::open(&Postbox::open().await).await;
    for (arguments, expected) in [
        (json!({ "to": TEAM }), "missing argument `text`"),
        (json!({ "text": 7, "to": TEAM }), "missing argument `text`"),
        (json!({ "text": "hi" }), "missing argument `to`"),
        (
            json!({ "text": "hi", "to": TEAM, "subject": 7 }),
            "the argument `subject` is not text",
        ),
        (
            json!({ "_raw": "{\"text\"" }),
            "the arguments are malformed JSON",
        ),
    ] {
        assert_eq!(reason(desk.send(&call(arguments)).await), expected);
    }
    assert!(desk.stayed_home());
}

#[tokio::test]
async fn an_unknown_operation_is_a_typed_error() {
    let desk = Desk::open(&Postbox::open().await).await;
    let mut unknown = letter("hi", "Rain");
    unknown.op = "mail.read".to_owned();
    let expected = DriverError::UnknownOperation {
        op: "mail.read".to_owned(),
    };
    assert_eq!(desk.mail.call(&unknown).await, Err(expected));
}

#[tokio::test]
async fn a_server_the_proxy_does_not_admit_is_explained() {
    let network = FakeNetwork::to("127.0.0.1:9".parse().unwrap()).answering(&[PUBLIC]);
    let desk = Desk::closed(network, &["other.test:465"]);
    desk.mail
        .configure(&settings(&[]), &password())
        .await
        .unwrap();
    assert_eq!(
        reason(desk.send(&letter("hi", "Rain")).await),
        format!("nothing was sent: the network of this node does not admit {SERVER}")
    );
}

#[test]
fn sending_is_the_only_operation_and_it_emits() {
    let manifest = mail_manifest();
    assert_eq!(manifest.check(), Ok(()));
    assert_eq!(manifest.class, DriverClass::Device);
    let [send] = manifest.ops.as_slice() else {
        panic!("{:?}", manifest.ops);
    };
    assert_eq!(send.name, "mail.send");
    assert_eq!(send.class, OpClass::Emit);
    assert!(send.exports && send.effects);
    assert_eq!(send.destinations, ["to"]);
    assert_eq!(
        send.phrases,
        ["Send {text} to {to}", "Send {text} to {to} about {subject}"]
    );
}

#[test]
fn a_program_sends_with_both_phrases_and_only_to_a_written_address() {
    let manifest = mail_manifest();
    let phrases = Phrases::new(&manifest.ops).unwrap();
    let compiled = |line: &str| {
        let input = if line.contains("{who}") {
            "Input who (public): someone\n"
        } else {
            ""
        };
        let source = format!("Program warn\n{input}\n{line}\nReturn \"done\"\n");
        compile(&source, &phrases)
    };
    for line in [
        "Send \"It rains\" to team@example.com",
        "Send {who} to team@example.com",
        "Send \"It rains\" to team@example.com about \"Rain\"",
        "Send \"It rains\" to team@example.com about {who}",
    ] {
        assert!(compiled(line).is_ok(), "{line}: {:?}", compiled(line));
    }
    for line in [
        "Send \"It rains\" to {who}",
        "Send \"It rains\" to {who}@example.com",
    ] {
        assert!(compiled(line).is_err(), "{line}");
    }
}
