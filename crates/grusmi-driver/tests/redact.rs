use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use grusmi_driver::redact::{Late, Redactor, lines};
use grusmi_hal::DriverError;
use tokio::io::{AsyncRead, AsyncWriteExt, ReadBuf};
use tokio::net::UnixStream;

const SECRET: &str = "sk-h/nter2+ñ=&";
const FORMS: [&str; 6] = [
    SECRET,
    "c2staC9udGVyMivDsT0m",
    "c2staC9udGVyMivDsT0m=",
    "sk-h%2Fnter2%2B%C3%B1%3D%26",
    "sk-h%2fnter2%2b%c3%b1%3d%26",
    "[c2staC9udGVyMivDsT0m]",
];

fn redactor(secrets: &[&str]) -> Redactor {
    let named = secrets.iter().enumerate();
    let secrets: BTreeMap<String, Vec<u8>> = named
        .map(|(index, secret)| (index.to_string(), secret.as_bytes().to_vec()))
        .collect();
    Redactor::new(&secrets)
}

async fn logged(redactor: &Redactor, pieces: &[&[u8]]) -> Vec<String> {
    let (reader, mut writer) = UnixStream::pair().unwrap();
    let pieces: Vec<Vec<u8>> = pieces.iter().map(|piece| piece.to_vec()).collect();
    let written = tokio::spawn(async move {
        for piece in pieces {
            writer.write_all(&piece).await.unwrap();
            tokio::task::yield_now().await;
        }
    });
    let mut seen = Vec::new();
    lines(reader, redactor, |line| seen.push(line)).await;
    written.await.unwrap();
    seen
}

#[tokio::test]
async fn a_secret_leaves_in_none_of_its_forms() {
    let redactor = redactor(&[SECRET]);
    for form in FORMS {
        let line = format!("before {form} after\n");
        let seen = logged(&redactor, &[line.as_bytes()]).await;
        assert!(seen[0].starts_with("before "), "{seen:?}");
        assert!(seen[0].contains("[secret]"), "{form}: {seen:?}");
        assert!(seen[0].ends_with(" after"), "{seen:?}");
        for part in ["nter2", "udGVy"] {
            assert!(!seen[0].contains(part), "{form}: {seen:?}");
        }
    }
}

#[test]
fn both_alphabets_of_base64_are_hidden() {
    let redactor = redactor(&["key>>>???~~~"]);
    for text in ["a2V5Pj4+Pz8/fn5+", "a2V5Pj4-Pz8_fn5-"] {
        assert_eq!(redactor.text(text), "[secret]");
    }
}

#[test]
fn a_secret_inside_a_larger_base64_is_hidden_too() {
    let redactor = redactor(&["hunter2hunter2"]);
    for text in [
        "dTpodW50ZXIyaHVudGVyMg==",
        "dXM6aHVudGVyMmh1bnRlcjI=",
        "dXNlOmh1bnRlcjJodW50ZXIy",
    ] {
        let clean = redactor.text(text);
        assert!(clean.contains("[secret]"), "{text}: {clean}");
        assert!(clean.len() < 20, "{text}: {clean}");
    }
}

#[tokio::test]
async fn a_secret_split_between_two_reads_is_hidden() {
    let redactor = redactor(&[SECRET]);
    let line = format!("a {SECRET} b\n");
    let bytes = line.as_bytes();
    for cut in 1..bytes.len() {
        let seen = logged(&redactor, &[&bytes[..cut], &bytes[cut..]]).await;
        assert_eq!(seen, ["a [secret] b"], "cut at {cut}");
    }
}

#[tokio::test]
async fn a_long_line_is_cut_without_showing_half_a_secret() {
    let hidden = "word".repeat(5);
    let redactor = redactor(&[&hidden]);
    for start in 4_060..4_100 {
        let line = format!("{}{hidden}{}\n", "x".repeat(start), "y".repeat(9_000));
        let seen = logged(&redactor, &[line.as_bytes(), b"next\n"]).await;
        assert_eq!(seen.len(), 2);
        assert!(seen[0].len() <= 4_096 + "[secret]".len());
        assert!(!seen[0].contains("word"), "{start}");
        assert_eq!(seen[1], "next");
    }
    let many = format!("{}{}", hidden.repeat(300), "z");
    let seen = logged(&redactor, &[many.as_bytes()]).await;
    assert!(!seen[0].contains("word"));
}

