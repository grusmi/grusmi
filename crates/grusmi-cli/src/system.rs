use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use grusmi_abi::control::{SYSTEM_API_SOCKET, SYSTEM_SOCKET};
use grusmi_abi::misleads_a_terminal;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::daemon::{default_config, failed, no_program};
use crate::error::Failure;
use crate::output::{print_text, print_value};
use crate::program::current_uid;

const LAUNCHER: &str = "grusmi-launcher";
const ELF_64_LITTLE_ENDIAN: &[u8] = b"\x7fELF\x02\x01";
const INTERPRETER_SEGMENT: usize = 3;
const PASSWD: &str = "/etc/passwd";
const ROOT: &str = "root";
const NOT_PEOPLE: [&str; 2] = ["grusmi", "nobody"];
pub(crate) const SYSTEM_FILES_DIR: &str = "/srv/grusmi/files";
pub(crate) const OPERATORS_GROUP: &str = "grusmi-operators";

const INSTALL: &str = include_str!("system/install.sh");
const UNINSTALL: &str = include_str!("system/uninstall.sh");
const UNIT: &str = include_str!("system/grusmid.service");
const TMPFILES: &str = "\
d /etc/grusmi 0755 root root
d /etc/grusmi/credentials 0700 root root
d /srv/grusmi 0755 root root
d /srv/grusmi/files 2770 grusmi grusmi-operators
a+ /srv/grusmi/files - - - - default:group:grusmi-operators:rwx,default:mask::rwx
";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binary {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemPlan {
    pub operators: Vec<String>,
    pub credentials: Vec<String>,
    pub daemon: Binary,
    pub launcher: Binary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemFile {
    pub path: &'static str,
    pub mode: u32,
    pub what: &'static str,
    pub text: String,
}

pub(crate) fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

pub(crate) fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut filled = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('@') {
        let (before, marked) = rest.split_at(at);
        filled.push_str(before);
        let known = values
            .iter()
            .find_map(|(mark, value)| Some((*value, marked.strip_prefix(mark)?)));
        let (value, after) = known.unwrap_or_else(|| marked.split_at(1));
        filled.push_str(value);
        rest = after;
    }
    filled.push_str(rest);
    filled
}

fn pin(text: &str) -> String {
    hexadecimal(Sha256::digest(text))
}

fn hexadecimal(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

struct Copied {
    unit: String,
    configuration: String,
    sysusers: String,
}

fn install_script(plan: &SystemPlan, copied: &Copied) -> String {
    let path = |binary: &Binary| quoted(&binary.path.to_string_lossy());
    fill(
        INSTALL,
        &[
            ("@DAEMON@", &path(&plan.daemon)),
            ("@DAEMON_SHA256@", &plan.daemon.sha256),
            ("@LAUNCHER@", &path(&plan.launcher)),
            ("@LAUNCHER_SHA256@", &plan.launcher.sha256),
            ("@OPERATORS@", &plan.operators.join(" ")),
            ("@CREDENTIALS@", &plan.credentials.join(" ")),
            ("@UNIT_SHA256@", &pin(&copied.unit)),
            ("@CONFIGURATION_SHA256@", &pin(&copied.configuration)),
            ("@SYSUSERS_SHA256@", &pin(&copied.sysusers)),
            ("@TMPFILES_SHA256@", &pin(TMPFILES)),
            ("@SOCKET@", SYSTEM_SOCKET),
            ("@API_SOCKET@", SYSTEM_API_SOCKET),
        ],
    )
}

fn sysusers(operators: &[String]) -> String {
    let mut text = format!(
        "u grusmi - \"Grusmi\" /var/lib/grusmi\ng {OPERATORS_GROUP} -\nm grusmi {OPERATORS_GROUP}\n"
    );
    for operator in operators {
        text.push_str(&format!("m {operator} {OPERATORS_GROUP}\n"));
    }
    text
}

fn unit(credentials: &[String]) -> String {
    let loaded: String = credentials
        .iter()
        .map(|name| format!("LoadCredentialEncrypted={name}:/etc/grusmi/credentials/{name}.cred\n"))
        .collect();
    fill(
        UNIT,
        &[
            ("@CREDENTIALS@", &loaded),
            ("@SOCKET@", SYSTEM_SOCKET),
            ("@API_SOCKET@", SYSTEM_API_SOCKET),
        ],
    )
}

fn configuration(credentials: &[String]) -> String {
    let secrets: String = credentials
        .iter()
        .map(|name| format!("[secrets.{name}]\nfrom_credential = \"{name}\"\n\n"))
        .collect();
    format!(
        "[operators]\ngroup = \"{OPERATORS_GROUP}\"\n\n{secrets}{}",
        default_config(Path::new(SYSTEM_FILES_DIR))
    )
}

pub fn system_files(plan: &SystemPlan) -> Vec<SystemFile> {
    let file = |path, mode, what, text| SystemFile {
        path,
        mode,
        what,
        text,
    };
    let copied = Copied {
        unit: unit(&plan.credentials),
        configuration: configuration(&plan.credentials),
        sysusers: sysusers(&plan.operators),
    };
    vec![
        file(
            "install.sh",
            0o755,
            "checks everything, then installs the binaries and the files below and starts the service",
            install_script(plan, &copied),
        ),
        file(
            "uninstall.sh",
            0o755,
            "undoes it; with --purge it also deletes the state, the files and the users",
            UNINSTALL.to_owned(),
        ),
        file(
            "grusmid.service",
            0o644,
            "the service, which runs as the user grusmi and sees no home folder",
            copied.unit,
        ),
        file(
            "daemon.toml",
            0o644,
            "the configuration: the operators, an Ollama node and a file node; an existing one is kept",
            copied.configuration,
        ),
        file(
            "sysusers.d/grusmi.conf",
            0o644,
            "the user grusmi and the group of operators, with its members",
            copied.sysusers,
        ),
        file(
            "tmpfiles.d/grusmi.conf",
            0o644,
            "the folders of the configuration, the credentials and the files",
            TMPFILES.to_owned(),
        ),
    ]
}

pub fn user_name(passwd: &str, uid: u32) -> Option<&str> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1)?.parse() == Ok(uid)).then_some(name)
    })
}

