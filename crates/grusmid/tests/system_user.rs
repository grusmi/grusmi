mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Once;

use grusmi_testkit::{Target, static_binary};
use support::{openai, unpacked};
use tempfile::TempDir;

const IMAGE: &str = "localhost/grusmi-system-test";
const BASE_VARIABLE: &str = "GRUSMI_TEST_IMAGE";
const SYSTEMD_NEEDS: [&str; 7] = [
    "--systemd=always",
    "--cap-add",
    "SYS_ADMIN",
    "--security-opt",
    "unmask=ALL",
    "--security-opt",
    "label=disable",
];

fn sources() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/system")
}

fn podman(arguments: &[&str]) -> Output {
    Command::new("podman")
        .args(arguments)
        .output()
        .expect("podman is not installed")
}

fn succeed(arguments: &[&str]) {
    let done = podman(arguments);
    assert!(
        done.status.success(),
        "podman {arguments:?}\n{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

fn build_image() {
    static BUILT: Once = Once::new();
    BUILT.call_once(|| {
        let base = std::env::var(BASE_VARIABLE).map(|base| format!("BASE={base}"));
        let file = sources().join("Containerfile");
        let folder = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let mut arguments = vec!["build", "--tag", IMAGE, "--file", file.to_str().unwrap()];
        if let Ok(base) = &base {
            arguments.extend(["--build-arg", base]);
        }
        arguments.push(folder.path().to_str().unwrap());
        succeed(&arguments);
    });
}

fn staged() -> TempDir {
    let folder = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let daemon = Path::new(env!("CARGO_BIN_EXE_grusmid"));
    let built = daemon.parent().unwrap();
    let launcher = static_binary("grusmi-launcher", Target::Bin("grusmi-launcher"));
    let mut files = vec![
        daemon.to_path_buf(),
        built.join("grusmi"),
        built.join("examples/api"),
        launcher,
    ];
    for entry in fs::read_dir(sources()).unwrap() {
        files.push(entry.unwrap().path());
    }
    for file in files {
        let name = file.file_name().unwrap();
        fs::copy(&file, folder.path().join(name)).unwrap_or_else(|error| {
            panic!(
                "{}: {error}; run cargo build -p grusmid -p grusmi-cli --bins --examples first",
                file.display()
            )
        });
    }
    unpacked(&openai(), &folder.path().join("openai"));
    folder
}

struct Container {
    name: String,
    _staged: TempDir,
}

impl Container {
    fn start(kind: &str, options: &[&str], command: &[&str]) -> Container {
        build_image();
        let staged = staged();
        let name = format!("grusmi-{kind}-{}", std::process::id());
        let mount = format!("{}:/opt/grusmi:ro,z", staged.path().display());
        let mut arguments = vec!["run", "--detach", "--name", &name, "--network", "none"];
        arguments.extend(options);
        arguments.extend(["--volume", &mount, IMAGE]);
        arguments.extend(command);
        let container = Container {
            name: name.clone(),
            _staged: staged,
        };
        succeed(&arguments);
        container
    }

    fn run(&self, script: &str) {
        succeed(&["exec", &self.name, "bash", script]);
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        podman(&["rm", "--force", "--time", "0", &self.name]);
    }
}

#[test]
#[ignore = "needs podman"]
fn three_uids_share_one_daemon() {
    Container::start("uids", &["--init"], &["sleep", "infinity"]).run("/opt/grusmi/uids.sh");
}

#[test]
#[ignore = "needs podman"]
fn the_generated_install_works() {
    Container::start("service", &SYSTEMD_NEEDS, &["/sbin/init"]).run("/opt/grusmi/service.sh");
}

#[test]
#[ignore = "needs podman"]
fn a_shared_folder_gives_only_itself() {
    Container::start("sharing", &SYSTEMD_NEEDS, &["/sbin/init"]).run("/opt/grusmi/sharing.sh");
}

#[test]
#[ignore = "needs podman"]
fn a_refused_or_failed_install_changes_nothing() {
    Container::start("installer", &SYSTEMD_NEEDS, &["/sbin/init"]).run("/opt/grusmi/installer.sh");
}

#[test]
#[ignore = "needs podman"]
fn an_update_that_fails_goes_back_to_the_old_version() {
    Container::start("updating", &SYSTEMD_NEEDS, &["/sbin/init"]).run("/opt/grusmi/updating.sh");
}
