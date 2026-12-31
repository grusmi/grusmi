mod support;

use std::io;
use std::path::Path;
use std::sync::Arc;

use clap::Parser;
use grusmi_cli::{Cli, Context, Environment, execute};
use grusmi_runtime::Cores;
use grusmid::launch;
use serde_json::{Value, json};
use support::{FakeClock, install_program, options};
use tempfile::TempDir;

const RAIN: &str = "Program rain\nInput city: a city\n\nTell the operator {city}\nReturn city\n";

async fn grusmi(home: &Path, args: &[&str]) -> Value {
    let cli = Cli::try_parse_from(["grusmi", "--json"].iter().chain(args)).unwrap();
    let mut out = Vec::new();
    let context = Context {
        environment: Environment {
            runtime_dir: Some(home.join("run")),
            home: Some(home.to_path_buf()),
            ..Environment::default()
        },
        answers: None,
        socket: home.join("grusmi.sock"),
        json: true,
        terminal: false,
        display: grusmi_cli::Display::default(),
        input: &mut io::empty(),
    };
    let _ = execute(cli.command, context, &mut out, &mut io::sink()).await;
    serde_json::from_slice(&out).unwrap()
}

fn schedule_checks(doctor: &Value) -> Vec<&Value> {
    let checks = doctor["checks"].as_array().unwrap().iter();
    checks
        .filter(|check| check["name"].as_str().unwrap().starts_with("schedule"))
        .collect()
}

#[tokio::test]
async fn an_operator_schedules_a_program_and_doctor_tells_when_it_stops_running() {
    let home = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::at("2026-12-29T05:59:00Z"));
    let mut options = options(&home.path().join("state"));
    options.clock = clock.clone();
    let socket = home.path().join("grusmi.sock");
    let service = launch(options, &socket, Cores::new()).await.unwrap();
    install_program(&service.handle, RAIN).await;

    let added = grusmi(
        home.path(),
        &[
            "program",
            "schedule",
            "rain",
            "--every",
            "day 06:00",
            "--input",
            "city=lima",
        ],
    )
    .await;
    assert_eq!(added["schedule"]["zone"], json!("UTC"), "{added}");
    clock.set("2026-12-29T06:00:00Z");
    grusmi(home.path(), &["schedule", "list"]).await;
    let output = grusmi(home.path(), &["job", "output", "1"]).await;
    assert!(output.to_string().contains("lima"), "{output}");
    let shown = grusmi(home.path(), &["schedule", "show", "rain"]).await;
    assert_eq!(shown["schedule"]["runs"][0]["state"], json!("done"));
    assert!(!shown.to_string().contains("lima"), "{shown}");
    let doctor = grusmi(home.path(), &["doctor"]).await;
    assert_eq!(schedule_checks(&doctor)[0]["status"], json!("ok"));

    grusmi(home.path(), &["program", "remove", "rain"]).await;
    let doctor = grusmi(home.path(), &["doctor"]).await;
    let checks = schedule_checks(&doctor);
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["status"], json!("warn"));
    assert_eq!(checks[0]["name"], json!("schedule rain"));
    service.stop().await.unwrap();
}