#[tokio::test]
async fn a_cut_after_hidden_characters_does_not_show_half_a_secret() {
    let hidden = "word".repeat(5);
    let redactor = redactor(&[&hidden]);
    for start in 3_900..4_100 {
        let line = format!("{}{}{hidden}", "\u{0}".repeat(100), "x".repeat(start));
        let line = format!("{line}{}\n", "y".repeat(9_000));
        let seen = logged(&redactor, &[line.as_bytes()]).await;
        assert!(!seen[0].contains("word"), "{start}");
    }
}

#[tokio::test]
async fn a_long_line_fills_the_limit() {
    let line = "x".repeat(9_000);
    for redactor in [Redactor::default(), redactor(&["0123456789"])] {
        let seen = logged(&redactor, &[line.as_bytes()]).await;
        assert_eq!(seen[0].len(), 4_096);
    }
}

#[tokio::test]
async fn control_characters_never_reach_the_log() {
    let redactor = redactor(&["hunter2"]);
    let line = "\u{1b}[31mred\u{1b}[0m\tand\r \u{9b}hun\u{0}ter2\u{7f}\n".as_bytes();
    let seen = logged(&redactor, &[line, b"\xff\xfe end"]).await;
    assert_eq!(seen[0], "[31mred[0m and [secret]");
    assert!(seen[1].ends_with(" end"));
}

