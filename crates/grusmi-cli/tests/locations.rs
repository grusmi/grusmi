use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use grusmi_cli::{Environment, Locations, Mode, default_config, find_daemon};
use tempfile::TempDir;

fn environment() -> Environment {
    Environment {
        runtime_dir: Some(PathBuf::from("/run/user/1000")),
        home: Some(PathBuf::from("/home/ana")),
        ..Environment::default()
    }
}

#[test]
fn the_locations_follow_the_home_and_the_runtime_dir() {
    let found = Locations::resolve(&environment(), Path::new("/run/op.sock")).unwrap();
    assert_eq!(
        found,
        Locations {
            mode: Mode::User,
            config: PathBuf::from("/home/ana/.config/grusmi/daemon.toml"),
            state_dir: PathBuf::from("/home/ana/.local/share/grusmi"),
            files_dir: PathBuf::from("/home/ana/.local/share/grusmi/files"),
            socket: PathBuf::from("/run/op.sock"),
            api_socket: PathBuf::from("/run/user/1000/grusmi/grusmi-api.sock"),
            log: PathBuf::from("/home/ana/.local/share/grusmi/grusmid.log"),
            pid_file: PathBuf::from("/home/ana/.local/share/grusmi/grusmid.pid"),
        }
    );
}

#[test]
fn the_xdg_homes_win_over_the_home() {
    let environment = Environment {
        data_home: Some(PathBuf::from("/data")),
        config_home: Some(PathBuf::from("/config")),
        ..environment()
    };
    let found = Locations::resolve(&environment, Path::new("/run/op.sock")).unwrap();
    assert_eq!(found.config, PathBuf::from("/config/grusmi/daemon.toml"));
    assert_eq!(found.state_dir, PathBuf::from("/data/grusmi"));
}

#[test]
fn without_a_home_the_locations_cannot_be_found() {
    let failure =
        Locations::resolve(&Environment::default(), Path::new("/run/op.sock")).unwrap_err();
    assert!(failure.message.contains("HOME"), "{}", failure.message);
}

#[test]
fn the_daemon_next_to_grusmi_wins_over_the_path() {
    let dir = TempDir::new().unwrap();
    let (near, far) = (dir.path().join("near"), dir.path().join("far"));
    for folder in [&near, &far] {
        fs::create_dir(folder).unwrap();
        fs::write(folder.join("grusmid"), "").unwrap();
    }
    let path = std::env::join_paths([dir.path().join("none"), far.clone()]).unwrap();
    assert_eq!(
        find_daemon(Some(&near.join("grusmi")), Some(&path)),
        Some(near.join("grusmid"))
    );
    assert_eq!(
        find_daemon(Some(&dir.path().join("grusmi")), Some(&path)),
        Some(far.join("grusmid"))
    );
    assert_eq!(find_daemon(None, None), None);
}

#[test]
fn the_default_configuration_never_asks_and_survives_a_strange_path() {
    let text = default_config(Path::new("/home/a \"b\"\\c/files"));
    let table: toml::Table = text.parse().unwrap();
    assert_eq!(
        table["nodes"][1]["settings"]["root"].as_str(),
        Some("/home/a \"b\"\\c/files")
    );
    assert_eq!(
        table["nodes"][0]["max_confidentiality"].as_str(),
        Some("confidential")
    );
    assert!(!text.contains("ask"), "{text}");
}

#[test]
fn the_system_socket_leads_to_the_locations_of_the_service() {
    let system = PathBuf::from("/run/grusmi/grusmi.sock");
    let environment = Environment {
        system_socket: Some(system.clone()),
        ..environment()
    };
    let found = Locations::resolve(&environment, &system).unwrap();
    assert_eq!(found.mode, Mode::System);
    assert_eq!(found.config, PathBuf::from("/etc/grusmi/daemon.toml"));
    assert_eq!(found.state_dir, PathBuf::from("/var/lib/grusmi"));
    assert_eq!(found.files_dir, PathBuf::from("/srv/grusmi/files"));
    assert_eq!(
        found.api_socket,
        PathBuf::from("/run/grusmi/grusmi-api.sock")
    );
    let user = Locations::resolve(&environment, Path::new("/run/op.sock")).unwrap();
    assert_eq!(user.mode, Mode::User);
}

#[test]
fn another_way_to_write_the_system_socket_leads_to_the_service_too() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("run/grusmi")).unwrap();
    symlink(root.join("run"), root.join("var-run")).unwrap();
    let system = root.join("run/grusmi/grusmi.sock");
    let environment = Environment {
        system_socket: Some(system.clone()),
        ..environment()
    };
    let written = [
        root.join("var-run/grusmi/grusmi.sock"),
        PathBuf::from(format!(
            "{}//grusmi.sock",
            root.join("run/grusmi").display()
        )),
        root.join("run/./grusmi/grusmi.sock"),
    ];
    for exists in [false, true] {
        let _listener = exists.then(|| UnixListener::bind(&system).unwrap());
        for socket in &written {
            let found = Locations::resolve(&environment, socket).unwrap();
            assert_eq!(found.mode, Mode::System, "{}", socket.display());
            assert_eq!(found.socket, system);
        }
        let other = Locations::resolve(&environment, &root.join("run/other.sock")).unwrap();
        assert_eq!(other.mode, Mode::User);
    }
}
