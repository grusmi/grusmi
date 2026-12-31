mod support;

use serde_json::{Value, json};
use support::server::{Say, Server, comment as comment_tool, search};
use support::{Desk, look, reason};

async fn surveyed(tools: Vec<Value>) -> Result<grusmi_abi::bridge::Survey, String> {
    let server = Server::with(tools).await;
    let desk = Desk::closed(&server);
    let bare = {
        let mut node = support::draft();
        node.ops.clear();
        node
    };
    desk.configure(&bare, None).await;
    match desk.survey().await {
        Ok(survey) => Ok(survey),
        Err(error) => Err(reason::<()>(Err(error))),
    }
}

fn tool(input: Value) -> Value {
    json!({ "name": "odd", "inputSchema": input })
}

async fn problem(tool: Value) -> Option<String> {
    let survey = surveyed(vec![tool]).await.unwrap();
    survey.tools[0].problem.clone()
}

#[tokio::test]
async fn a_schema_that_cannot_be_trusted_makes_its_tool_unusable() {
    let object = |properties: Value| tool(json!({ "type": "object", "properties": properties }));
    let table = [
        (tool(Value::Null), "not an object"),
        (tool(json!([])), "not an object"),
        (tool(json!({ "type": "string" })), "not an object"),
        (
            object(json!({ "a": { "$ref": "https://evil.test/schema" } })),
            "points outside itself",
        ),
        (
            object(json!({ "a": { "$ref": "other.json#/x" } })),
            "points outside itself",
        ),
        (
            object(json!({ "a": { "anyOf": [{ "$dynamicRef": "//evil.test" }] } })),
            "points outside itself",
        ),
        (
            object(json!({ "a": { "type": "string", "x-mcp-header": "" } })),
            "cannot be written",
        ),
        (
            object(json!({ "a": { "type": "string", "x-mcp-header": "a\r\nb" } })),
            "cannot be written",
        ),
        (
            object(json!({ "a": { "type": "number", "x-mcp-header": "A" } })),
            "cannot be written",
        ),
        (
            object(json!({
                "a": { "type": "string", "x-mcp-header": "Same" },
                "b": { "type": "string", "x-mcp-header": "same" }
            })),
            "the same header twice",
        ),
        (
            object(
                json!({ "a": { "type": "array", "items": { "type": "string", "x-mcp-header": "A" } } }),
            ),
            "where none can be written",
        ),
    ];
    for (tool, expected) in table {
        let told = problem(tool.clone()).await.unwrap_or_default();
        assert!(told.contains(expected), "{tool}: {told}");
    }
}

#[tokio::test]
async fn a_schema_that_points_to_itself_is_read_without_end() {
    let input = json!({
        "type": "object",
        "$defs": {
            "loop": { "$ref": "#/$defs/loop" },
            "wide": { "anyOf": [
                { "$ref": "#/$defs/wide" }, { "$ref": "#/$defs/wide" }, { "$ref": "#/$defs/wide" },
                { "$ref": "#/$defs/wide" }, { "$ref": "#/$defs/wide" }, { "$ref": "#/$defs/wide" }
            ] },
            "text": { "type": "string" }
        },
        "properties": {
            "a": { "$ref": "#/$defs/loop" },
            "b": { "$ref": "#/$defs/wide" },
            "c": { "$ref": "#/$defs/text" },
            "d": { "$ref": "#" }
        }
    });
    let survey = surveyed(vec![tool(input)]).await.unwrap();
    let kinds: Vec<&str> = survey.tools[0]
        .parameters
        .iter()
        .map(|parameter| parameter.kind.label())
        .collect();
    assert_eq!(
        kinds,
        [
            "unknown type, written as JSON",
            "unknown type, written as JSON",
            "text",
            "object, written as JSON"
        ]
    );
}

#[tokio::test]
async fn a_list_without_end_is_cut() {
    let many = (0..1_001)
        .map(|index| json!({ "name": format!("t{index}"), "inputSchema": { "type": "object" } }));
    let told = surveyed(many.collect()).await.unwrap_err();
    assert!(told.contains("more than 1000 tools"), "{told}");

    let server = Server::open().await;
    server.answering(|seen| {
        (seen.method() == "tools/list")
            .then(|| Say::Result(json!({ "tools": [], "nextCursor": "again" })))
    });
    let desk = Desk::closed(&server);
    desk.configure(&support::draft(), None).await;
    let told = reason(desk.survey().await);
    assert!(told.contains("more than 100 pages"), "{told}");
    assert_eq!(server.seen("tools/list").len(), 100);

    let huge =
        json!({ "name": "big", "description": "x".repeat(5 * 1024 * 1024), "inputSchema": {} });
    let told = surveyed(vec![huge]).await.unwrap_err();
    assert!(told.contains("more than 4194304 bytes"), "{told}");
}

#[tokio::test]
async fn an_empty_cursor_is_a_page_and_a_missing_one_is_the_end() {
    let server = Server::open().await;
    server.answering(|seen| {
        (seen.method() == "tools/list").then(|| match seen.body["params"].get("cursor") {
            None => Say::Result(json!({ "tools": [search()], "nextCursor": "" })),
            Some(_) => Say::Result(json!({ "tools": [comment_tool()] })),
        })
    });
    let desk = Desk::closed(&server);
    desk.configure(&support::draft(), None).await;
    assert_eq!(desk.survey().await.unwrap().tools.len(), 2);
}

#[tokio::test]
async fn a_name_that_misleads_or_repeats_makes_its_tool_unusable() {
    let named = |name: &str| json!({ "name": name, "inputSchema": { "type": "object" } });
    for name in ["", "a b", "a\u{202e}b", "a\u{1b}[2J", &"a".repeat(129)] {
        let told = problem(named(name)).await.unwrap_or_default();
        assert!(told.contains("cannot be written in a node"), "{name:?}");
    }
    let survey = surveyed(vec![named("twin"), named("twin")]).await.unwrap();
    assert_eq!(survey.tools.len(), 1);
    assert_eq!(
        survey.tools[0].problem.as_deref(),
        Some("the server lists it twice")
    );
    let told = surveyed(vec![json!({ "inputSchema": {} })])
        .await
        .unwrap_err();
    assert!(told.contains("without a name"), "{told}");
}

#[tokio::test]
async fn an_answer_nested_without_end_is_not_read() {
    let server = Server::open().await;
    let desk = Desk::open(&server).await;
    server.on_call(|seen| {
        let nested = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        let kind = ("Content-Type".to_owned(), "application/json".to_owned());
        let body = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{nested}}}",
            seen.body["id"]
        );
        Say::Status(200, vec![kind], body)
    });
    assert_eq!(reason(desk.call(&look()).await), "the answer is not JSON");
}

#[tokio::test]
async fn an_answer_too_large_is_never_cut_in_half() {
    let server = Server::open().await;
    let desk = Desk::open(&server).await;
    for (size, expected) in [
        (1024 * 1024 + 1, "the result has 1048577 bytes"),
        (5 * 1024 * 1024, "more than 4194304 bytes"),
    ] {
        server.on_call(move |_| support::server::text(&"x".repeat(size)));
        let told = reason(desk.call(&look()).await);
        assert!(told.contains(expected), "{told}");
    }
    server.on_call(|_| support::server::text(&"x".repeat(1024 * 1024)));
    assert_eq!(desk.call(&look()).await.unwrap().len(), 1024 * 1024);
}
