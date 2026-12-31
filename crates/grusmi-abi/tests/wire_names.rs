use grusmi_abi::{CoreSpec, Input, Output, TraceEvent};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn round_trip<T: DeserializeOwned + Serialize>(value: Value) -> Value {
    let parsed: T = serde_json::from_value(value).unwrap();
    serde_json::to_value(parsed).unwrap()
}

#[test]
fn queued_and_cancelled_jobs_keep_job_names() {
    for name in ["job_queued", "job_cancelled"] {
        let value = round_trip::<TraceEvent>(json!({ "event": name, "job": 1 }));
        assert_eq!(value["event"], name);
    }
}

#[test]
fn a_state_change_names_the_process_by_its_pid() {
    let value = round_trip::<TraceEvent>(json!({
        "event": "state_changed", "pid": 7, "from": "ready", "to": "done"
    }));
    assert_eq!(value["pid"], 7);
}

#[test]
fn a_core_declares_its_features() {
    let value = round_trip::<CoreSpec>(json!({
        "id": "c1", "family": "fake", "features": ["tools", "vision"],
        "context_window": 128000,
        "cost": { "input": 3.0, "output": 15.0, "cached_input": 0.3 },
        "concurrency": 2, "tokens_per_minute": null, "speed_tps": 80.0,
        "cache": { "kind": "explicit", "ttl": "5m" },
        "max_confidentiality": "confidential"
    }));
    assert_eq!(value["features"], json!(["tools", "vision"]));
}

#[test]
fn a_reclaim_travels_as_reclaimed() {
    let value = round_trip::<TraceEvent>(json!({
        "event": "reclaimed", "pid": 1, "cause": "pressure",
        "evicted": ["msg:1:2"], "before": 900, "after": 400
    }));
    assert_eq!(value["event"], "reclaimed");
}

#[test]
fn questions_go_to_the_operator() {
    let ask = round_trip::<Output>(json!({
        "type": "ask_operator", "pid": 1, "question": "Which file?"
    }));
    assert_eq!(ask["type"], "ask_operator");
    let reply = round_trip::<Input>(json!({
        "type": "external", "pid": 1,
        "event": { "kind": "operator_reply", "text": "calc.py" }
    }));
    assert_eq!(reply["event"]["kind"], "operator_reply");
    let blocked = round_trip::<TraceEvent>(json!({
        "event": "state_changed", "pid": 1, "from": "ready", "to": { "blocked": "operator" }
    }));
    assert_eq!(blocked["to"]["blocked"], "operator");
}
