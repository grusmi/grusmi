use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use grusmi_abi::control::Paths;
use grusmi_driver::{Launcher, beside};
use grusmi_egress::{Dialer, HostNetwork};
use grusmi_runtime::{DaemonFile, ROTATE_AT};
use grusmi_sched::default_registry;
use grusmid::{
    DaemonOptions, DriverPool, MachineClock, StateLock, check_socket, config_path, config_report,
    daemon_paths, empty_folder, launch_with_api, load_config, with_api_socket,
};
use tempfile::TempDir;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

const SOCKET_PATIENCE: Duration = Duration::from_secs(5);

#[derive(Parser)]
#[command(name = "grusmid", about = "Run the Grusmi daemon")]
struct Cli {
    #[arg(long, value_name = "FILE", help = "Configuration file")]
    config: Option<PathBuf>,
    #[arg(
        long,
        value_name = "DIR",
        help = "Folder of the log, jobs and programs"
    )]
    state_dir: Option<PathBuf>,
    #[arg(long, value_name = "PATH", help = "Control socket, used by grusmi")]
    socket: Option<PathBuf>,
    #[arg(long, value_name = "PATH", help = "Socket of the gRPC API")]
    api_socket: Option<PathBuf>,
    #[arg(
        long,
        value_name = "FILE",
        help = "Write the process id here once ready"
    )]
    pid_file: Option<PathBuf>,
    #[arg(long, help = "Leave the session of the terminal that started it")]
    new_session: bool,
    #[arg(
        long,
        help = "Check the configuration, print a JSON report without secret values and exit"
    )]
    check_config: bool,
    #[arg(
        long,
        help = "Check which isolation layers this host can apply, print a JSON report and exit"
    )]
    check_host: bool,
    #[arg(
        long,
        value_name = "PATH",
        help = "Check that a daemon answers at this control socket and exit"
    )]
    check_socket: Option<PathBuf>,
}

fn variable(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn launcher() -> Result<PathBuf, String> {
    env::current_exe()
        .map(|own| beside(&own))
        .map_err(|error| format!("cannot find the folder of grusmid: {error}"))
}

fn own_configuration() -> Option<PathBuf> {
    config_path(
        variable("XDG_CONFIG_HOME").as_deref(),
        variable("HOME").as_deref(),
    )
}

fn configuration(cli: &Cli) -> Result<DaemonFile, String> {
    load_config(
        cli.config.as_deref(),
        &own_configuration().unwrap_or_default(),
    )
}

fn private_places(cli: &Cli) -> Vec<PathBuf> {
    let own = own_configuration().and_then(|file| file.parent().map(PathBuf::from));
    let given = cli.config.as_ref();
    let given = given.and_then(|file| std::path::absolute(file).ok());
    own.into_iter().chain(given).collect()
}

fn check(cli: &Cli) -> Result<(), String> {
    let report = config_report(&configuration(cli)?);
    let text = serde_json::to_string(&report).map_err(|error| error.to_string())?;
    println!("{text}");
    Ok(())
}

async fn check_host() -> Result<(), String> {
    let empty = TempDir::new().map_err(|error| format!("cannot create a folder: {error}"))?;
    let report = Launcher::new(launcher()?, empty.path().to_path_buf())
        .probe()
        .await;
    let text = serde_json::to_string(&report).map_err(|error| error.to_string())?;
    println!("{text}");
    Ok(())
}

struct PidFile(Option<PathBuf>);

impl PidFile {
    fn write(path: Option<PathBuf>) -> Result<PidFile, String> {
        if let Some(path) = &path {
            fs::write(path, format!("{}\n", std::process::id()))
                .map_err(|error| format!("cannot write `{}`: {error}", path.display()))?;
        }
        Ok(PidFile(path))
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        let Some(path) = &self.0 else {
            return;
        };
        let own = std::process::id().to_string();
        if fs::read_to_string(path).is_ok_and(|text| text.trim() == own) {
            let _ = fs::remove_file(path);
        }
    }
}

async fn serve(cli: Cli) -> Result<(), String> {
    let mut terminate = signal(SignalKind::terminate())
        .map_err(|error| format!("cannot watch SIGTERM: {error}"))?;
    let file = configuration(&cli)?;
    let private = private_places(&cli);
    let paths = with_api_socket(
        daemon_paths(
            cli.state_dir,
            cli.socket,
            variable("XDG_RUNTIME_DIR").as_deref(),
            Paths::from_env(),
        )?,
        cli.api_socket,
    );
    let _lock = StateLock::acquire(&paths.state_dir)?;
    let launcher = launcher()?;
    let pool = DriverPool::new(
        Launcher::new(launcher.clone(), empty_folder(&paths.state_dir)),
        Dialer::new(Arc::new(HostNetwork)),
    );
    let options = DaemonOptions {
        state_dir: paths.state_dir.clone(),
        private,
        launcher,
        file,
        probe_interval: Duration::from_secs(10),
        registry: Arc::new(default_registry()),
        rotate_at: ROTATE_AT,
        compiler: grusmi_lang::compile,
        clock: Arc::new(MachineClock),
    };
    let mut service = launch_with_api(options, &paths.socket, &paths.api_socket, pool).await?;
    let _pid_file = PidFile::write(cli.pid_file)?;
    info!(
        socket = %paths.socket.display(),
        api_socket = %paths.api_socket.display(),
        state = %paths.state_dir.display(),
        "grusmid is ready"
    );
    tokio::select! {
        finished = &mut service.daemon => {
            return finished.map_err(|error| format!("the daemon task failed: {error}"))?;
        }
        _ = terminate.recv() => warn!("SIGTERM received, stopping"),
        _ = tokio::signal::ctrl_c() => warn!("interrupted, stopping"),
    }
    service.stop().await
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_ansi(io::stderr().is_terminal())
        .with_writer(io::stderr)
        .init();
    let cli = Cli::parse();
    if cli.new_session
        && let Err(error) = rustix::process::setsid()
    {
        warn!("cannot leave the session of the terminal: {error}");
    }
    if cli.check_config {
        return match check(&cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("{message}");
                ExitCode::from(2)
            }
        };
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot start the async runtime: {error}");
            return ExitCode::from(2);
        }
    };
    let result = if let Some(socket) = &cli.check_socket {
        runtime.block_on(check_socket(socket, SOCKET_PATIENCE))
    } else if cli.check_host {
        runtime.block_on(check_host())
    } else {
        runtime.block_on(serve(cli))
    };
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            error!("{message}");
            ExitCode::from(2)
        }
    }
}
