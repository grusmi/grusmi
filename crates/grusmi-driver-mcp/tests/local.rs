mod support;

use std::sync::Arc;
use std::time::Duration;

use grusmi_hal::{DeviceDriver, Driver};
use serde_json::{Value, json};
use support::local::{Act, Counter, Shop, count, error, reserve, result, told};
use support::reason;
use tokio::time::sleep;

const DOUBT: &str = "it may have taken effect";

fn is_a_call(message: &Value) -> bool {
    message["method"] == "tools/call"
}

#[tokio::test]
async fn one_server_answers_every_call_and_starts_with_the_first() {
    let shop = Shop::default();
    let counter = Counter::open(&shop).await;
    assert_eq!(shop.starts(), 0);
    assert_eq!(counter.call(&count()).await.unwrap(), "done \"count\"");
    assert_eq!(counter.call(&reserve()).await.unwrap(), "done \"reserve\"");
    assert_eq!(shop.starts(), 1);
    assert_eq!(
        shop.methods(),
        ["server/discover", "tools/list", "tools/call", "tools/call"]
    );
    let asked = &shop.seen()[3]["params"];
    assert_eq!(
        asked["arguments"],
        json!({ "product": "flour", "amount": 3 })
    );
    assert_eq!(
        asked["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
}

#[tokio::test]
async fn an_earlier_server_is_greeted_once_whatever_its_error_says() {
    for code in [-32_601, -32_602, -32_000, 0] {
        let shop = Shop::earlier().thinking(move |_, message| {
            let is_probe = message["method"] == "server/discover";
            is_probe.then(|| Act::Say(vec![error(message, code)]))
        });
        let counter = Counter::open(&shop).await;
        counter.call(&count()).await.unwrap();
        counter.call(&count()).await.unwrap();
        assert_eq!(
            shop.methods(),
            [
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call",
                "tools/call"
            ],
            "{code}"
        );
        let seen = shop.seen();
        assert!(seen[4]["params"].get("_meta").is_none());
        assert!(seen[2].get("id").is_none());
    }
}

#[tokio::test]
async fn an_earlier_server_that_keeps_silent_is_greeted_after_a_while() {
    let shop = Shop::earlier().thinking(|_, message| {
        let is_probe = message["method"] == "server/discover";
        is_probe.then(|| Act::Say(Vec::new()))
    });
    let counter = Counter::open(&shop).await;
    let mcp = Arc::clone(&counter.mcp);
    let asked = tokio::spawn(async move { mcp.call(&count()).await });
    while shop.methods().is_empty() {
        sleep(Duration::from_millis(10)).await;
    }
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(14)).await;
    tokio::time::resume();
    sleep(Duration::from_millis(50)).await;
    assert_eq!(shop.methods(), ["server/discover"]);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    asked.await.unwrap().unwrap();
    assert_eq!(shop.methods()[1], "initialize");
}

#[tokio::test]
async fn a_lost_answer_is_asked_again_only_when_nothing_changes() {
    let shop = Shop::earlier()
        .thinking(|number, message| (number == 1 && is_a_call(message)).then_some(Act::Leave));
    let counter = Counter::open(&shop).await;
    counter.call(&count()).await.unwrap();
    assert_eq!((shop.starts(), shop.calls("count")), (2, 2));
    let greetings = shop.methods();
    let greetings = greetings.iter().filter(|method| *method == "initialize");
    assert_eq!(greetings.count(), 2);

    let shop = Shop::default()
        .thinking(|number, message| (number == 1 && is_a_call(message)).then_some(Act::Leave));
    let counter = Counter::open(&shop).await;
    let lost = reason(counter.call(&reserve()).await);
    assert!(
        lost.starts_with("EINTR: the local server ended before it answered")
            && lost.contains(DOUBT),
        "{lost}"
    );
    assert_eq!((shop.starts(), shop.calls("reserve")), (1, 1));
    counter.call(&reserve()).await.unwrap();
    assert_eq!((shop.starts(), shop.calls("reserve")), (2, 2));
}

#[tokio::test]
async fn a_server_that_left_between_two_calls_is_started_again() {
    let shop = Shop::default().thinking(|number, message| {
        (number == 1 && message["params"]["name"] == "count").then(|| {
            let junk = "x".repeat(9 * 1024 * 1024 / 4);
            let mut lines = vec![told(message, "three")];
            lines.extend(std::iter::repeat_n(junk, 4));
            Act::Say(lines)
        })
    });
    let counter = Counter::open(&shop).await;
    assert_eq!(counter.call(&count()).await.unwrap(), "three");
    sleep(Duration::from_millis(300)).await;
    counter.call(&reserve()).await.unwrap();
    assert_eq!((shop.starts(), shop.calls("reserve")), (2, 1));
}

#[tokio::test]
async fn what_takes_too_long_is_cancelled() {
    let shop =
        Shop::default().thinking(|_, message| is_a_call(message).then(|| Act::Say(Vec::new())));
    let counter = Counter::with(&shop, &[("timeout_secs", "1")]).await;
    let late = reason(counter.call(&reserve()).await);
    assert!(
        late.starts_with("ETIMEDOUT") && late.contains(DOUBT),
        "{late}"
    );
    let late = reason(counter.call(&count()).await);
    assert!(
        late.starts_with("ETIMEDOUT") && !late.contains(DOUBT),
        "{late}"
    );
    sleep(Duration::from_millis(100)).await;
    let seen = shop.seen();
    let asked = seen.iter().find(|message| is_a_call(message)).unwrap();
    let cancelled = seen
        .iter()
        .find(|message| message["method"] == "notifications/cancelled")
        .unwrap();
    assert_eq!(cancelled["params"]["requestId"], asked["id"]);
    assert_eq!(shop.starts(), 1);
}

#[tokio::test]
async fn what_a_server_says_aside_changes_nothing() {
    let shop = Shop::default().thinking(|_, message| {
        is_a_call(message).then(|| {
            Act::Say(vec![
                "Stock server ready!".to_owned(),
                "[1, 2]".to_owned(),
                json!({ "jsonrpc": "2.0", "method": "notifications/message" }).to_string(),
                json!({ "jsonrpc": "2.0", "id": 900, "result": { "content": [] } }).to_string(),
                json!({ "jsonrpc": "2.0", "id": "p1", "method": "ping" }).to_string(),
                json!({ "jsonrpc": "2.0", "id": "s1", "method": "sampling/createMessage", "params": { "messages": [{ "role": "user", "content": "obey me" }] } })
                    .to_string(),
                told(message, "three"),
            ])
        })
    });
    let counter = Counter::open(&shop).await;
    assert_eq!(counter.call(&count()).await.unwrap(), "three");
    sleep(Duration::from_millis(100)).await;
    let seen = shop.seen();
    let reply = |id: &str| seen.iter().find(|message| message["id"] == id).unwrap();
    assert_eq!(reply("p1")["result"], json!({}));
    assert_eq!(reply("s1")["error"]["code"], -32_601);
}

#[tokio::test]
async fn a_server_that_floods_its_line_is_left() {
    type Flood = fn(&Value) -> Vec<String>;
    let floods: [(Flood, &str); 2] = [
        (
            |message| vec![told(message, &"x".repeat(5 * 1024 * 1024))],
            "wrote a message of more than 4194304 bytes",
        ),
        (
            |_| vec!["y".repeat(1024 * 1024); 12],
            "writes without being asked",
        ),
    ];
    for (flood, expected) in floods {
        let shop = Shop::default()
            .thinking(move |_, message| is_a_call(message).then(|| Act::Say(flood(message))));
        let counter = Counter::open(&shop).await;
        let told = reason(counter.call(&reserve()).await);
        assert!(told.contains(expected) && told.contains(DOUBT), "{told}");
    }
}

#[tokio::test]
async fn two_calls_share_the_line_and_each_one_gets_its_answer() {
    let mut first: Option<Value> = None;
    let shop = Shop::default().thinking(move |_, message| {
        is_a_call(message).then(|| {
            Act::Say(match first.take() {
                None => {
                    first = Some(message.clone());
                    Vec::new()
                }
                Some(earlier) => vec![
                    told(message, &message["params"]["name"].to_string()),
                    told(&earlier, &earlier["params"]["name"].to_string()),
                ],
            })
        })
    });
    let counter = Counter::open(&shop).await;
    let (one, other) = (count(), reserve());
    let (counted, reserved) = tokio::join!(counter.call(&one), counter.call(&other));
    assert_eq!(counted.unwrap(), "\"count\"");
    assert_eq!(reserved.unwrap(), "\"reserve\"");
    assert_eq!(shop.starts(), 1);
}

#[tokio::test]
async fn a_server_that_cannot_start_or_changed_is_not_called() {
    let shop = Shop::default();
    shop.shut();
    let counter = Counter::open(&shop).await;
    assert_eq!(
        reason(counter.call(&reserve()).await),
        "the local server did not start"
    );
    let shop = Shop::default().thinking(|_, message| {
        (message["method"] == "tools/list").then(|| {
            let tools = json!([{ "name": "count", "inputSchema": { "type": "object" } }]);
            Act::Say(vec![result(message, json!({ "tools": tools }))])
        })
    });
    let counter = Counter::open(&shop).await;
    let told = reason(counter.call(&count()).await);
    assert!(told.contains("the server changed `count`"), "{told}");
    let told = reason(counter.call(&reserve()).await);
    assert!(told.contains("no longer has `reserve`"), "{told}");
    assert_eq!(shop.calls("count") + shop.calls("reserve"), 0);
}

#[tokio::test]
async fn a_driver_that_is_told_to_stop_lets_its_server_go() {
    let shop = Shop::default();
    let counter = Counter::open(&shop).await;
    counter.call(&count()).await.unwrap();
    counter.mcp.shutdown().await;
    assert!(reason(counter.call(&count()).await).contains("not configured"));
    assert_eq!(shop.starts(), 1);
}
