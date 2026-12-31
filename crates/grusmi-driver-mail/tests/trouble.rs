mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use grusmi_hal::{Driver, DriverError};
use support::egress::web::Authority;
use support::egress::{Capture, FakeNetwork, PUBLIC, listen};
use support::postbox::{BEFORE_THE_MESSAGE, Moment, Postbox, Reply};
use support::{Desk, PASSWORD, SERVER, TEAM, letter, password, reason, settings};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinSet;

const BODY: &str = "the numbers of the quarter";
const IN_DOUBT: &str = "it may have taken effect";

async fn failure(moment: Moment, reply: Reply) -> (String, Postbox) {
    let postbox = Postbox::answering(moment, reply).await;
    let desk = Desk::hurried(&postbox).await;
    let error = reason(desk.send(&letter(BODY, "Rain")).await);
    (error, postbox)
}

#[tokio::test]
async fn a_server_that_goes_silent_before_the_message_sent_nothing() {
    let mut visits = JoinSet::new();
    for moment in BEFORE_THE_MESSAGE {
        visits.spawn(async move {
            let (error, postbox) = failure(moment, Reply::Silence).await;
            assert_eq!(
                error, "ETIMEDOUT: nothing was sent: the server did not answer in 1 s",
                "{moment:?}"
            );
            assert_eq!(postbox.only().data, "");
        });
    }
    visits.join_all().await;
}

#[tokio::test]
async fn a_server_that_goes_silent_after_the_message_leaves_a_doubt() {
    for reply in [Reply::Silence, Reply::text("25")] {
        let (error, postbox) = failure(Moment::Message, reply).await;
        assert_eq!(
            error,
            format!("ETIMEDOUT: the server did not confirm the message in 1 s; {IN_DOUBT}")
        );
        assert!(postbox.only().data.contains(BODY));
    }
}

#[tokio::test]
async fn half_an_answer_before_the_message_sent_nothing() {
    let mut visits = JoinSet::new();
    for moment in BEFORE_THE_MESSAGE {
        visits.spawn(async move {
            let (error, postbox) = failure(moment, Reply::text("25")).await;
            assert!(
                error.starts_with("ETIMEDOUT: nothing was sent"),
                "{moment:?}: {error}"
            );
            assert_eq!(postbox.only().data, "");
        });
    }
    visits.join_all().await;
}

#[tokio::test]
async fn a_conversation_cut_before_the_message_sent_nothing() {
    for reply in [Reply::Hangup, Reply::text("nonsense\r\n")] {
        for moment in BEFORE_THE_MESSAGE {
            let (error, postbox) = failure(moment, reply.clone()).await;
            assert!(
                error.starts_with("nothing was sent: the server cut or garbled"),
                "{moment:?}: {error}"
            );
            assert_eq!(postbox.only().data, "");
        }
    }
}

#[tokio::test]
async fn a_conversation_cut_after_the_message_leaves_a_doubt() {
    for reply in [
        Reply::Hangup,
        Reply::text("nonsense\r\n"),
        Reply::text("354 go on\r\n"),
    ] {
        let (error, _postbox) = failure(Moment::Message, reply.clone()).await;
        assert_eq!(
            error,
            format!("EINTR: the server did not confirm the message; {IN_DOUBT}"),
            "{reply:?}"
        );
    }
}

#[tokio::test]
async fn a_refusal_names_the_moment_and_the_code() {
    for (moment, named) in [
        (Moment::Greeting, "the greeting"),
        (Moment::Hello, "the greeting"),
        (Moment::Login, "the login"),
        (Moment::Sender, "the sender"),
        (Moment::Recipient, "the recipient"),
        (Moment::Start, "the message"),
        (Moment::Message, "the message"),
    ] {
        for code in [451, 550] {
            let refusal = Reply::text(&format!("{code}-5.7.1 no\r\n{code} 5.7.1 never\r\n"));
            let (error, _postbox) = failure(moment, refusal).await;
            assert_eq!(
                error,
                format!("nothing was sent: the server refused {named} ({code})"),
                "{moment:?}"
            );
        }
    }
}

#[tokio::test]
async fn data_is_not_sent_unless_the_server_asks_for_it() {
    let (error, postbox) = failure(Moment::Start, Reply::text("250 ok\r\n")).await;
    assert!(error.starts_with("nothing was sent"), "{error}");
    assert_eq!(postbox.only().data, "");
}

#[tokio::test]
async fn an_error_never_repeats_what_the_server_says() {
    let login = "AGtlcm5lbEBleGFtcGxlLmNvbQBodW50ZXIyLWh1bnRlcjI=";
    let echo = format!("{PASSWORD} {login} {BODY} {TEAM}");
    for moment in BEFORE_THE_MESSAGE.into_iter().chain([Moment::Message]) {
        for reply in [
            format!("550 {echo}\r\n"),
            format!("{echo}\r\n"),
            format!("250-{echo}\r\n550 {echo}\r\n"),
        ] {
            let (error, _postbox) = failure(moment, Reply::text(&reply)).await;
            for told in [PASSWORD, login, BODY, TEAM] {
                assert!(!error.contains(told), "{moment:?}: {error}");
            }
        }
    }
}

