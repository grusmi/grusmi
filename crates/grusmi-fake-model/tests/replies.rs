use grusmi_fake_model::{Replies, serve};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const WRITTEN: &str = r#"{
  "Write a reply": [
    { "calls": [{ "name": "fs.write", "arguments": { "path": "refund.txt" } }] },
    { "result": "Sorry, Ana.", "despite": ["fs.write refund.txt"] }
  ],
  "a reply": [{ "reason": "no idea" }],
  "Slow": [{ "result": 3, "seconds": 1.5 }]
}"#;

fn replies() -> Replies {
    serde_json::from_str(WRITTEN).unwrap()
}

fn asked(text: &str, answered: usize) -> Vec<Value> {
    let mut messages = vec![json!({ "role": "user", "content": text })];
    messages.resize(
        answered + 1,
        json!({ "role": "assistant", "content": null }),
    );
    messages
}

fn called(messages: &[Value]) -> (String, Value) {
    let body = replies().answer(messages).unwrap().body;
    let function = &body["choices"][0]["message"]["tool_calls"][0]["function"];
    let arguments = function["arguments"].as_str().unwrap();
    (
        function["name"].as_str().unwrap().to_owned(),
        serde_json::from_str(arguments).unwrap(),
    )
}

#[test]
fn each_turn_of_a_conversation_gets_its_reply_and_the_last_one_repeats() {
    let (name, arguments) = called(&asked("Write a reply", 0));
    assert_eq!(
        (name.as_str(), arguments),
        ("fs.write", json!({ "path": "refund.txt" }))
    );
    for answered in [1, 2] {
        let (name, arguments) = called(&asked("Write a reply", answered));
        assert_eq!(name, "sys_exit");
        assert_eq!(
            arguments,
            json!({ "outcome": "done", "result": "Sorry, Ana.", "despite": ["fs.write refund.txt"] })
        );
    }
}

#[test]
fn the_first_text_of_the_file_that_matches_wins() {
    assert_eq!(called(&asked("Write a reply", 0)).0, "fs.write");
    let (_, arguments) = called(&asked("Read a reply", 0));
    assert_eq!(
        arguments,
        json!({ "outcome": "failed", "reason": "no idea" })
    );
}

#[test]
fn content_in_parts_is_read_and_a_turn_can_be_slow() {
    let parts = json!([{ "type": "text", "text": "Slow" }]);
    let answer = replies()
        .answer(&[json!({ "role": "user", "content": parts })])
        .unwrap();
    assert_eq!(answer.delay.as_millis(), 1500);
}

#[test]
fn a_prompt_without_a_reply_shows_its_end() {
    let prompt = format!("{}ñ the end", "ñ".repeat(500));
    let error = replies().answer(&asked(&prompt, 0)).err().unwrap();
    assert!(error.starts_with("no reply for: ñ"), "{error}");
    assert!(error.ends_with("the end"), "{error}");
    assert!(error.chars().count() < 220, "{error}");
}

#[test]
fn a_file_with_a_mistake_is_refused() {
    for (written, told) in [
        (r#"{ "x": [] }"#, "`x` has no turns"),
        (r#"{ "x": [{ "resul": 1 }] }"#, "resul"),
        ("[]", "an object"),
    ] {
        let error = serde_json::from_str::<Replies>(written).unwrap_err();
        assert!(error.to_string().contains(told), "{error}");
    }
}

async fn exchange(port: u16, method: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!(
        "{method} /v1/chat/completions HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer
}

#[tokio::test]
async fn it_answers_over_http() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(serve(listener, replies()));
    let asked = json!({ "messages": asked("Write a reply", 0) }).to_string();
    let answer = exchange(port, "POST", &asked).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.contains("fs.write"), "{answer}");
    let unknown = exchange(port, "POST", r#"{"messages":[]}"#).await;
    assert!(unknown.starts_with("HTTP/1.1 400"), "{unknown}");
    assert!(
        exchange(port, "POST", "{")
            .await
            .starts_with("HTTP/1.1 400")
    );
    assert!(exchange(port, "GET", "").await.contains(r#"{"data":[]}"#));
}
