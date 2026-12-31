use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use grusmi_abi::control::{API_SOCKET_NAME, Paths, config_path};
use serde::Serialize;

use crate::context::Environment;
use crate::error::Failure;
use crate::system::SYSTEM_FILES_DIR;

pub(crate) const DAEMON: &str = "grusmid";
const LOG: &str = "grusmid.log";
const PID_FILE: &str = "grusmid.pid";

const SYSTEM_CONFIG: &str = "/etc/grusmi/daemon.toml";
const SYSTEM_STATE_DIR: &str = "/var/lib/grusmi";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    User,
    System,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locations {
    pub mode: Mode,
    pub config: PathBuf,
    pub state_dir: PathBuf,
    pub files_dir: PathBuf,
    pub socket: PathBuf,
    pub api_socket: PathBuf,
    pub log: PathBuf,
    pub pid_file: PathBuf,
}

fn absolute(path: &Path) -> Result<PathBuf, Failure> {
    std::path::absolute(path)
        .map_err(|error| Failure::usage(format!("cannot resolve `{}`: {error}", path.display())))
}

fn settled(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let real = absolute.ancestors().find_map(|folder| {
        let rest = absolute.strip_prefix(folder).ok()?;
        Some(folder.canonicalize().ok()?.join(rest))
    });
    real.unwrap_or(absolute).components().collect()
}

pub(crate) fn is_same_path(one: &Path, other: &Path) -> bool {
    one == other || settled(one) == settled(other)
}

impl Locations {
    fn system(socket: &Path) -> Locations {
        let state_dir = PathBuf::from(SYSTEM_STATE_DIR);
        Locations {
            mode: Mode::System,
            config: PathBuf::from(SYSTEM_CONFIG),
            files_dir: PathBuf::from(SYSTEM_FILES_DIR),
            socket: socket.to_path_buf(),
            api_socket: socket.with_file_name(API_SOCKET_NAME),
            log: state_dir.join(LOG),
            pid_file: state_dir.join(PID_FILE),
            state_dir,
        }
    }

    pub fn resolve(environment: &Environment, socket: &Path) -> Result<Locations, Failure> {
        if let Some(system) = &environment.system_socket
            && is_same_path(system, socket)
        {
            return Ok(Locations::system(system));
        }
        let home = environment.home.as_deref();
        let paths = Paths::resolve(
            environment.data_home.as_deref(),
            environment.runtime_dir.as_deref(),
            home,
        )
        .map_err(Failure::usage)?;
        let config = config_path(environment.config_home.as_deref(), home)
            .ok_or_else(|| Failure::usage("neither XDG_CONFIG_HOME nor HOME is set"))?;
        let state_dir = absolute(&paths.state_dir)?;
        Ok(Locations {
            mode: Mode::User,
            config: absolute(&config)?,
            files_dir: state_dir.join("files"),
            socket: absolute(socket)?,
            api_socket: absolute(&paths.api_socket)?,
            log: state_dir.join(LOG),
            pid_file: state_dir.join(PID_FILE),
            state_dir,
        })
    }
}

pub fn find_daemon(grusmi: Option<&Path>, path: Option<&OsStr>) -> Option<PathBuf> {
    let near = grusmi.and_then(Path::parent).map(Path::to_path_buf);
    near.into_iter()
        .chain(path.into_iter().flat_map(std::env::split_paths))
        .map(|dir| dir.join(DAEMON))
        .find(|candidate| candidate.is_file())
}