#[tokio::test]
async fn a_noisy_driver_is_cut_and_counted() {
    let redactor = Redactor::default();
    let burst = "line\n".repeat(250);
    let (reader, mut writer) = UnixStream::pair().unwrap();
    let written = tokio::spawn(async move {
        writer.write_all(burst.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        writer.write_all(b"later\n").await.unwrap();
    });
    let mut seen = Vec::new();
    lines(reader, &redactor, |line| seen.push(line)).await;
    written.await.unwrap();
    assert_eq!(seen.len(), 102);
    assert_eq!(seen[100..], ["[150 lines left out]", "later"]);
}

#[test]
fn every_text_of_an_error_is_clean() {
    let redactor = redactor(&["hunter2", "hunter2-long"]);
    let dirty = || "x hunter2-long hunter2".to_owned();
    for error in [
        DriverError::Permanent { reason: dirty() },
        DriverError::UnknownOperation { op: dirty() },
        DriverError::OutOfScope {
            op: dirty(),
            target: dirty(),
        },
        DriverError::InterfaceMismatch {
            ours: "ours".to_owned(),
            theirs: dirty(),
        },
    ] {
        let clean = format!("{:?}", redactor.error(error));
        assert!(clean.contains("x [secret] [secret]"), "{clean}");
        assert!(!clean.contains("hunter2"), "{clean}");
    }
}

#[test]
fn the_lines_of_a_long_secret_are_hidden_one_by_one() {
    let redactor = redactor(&["-----BEGIN KEY-----\nMIIEvgIBADAN\n-----END KEY-----"]);
    assert_eq!(redactor.text("got MIIEvgIBADAN"), "got [secret]");
}

#[test]
fn a_text_of_a_driver_cannot_mislead_a_terminal_or_split_a_secret() {
    let redactor = redactor(&["hunter2"]);
    let text = redactor.text("a\u{202e}b hun\u{200b}ter2 \u{1b}[2J");
    assert_eq!(text, "ab [secret] [2J");
}

#[test]
fn without_secrets_nothing_changes() {
    assert_eq!(Redactor::default().text("información ✓"), "información ✓");
    assert_eq!(redactor(&[""]).text("abc"), "abc");
}

#[test]
fn a_secret_is_hidden_however_a_provider_escapes_it() {
    let secret = "my \"key\"/a+b\\ñ🙂";
    let redactor = redactor(&[secret]);
    for form in [
        "my+%22key%22%2Fa%2Bb%5C%C3%B1%F0%9F%99%82",
        "my%20%22key%22/a+b%5c%c3%b1%f0%9f%99%82",
        r#"my \"key\"/a+b\\ñ🙂"#,
        r#"my \"key\"\/a+b\\\u00f1\ud83d\uDE42"#,
        r#"\u006dy \u0022key\"/a+b\\ñ🙂"#,
    ] {
        assert_eq!(redactor.text(&format!("<{form}>")), "<[secret]>", "{form}");
    }
}

#[test]
fn a_short_secret_and_one_with_a_line_ending_are_hidden_in_base64() {
    assert_eq!(redactor(&["pass"]).text("got cGFzcw=="), "got [secret]==");
    let redactor = redactor(&["sk-live-secret\r\n"]);
    for form in [
        "c2stbGl2ZS1zZWNyZXQ",
        "c2stbGl2ZS1zZWNyZXQNCg",
        "sk-live-secret",
    ] {
        assert_eq!(redactor.text(form), "[secret]", "{form}");
    }
}

#[test]
fn a_secret_cut_at_the_end_is_hidden_too() {
    let secret = "sk-live-secret-token-99887766";
    let redactor = redactor(&[secret]);
    let encoded = "c2stbGl2ZS1zZWNyZXQtdG9rZW4tOTk4ODc3NjY";
    for (whole, shortest) in [(secret, 4), (encoded, 6)] {
        for size in shortest..whole.len() {
            for mark in ["", "... [truncated]"] {
                let text = format!("key {}{mark}", &whole[..size]);
                assert_eq!(
                    redactor.text(&text),
                    format!("key [secret]{mark}"),
                    "{text}"
                );
            }
        }
    }
    assert_eq!(redactor.text("key sk-l and more"), "key sk-l and more");
}

#[test]
fn a_snippet_is_cut_after_hiding_and_never_inside_a_secret() {
    let secret = "sk-live-secret-token-99887766";
    let redactor = redactor(&[secret]);
    for start in 150..230 {
        let text = format!("{}{secret}{}", "x".repeat(start), "y".repeat(300));
        let snippet = redactor.snippet(&text, 200);
        assert!(!snippet.contains("sk-"), "{start}: {snippet}");
        assert!(snippet.len() <= 200 + "[secret]".len(), "{start}");
    }
}

struct Endless(Arc<AtomicU64>);

impl AsyncRead for Endless {
    fn poll_read(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let size = buffer.remaining();
        buffer.initialize_unfilled().fill(b'\n');
        buffer.advance(size);
        self.0.fetch_add(size as u64, Ordering::SeqCst);
        Poll::Ready(Ok(()))
    }
}

#[tokio::test(start_paused = true)]
async fn a_driver_that_floods_its_log_is_read_slowly() {
    let read = Arc::new(AtomicU64::new(0));
    let log = Endless(Arc::clone(&read));
    let mut seen = 0;
    let redactor = Redactor::default();
    let flood = lines(log, &redactor, |_| seen += 1);
    let ended = tokio::time::timeout(Duration::from_secs(10), flood).await;
    assert!(ended.is_err());
    let read = read.load(Ordering::SeqCst);
    assert!(read <= 11 * 1024 * 1024, "{read}");
    assert!((1_000..=1_111).contains(&seen), "{seen}");
}

#[tokio::test]
async fn a_secret_learned_later_is_hidden_from_then_on() {
    let late = Late::default();
    let redactor = redactor(&["first-hunter2"]).with_late(late.clone());
    let learn = |text: &str| {
        late.learn(&BTreeMap::from([(
            "token".to_owned(),
            text.as_bytes().to_vec(),
        )]));
    };
    assert_eq!(redactor.text("a token-hunter2 b"), "a token-hunter2 b");
    learn("token-hunter2");
    learn("other-hunter2");
    let said = "first-hunter2, token-hunter2 and other-hunter2";
    let hidden = "[secret], [secret] and [secret]";
    assert_eq!(redactor.text(said), hidden);
    assert_eq!(redactor.snippet(said, said.len()), hidden);
    let error = DriverError::Permanent {
        reason: said.to_owned(),
    };
    let expected = DriverError::Permanent {
        reason: hidden.to_owned(),
    };
    assert_eq!(redactor.error(error), expected);
    let line = format!("{said}\n");
    assert_eq!(logged(&redactor, &[line.as_bytes()]).await, [hidden]);
}
