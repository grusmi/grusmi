use std::error::Error;
use std::fs::File;
use std::path::PathBuf;

use grusmi_abi::{FenceKind, Isolation};
use grusmi_driver::{LaunchRequest, Launcher};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [launcher, empty, driver, sha256, fence] = arguments.as_slice() else {
        return Err("usage: parent LAUNCHER EMPTY DRIVER SHA256 FENCE".into());
    };
    let only: FenceKind = serde_json::from_str(fence)?;
    let launcher = Launcher::new(PathBuf::from(launcher), PathBuf::from(empty)).with_only(only);
    let process = launcher
        .launch(LaunchRequest {
            name: "orphan".to_owned(),
            binary: File::open(driver)?,
            sha256: sha256.clone(),
            paths: Vec::new(),
            isolation: Isolation::Full,
            egress: false,
        })
        .await?;
    println!("{}", process.pid());
    std::future::pending::<()>().await;
    Ok(())
}
