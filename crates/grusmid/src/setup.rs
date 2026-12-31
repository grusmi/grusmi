use std::fs;
use std::path::{Path, PathBuf};

use grusmi_abi::control::{ConfigReport, NodeReport, Paths, SecretReport};
use grusmi_abi::{NodeManifest, shared_folders};
use grusmi_runtime::{DaemonFile, External, FILES_DRIVER, SecretStore, build_devices};

use crate::roots::check_root;

pub fn load_config(explicit: Option<&Path>, fallback: &Path) -> Result<DaemonFile, String> {
    let path = match explicit {
        Some(path) => path,
        None if fallback.exists() => fallback,
        None => return DaemonFile::parse(""),
    };
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    DaemonFile::parse(&text).map_err(|error| format!("{}: {error}", path.display()))
}

pub(crate) fn secret_store(file: &DaemonFile) -> SecretStore {
    let credentials = std::env::var_os("CREDENTIALS_DIRECTORY")
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute());
    SecretStore::from_files(file.secrets.clone(), credentials)
}

fn check_folder(node: &NodeManifest) -> Result<(), String> {
    if node.driver != FILES_DRIVER {
        return Ok(());
    }
    build_devices(std::slice::from_ref(node), &External::default()).map(drop)
}

pub fn config_report(file: &DaemonFile) -> ConfigReport {
    let secrets = secret_store(file);
    let nodes = file
        .nodes
        .iter()
        .map(|node| NodeReport {
            name: node.name.clone(),
            driver: node.driver.clone(),
            problem: check_root(node, false)
                .and_then(|()| check_folder(node))
                .err(),
            isolation: node.isolation,
        })
        .collect();
    ConfigReport {
        nodes,
        secrets: file
            .secrets
            .iter()
            .map(|(name, secret)| SecretReport {
                name: name.clone(),
                available: secrets.reveal(name).is_ok(),
                credential: secret.from_credential.clone(),
            })
            .collect(),
        shared_folders: shared_folders(&file.nodes, &std::env::current_dir().unwrap_or_default()),
    }
}

pub fn daemon_paths(
    state_dir: Option<PathBuf>,
    socket: Option<PathBuf>,
    runtime_dir: Option<&Path>,
    defaults: Result<Paths, String>,
) -> Result<Paths, String> {
    let state_dir = match state_dir {
        Some(state_dir) => state_dir,
        None => defaults?.state_dir,
    };
    let paths = Paths::of_state(state_dir, runtime_dir);
    Ok(Paths {
        socket: socket.unwrap_or_else(|| paths.socket.clone()),
        ..paths
    })
}

pub fn with_api_socket(paths: Paths, api_socket: Option<PathBuf>) -> Paths {
    match api_socket {
        Some(api_socket) => Paths {
            api_socket,
            ..paths
        },
        None => paths,
    }
}
