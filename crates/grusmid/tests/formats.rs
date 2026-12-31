mod support;

use grusmi_abi::control::JobStatus;
use grusmi_abi::{CpuResponse, Feature, Finish, JobId, LogLine, TraceEvent, Usage};
use grusmid::start;
use serde_json::{Value, json};
use support::{Reply, assert_replays, crash, finished, run, scripted, wait_until, wal, with_file};
use tempfile::TempDir;

const RISKS: &str =
    "Program risks\n\nList the risks, as a list of text, into risks\nReturn risks\n";
const STRUCTURED: &str = "[[nodes]]\nname = \"ollama-small\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"qwen3:4b-instruct\"\n[nodes.core]\nfeatures = [\"completion\", \"tools\", \"structured_output\"]\n";

fn written(result: Value) -> Reply {
    let object = json!({ "outcome": "done", "result": result, "reason": null, "despite": [] });
    Ok(CpuResponse {
        text: Some(object.to_string()),
        tool_calls: Vec::new(),
        finish: Finish::Stop,
        usage: Usage {
            input: 100,
            output: 20,
            cached_input: None,
            cache_written: None,
        },
        echo: None,
    })
}

fn structured(replies: Vec<Reply>) -> grusmi_runtime::Cores {
    let (mut cores, _) = scripted(vec![("Program risks", replies)]);
    for slot in cores.values_mut() {
        slot.spec.features.push(Feature::new("structured_output"));
    }
    cores
}

fn turns(state: &TempDir) -> usize {
    let started = |line: &&LogLine| {
        matches!(
            line,
            LogLine::Trace {
                event: TraceEvent::TurnStarted { .. },
                ..
            }
        )
    };
    wal(state).iter().filter(started).count()
}

#[tokio::test]
async fn a_step_that_closes_by_its_format_survives_a_restart_and_replays() {
    let state = TempDir::new().unwrap();
    let options = || with_file(&state, STRUCTURED);
    let daemon = start(options(), structured(vec![written(json!(3))]))
        .await
        .unwrap();
    run(&daemon.handle, "risks", RISKS).await;
    wait_until(&daemon.handle, |_| turns(&state) == 2).await;
    crash(daemon).await;

    let daemon = start(options(), structured(vec![written(json!([]))]))
        .await
        .unwrap();
    let summary = finished(daemon.handle.attach(JobId(1)).await.unwrap()).await;
    assert_eq!(summary.status, JobStatus::Done, "{summary:?}");
    assert_eq!(summary.output.as_deref(), Some("[]"));
    assert_replays(&state);
}
