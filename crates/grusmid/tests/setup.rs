use std::fs;
use std::path::{Path, PathBuf};

use grusmi_abi::control::Paths;
use grusmi_runtime::{DAEMON_MULTIPROGRAMMING, DaemonFile};
use grusmid::{config_path, daemon_paths, load_config, with_api_socket};
use tempfile::TempDir;

#[test]
fn without_a_config_file_the_daemon_uses_its_defaults() {
    let dir = TempDir::new().unwrap();
    let file = load_config(None, &dir.path().join("daemon.toml")).unwrap();
    assert_eq!(file, DaemonFile::parse("").unwrap());
    assert_eq!(file.kernel.multiprogramming, DAEMON_MULTIPROGRAMMING);
}

#[test]
fn an_explicit_config_must_exist_and_parse() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing.toml");
    assert!(load_config(Some(&missing), &missing).is_err());
    let broken = dir.path().join("broken.toml");
    fs::write(&broken, "[kernel]\nmultiprogramming = 0\n").unwrap();
    let error = load_config(None, &broken).unwrap_err();
    assert!(error.contains("broken.toml"), "{error}");
}

#[test]
fn the_config_lives_under_the_config_home() {
    assert_eq!(
        config_path(Some(Path::new("/cfg")), Some(Path::new("/home/u"))),
        Some(PathBuf::from("/cfg/grusmi/daemon.toml"))
    );
    assert_eq!(
        config_path(None, Some(Path::new("/home/u"))),
        Some(PathBuf::from("/home/u/.config/grusmi/daemon.toml"))
    );
}

#[test]
fn flags_override_the_default_paths() {
    let defaults = Paths::resolve(Some(Path::new("/data")), None, None);
    let paths = daemon_paths(Some(PathBuf::from("/state")), None, None, defaults.clone()).unwrap();
    assert_eq!(paths.socket, PathBuf::from("/state/grusmi.sock"));
    let paths = daemon_paths(None, None, Some(Path::new("/run/user/1")), defaults.clone()).unwrap();
    assert_eq!(paths.state_dir, PathBuf::from("/data/grusmi"));
    assert_eq!(
        paths.socket,
        PathBuf::from("/run/user/1/grusmi/grusmi.sock")
    );
    let paths = daemon_paths(None, Some(PathBuf::from("/tmp/s.sock")), None, defaults).unwrap();
    assert_eq!(paths.socket, PathBuf::from("/tmp/s.sock"));
    assert!(daemon_paths(None, None, None, Err("no home".to_owned())).is_err());
}

#[test]
fn the_api_socket_follows_the_operator_socket_directory() {
    let defaults = Paths::resolve(Some(Path::new("/data")), None, None);
    let paths = daemon_paths(Some(PathBuf::from("/state")), None, None, defaults.clone()).unwrap();
    assert_eq!(paths.api_socket, PathBuf::from("/state/grusmi-api.sock"));
    let paths = daemon_paths(None, None, Some(Path::new("/run/user/1")), defaults).unwrap();
    assert_eq!(
        paths.api_socket,
        PathBuf::from("/run/user/1/grusmi/grusmi-api.sock")
    );
}

#[test]
fn the_api_socket_flag_overrides_the_default() {
    let defaults = Paths::resolve(Some(Path::new("/data")), None, None);
    let paths = daemon_paths(None, None, None, defaults).unwrap();
    let same = with_api_socket(paths.clone(), None);
    assert_eq!(same, paths);
    let moved = with_api_socket(paths, Some(PathBuf::from("/tmp/api.sock")));
    assert_eq!(moved.api_socket, PathBuf::from("/tmp/api.sock"));
}

#[test]
fn the_generated_configuration_is_accepted_by_the_daemon() {
    let binary = |path: &str| grusmi_cli::Binary {
        path: PathBuf::from(path),
        sha256: "0".repeat(64),
    };
    let files = grusmi_cli::system_files(&grusmi_cli::SystemPlan {
        operators: vec!["ana".to_owned()],
        credentials: vec!["openai".to_owned()],
        daemon: binary("/bin/grusmid"),
        launcher: binary("/bin/grusmi-launcher"),
    });
    let written = files.iter().find(|file| file.path == "daemon.toml");
    let file = DaemonFile::parse(&written.unwrap().text).unwrap();
    assert_eq!(
        file.operators.unwrap().group.as_deref(),
        Some("grusmi-operators")
    );
    assert_eq!(
        file.secrets["openai"].from_credential.as_deref(),
        Some("openai")
    );
    let nodes: Vec<&str> = file.nodes.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(nodes, ["ollama-small", "files"]);
}

#[test]
fn discovery_matches_the_daemon_paths() {
    let environment = grusmi_cli::Environment {
        socket: None,
        runtime_dir: Some(PathBuf::from("/run/user/1000")),
        data_home: None,
        home: Some(PathBuf::from("/home/ana")),
        ..grusmi_cli::Environment::default()
    };
    let defaults = Paths::resolve(
        environment.data_home.as_deref(),
        environment.runtime_dir.as_deref(),
        environment.home.as_deref(),
    );
    let daemon = daemon_paths(None, None, environment.runtime_dir.as_deref(), defaults).unwrap();
    let found = grusmi_cli::discover(None, &environment, |path| {
        if path == daemon.socket {
            grusmi_cli::Reach::Answers
        } else {
            grusmi_cli::Reach::Missing
        }
    })
    .unwrap();
    assert_eq!(found, daemon.socket);
}
