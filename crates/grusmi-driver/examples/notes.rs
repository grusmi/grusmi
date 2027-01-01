use std::collections::BTreeMap;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};

use grusmi_abi::Confidentiality;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_driver::{drive_device, package_file};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::json;

const POST: &str = "notes.post";
const ERASE: &str = "notes.erase";

#[derive(Default)]
struct Notes {
    team: Mutex<String>,
}

fn op(name: &str, class: OpClass, destination: &str, phrase: &str) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        description: "Use the notes of a team".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { destination: { "type": "string" } },
            "required": [destination]
        }),
        confidentiality: Confidentiality::Public,
        exports: class == OpClass::Emit,
        effects: true,
        class,
        mode: None,
        destinations: vec![destination.to_owned()],
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

fn manifest() -> Manifest {
    Manifest {
        driver: "ana/notes".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: Vec::new(),
        ops: vec![
            op(POST, OpClass::Emit, "channel", "Post the news in {channel}"),
            op(ERASE, OpClass::Commit, "note", "Erase the note {note}"),
        ],
    }
}

impl Driver for Notes {
    fn describe(&self) -> Manifest {
        manifest()
    }

    fn configure<'a>(
        &'a self,
        settings: &'a BTreeMap<String, String>,
        _secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        Box::pin(async move {
            let team = settings.get("team").cloned().unwrap_or_default();
            *self.team.lock().unwrap_or_else(PoisonError::into_inner) = team;
            Ok(())
        })
    }
}

impl DeviceDriver for Notes {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            let team = self.team.lock().unwrap_or_else(PoisonError::into_inner);
            Ok(format!("{} for {team}", call.op))
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let ended = if std::env::args().nth(1).as_deref() == Some("--manifest") {
        package_file(&manifest(), "notes").map(|text| print!("{text}"))
    } else {
        drive_device(|_| Ok(Arc::new(Notes::default()))).await
    };
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("notes: {reason}");
            ExitCode::FAILURE
        }
    }
}