#[tokio::test]
async fn a_server_without_a_login_never_gets_the_message() {
    let hello = Reply::text("250 secure.test\r\n");
    let (error, postbox) = failure(Moment::Hello, hello).await;
    assert_eq!(
        error,
        "nothing was sent: the server offers no login this driver knows"
    );
    assert_eq!(postbox.only().data, "");
}

#[tokio::test]
async fn a_server_that_never_ends_its_answer_is_left() {
    let endless = Reply::text(&"y".repeat(1024 * 1024));
    let (error, _postbox) = failure(Moment::Greeting, endless).await;
    assert!(error.contains("nothing was sent"), "{error}");
}

#[tokio::test]
async fn a_message_already_accepted_does_not_wait_for_the_farewell() {
    for reply in [Reply::Silence, Reply::Hangup, Reply::text("500 no\r\n")] {
        let postbox = Postbox::answering(Moment::Farewell, reply).await;
        let desk = Desk::open(&postbox).await;
        let started = Instant::now();
        assert!(desk.send(&letter(BODY, "Rain")).await.is_ok());
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(postbox.only().data.contains(BODY));
    }
}

#[tokio::test]
async fn an_unknown_certificate_ends_the_connection_before_the_login() {
    let (postbox, stranger) = (Postbox::open().await, Authority::new());
    let root = stranger.root().display().to_string();
    let desk = Desk::towards(&postbox, &[("ca_file", &root)], password()).await;
    let error = reason(desk.send(&letter(BODY, "Rain")).await);
    assert!(error.starts_with("nothing was sent"), "{error}");
    assert!(error.contains("certificate"), "{error}");
    assert!(postbox.visits().is_empty());
}

#[tokio::test]
async fn a_certificate_for_another_name_ends_the_connection_before_the_login() {
    let postbox = Postbox::open().await;
    let network = FakeNetwork::to(postbox.address).answering(&[PUBLIC]);
    let desk = Desk::closed(network, &["other.test:465"]);
    let root = postbox.root();
    let changes = settings(&[("server", "other.test:465"), ("ca_file", &root)]);
    desk.mail.configure(&changes, &password()).await.unwrap();
    let error = reason(desk.send(&letter(BODY, "Rain")).await);
    assert!(error.contains("certificate"), "{error}");
    assert!(postbox.visits().is_empty());
}

#[tokio::test]
async fn a_server_that_speaks_in_the_clear_learns_nothing() {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let journal = heard.clone();
    let server = listen(move |mut stream| {
        let journal = journal.clone();
        async move {
            let _ = stream
                .write_all(b"220 secure.test ESMTP\r\n250 STARTTLS\r\n")
                .await;
            let mut buffer = [0; 1024];
            while let Ok(read @ 1..) = stream.read(&mut buffer).await {
                journal.lock().unwrap().extend_from_slice(&buffer[..read]);
            }
        }
    })
    .await;
    let desk = Desk::closed(FakeNetwork::to(server).answering(&[PUBLIC]), &[SERVER]);
    desk.mail
        .configure(&settings(&[("timeout_secs", "1")]), &password())
        .await
        .unwrap();
    let error = reason(desk.send(&letter(BODY, "Rain")).await);
    assert!(error.contains("nothing was sent"), "{error}");
    let heard = String::from_utf8_lossy(&heard.lock().unwrap()).into_owned();
    for word in ["EHLO", "STARTTLS", "AUTH", PASSWORD, BODY] {
        assert!(!heard.contains(word), "{heard:?}");
    }
}

#[tokio::test]
async fn a_server_that_cannot_be_reached_sent_nothing() {
    let network = FakeNetwork::to("127.0.0.1:9".parse().unwrap())
        .answering(&[PUBLIC])
        .failing(PUBLIC);
    let desk = Desk::closed(network, &[SERVER]);
    desk.mail
        .configure(&settings(&[]), &password())
        .await
        .unwrap();
    let error = desk.send(&letter(BODY, "Rain")).await;
    assert!(
        matches!(&error, Err(DriverError::Permanent { reason }) if reason.starts_with("nothing was sent")),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_proxy_logs_neither_the_secret_nor_the_message() {
    let (log, _guard) = Capture::start();
    let postbox = Postbox::open().await;
    let desk = Desk::open(&postbox).await;
    desk.send(&letter(BODY, "Rain in the south")).await.unwrap();
    let login = postbox.only().commands[1].clone();
    let token = login.strip_prefix("AUTH PLAIN ").unwrap();
    let text = log.text();
    assert!(!text.is_empty());
    for hidden in [PASSWORD, token, BODY, "Rain in the south"] {
        assert!(!text.contains(hidden), "{hidden}");
    }
}