pub(crate) fn current_user() -> Result<String, Failure> {
    let uid = current_uid()?;
    fs::read_to_string(PASSWD)
        .ok()
        .and_then(|passwd| user_name(&passwd, uid).map(str::to_owned))
        .ok_or_else(|| Failure::usage(format!("{PASSWD} has no name for uid {uid}")))
}

fn is_plain(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && characters
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

fn plain_names(kind: &str, names: Vec<String>) -> Result<Vec<String>, Failure> {
    let mut kept: Vec<String> = Vec::new();
    for name in names {
        if !is_plain(&name) {
            return Err(Failure::usage(format!(
                "the {kind} {name:?} must start with a lowercase letter or `_` and have only lowercase letters, digits, `_` and `-`"
            )));
        }
        if !kept.contains(&name) {
            kept.push(name);
        }
    }
    Ok(kept)
}

fn operators(given: Vec<String>) -> Result<Vec<String>, Failure> {
    let given = if given.is_empty() {
        vec![current_user()?]
    } else {
        given
    };
    if given.iter().any(|name| name == ROOT) {
        return Err(Failure::usage("root is always an operator")
            .with_hint("name the person who will use grusmi with --operator <user>"));
    }
    if let Some(name) = given
        .iter()
        .find(|name| NOT_PEOPLE.contains(&name.as_str()))
    {
        return Err(Failure::usage(format!(
            "{name} cannot be an operator: it is not the user of a person"
        ))
        .with_hint("name the person who will use grusmi with --operator <user>"));
    }
    plain_names("operator", given)
}

fn sha256(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(hexadecimal(digest.finalize()))
}

fn binary(path: &Path) -> Result<Binary, Failure> {
    let path = path
        .canonicalize()
        .map_err(|error| Failure::usage(format!("cannot open `{}`: {error}", path.display())))?;
    let printable = path
        .to_str()
        .is_some_and(|path| !path.chars().any(misleads_a_terminal));
    if !printable {
        return Err(Failure::usage(format!(
            "the path {path:?} cannot be written in a script"
        )));
    }
    let sha256 = sha256(&path).map_err(|error| failed("read", &path, &error))?;
    Ok(Binary { path, sha256 })
}

fn number(bytes: &[u8], at: usize, size: usize) -> Option<usize> {
    let field = bytes.get(at..at.checked_add(size)?)?;
    let value = field
        .iter()
        .rev()
        .fold(0_u64, |value, byte| value << 8 | u64::from(*byte));
    usize::try_from(value).ok()
}

fn is_dynamic(bytes: &[u8]) -> bool {
    let segments = || {
        let (table, size, count) = (
            number(bytes, 32, 8)?,
            number(bytes, 54, 2)?,
            number(bytes, 56, 2)?,
        );
        let mut kinds =
            (0..count).map_while(|index| number(bytes, table.checked_add(index * size)?, 4));
        Some(kinds.any(|kind| kind == INTERPRETER_SEGMENT))
    };
    bytes.starts_with(ELF_64_LITTLE_ENDIAN) && segments().unwrap_or(false)
}

fn binaries(daemon: Option<&Path>) -> Result<(Binary, Binary), Failure> {
    let daemon = binary(daemon.ok_or_else(no_program)?)?;
    let with_hint = |failure: Failure| {
        failure.with_hint(format!(
            "install it next to grusmid with: cargo install --path crates/grusmi-launcher --target {}-unknown-linux-musl",
            std::env::consts::ARCH
        ))
    };
    let launcher = binary(&daemon.path.with_file_name(LAUNCHER)).map_err(with_hint)?;
    let bytes = fs::read(&launcher.path).map_err(|error| failed("read", &launcher.path, &error))?;
    if is_dynamic(&bytes) {
        return Err(with_hint(Failure::usage(format!(
            "`{}` is not a static binary, so it cannot start drivers",
            launcher.path.display()
        ))));
    }
    Ok((daemon, launcher))
}

pub(crate) fn empty_folder(path: &Path) -> Result<PathBuf, Failure> {
    let path = std::path::absolute(path).map_err(|error| failed("resolve", path, &error))?;
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(failed("read", &path, &error)),
        Ok(metadata) => {
            let empty = metadata.is_dir()
                && fs::read_dir(&path).is_ok_and(|mut entries| entries.next().is_none());
            if !empty {
                return Err(
                    Failure::usage(format!("`{}` is not an empty folder", path.display()))
                        .with_hint("name a folder that does not exist yet with --out <dir>"),
                );
            }
        }
    }
    Ok(path)
}

pub(crate) fn write_files<'a>(
    folder: &Path,
    files: impl IntoIterator<Item = (&'a str, u32, &'a str)>,
) -> Result<(), Failure> {
    let create = |path: &Path| {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .and_then(|()| fs::set_permissions(path, fs::Permissions::from_mode(0o700)))
            .map_err(|error| failed("create", path, &error))
    };
    create(folder)?;
    for (name, mode, text) in files {
        let path = folder.join(name);
        if let Some(parent) = path.parent().filter(|parent| *parent != folder) {
            create(parent)?;
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut file| {
                file.set_permissions(fs::Permissions::from_mode(mode))?;
                file.write_all(text.as_bytes())
            })
            .map_err(|error| failed("write", &path, &error))?;
    }
    Ok(())
}

pub(crate) struct SystemRequest {
    pub folder: PathBuf,
    pub operators: Vec<String>,
    pub credentials: Vec<String>,
}

pub(crate) fn run(
    request: SystemRequest,
    daemon: Option<&Path>,
    json: bool,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let folder = empty_folder(&request.folder)?;
    let operators = operators(request.operators)?;
    let credentials = plain_names("credential", request.credentials)?;
    let (daemon, launcher) = binaries(daemon)?;
    let files = system_files(&SystemPlan {
        operators,
        credentials,
        daemon,
        launcher,
    });
    write_files(
        &folder,
        files
            .iter()
            .map(|file| (file.path, file.mode, file.text.as_str())),
    )?;
    let shown = shell_word(&folder);
    let install = format!("sudo sh {}", shell_word(&folder.join("install.sh")));
    if json {
        let files: Vec<_> = files
            .iter()
            .map(|file| json!({ "path": file.path, "what": file.what }))
            .collect();
        print_value(
            out,
            json!({ "dir": folder, "files": files, "install": install }),
        )?;
        return Ok(0);
    }
    let mut lines: Vec<String> = files
        .iter()
        .map(|file| format!("{:<24} {}", file.path, file.what))
        .collect();
    lines.push(format!("next: review {shown}, then run: {install}"));
    print_text(out, &lines.join("\n"))?;
    Ok(0)
}

pub(crate) fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+,:@".contains(c);
    if text.chars().all(plain) {
        text.into_owned()
    } else {
        quoted(&text)
    }
}
