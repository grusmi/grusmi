use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use grusmi_abi::exe::valid_file_prefix;
use serde_json::json;

use crate::context::Environment;
use crate::error::Failure;
use crate::output::{print_text, print_value};
use crate::program::current_uid;
use crate::system::{current_user, empty_folder, fill, shell_word, write_files};

const SHARE: &str = include_str!("share/share.sh");
const UNSHARE: &str = include_str!("share/unshare.sh");
const DROP_INS: &str = "/etc/systemd/system/grusmid.service.d";
const TAKEN_NAMES: [&str; 3] = ["files", "fs", "openai"];
const PRIVATE_NAMES: [&str; 3] = [".ssh", ".gnupg", ".git"];
const NEW_FILES: &str = "a new file in it, yours too, can be read only by you and grusmi, unless the folder already says who gets its new files";
const NO_LINKS: &str = "the service looks for the folder each time it starts: if the folder or one above it became a link, its node is refused";
const LOOK_LIMIT: usize = 50_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharePlan {
    pub folder: String,
    pub owner: String,
    pub node: String,
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareFile {
    pub path: String,
    pub mode: u32,
    pub text: String,
}

fn script(template: &str, plan: &SharePlan) -> String {
    let rights = if plan.read_only { "rX" } else { "rwX" };
    fill(
        template,
        &[
            ("@FOLDER@", &plan.folder),
            ("@OWNER@", &plan.owner),
            ("@RIGHTS@", rights),
        ],
    )
}

fn drop_in(plan: &SharePlan) -> String {
    let folder = &plan.folder;
    if plan.read_only {
        format!("[Service]\nBindReadOnlyPaths=-{folder}\n")
    } else {
        format!("[Service]\nBindPaths=-{folder}\nReadWritePaths=-{folder}\n")
    }
}

fn manifest(plan: &SharePlan) -> String {
    format!(
        "name = \"{}\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n\n[settings]\nroot = \"{}\"\n",
        plan.node, plan.folder
    )
}

pub fn share_files(plan: &SharePlan) -> Vec<ShareFile> {
    let file = |path: String, mode, text| ShareFile { path, mode, text };
    vec![
        file("share.sh".to_owned(), 0o755, script(SHARE, plan)),
        file("unshare.sh".to_owned(), 0o755, script(UNSHARE, plan)),
        file(format!("folder-{}.conf", plan.node), 0o644, drop_in(plan)),
        file(format!("{}.toml", plan.node), 0o644, manifest(plan)),
    ]
}

fn is_literal(character: char) -> bool {
    character.is_alphanumeric() || "/._-+,@=~".contains(character)
}

fn shareable(
    folder: &Path,
    environment: &Environment,
    uid: u32,
) -> Result<(PathBuf, String), Failure> {
    let refuse = |reason: String| Failure::usage(format!("`{}` {reason}", folder.display()));
    let absolute = std::path::absolute(folder)
        .map_err(|error| refuse(format!("cannot be resolved: {error}")))?;
    let real = absolute
        .canonicalize()
        .map_err(|error| refuse(format!("cannot be opened: {error}")))?;
    let given: PathBuf = absolute.components().collect();
    if given != real {
        return Err(refuse("goes through a symbolic link or `..`".to_owned())
            .with_hint(format!("name the folder itself: {}", real.display())));
    }
    let metadata =
        fs::metadata(&real).map_err(|error| refuse(format!("cannot be opened: {error}")))?;
    if !metadata.is_dir() {
        return Err(refuse("is not a folder".to_owned()));
    }
    let home = environment
        .home
        .as_ref()
        .and_then(|home| home.canonicalize().ok());
    let is_whole = real == Path::new("/")
        || home.is_some_and(|home| home.starts_with(&real))
        || real.parent() == Some(Path::new("/home"));
    if is_whole {
        return Err(refuse(
            "is a whole home or more: a program could reach keys and sessions".to_owned(),
        )
        .with_hint("share a folder inside it"));
    }
    if metadata.uid() != uid {
        return Err(refuse(format!(
            "belongs to uid {}, and only its owner can share it",
            metadata.uid()
        )));
    }
    let literal = real
        .to_str()
        .filter(|path| path.chars().all(is_literal))
        .map(str::to_owned)
        .ok_or_else(|| {
            refuse("has characters that systemd or a shell would read in another way".to_owned())
                .with_hint("use only letters, digits and / . _ - + , @ = ~")
        })?;
    Ok((real, literal))
}

fn private_folders(folder: &Path) -> Vec<PathBuf> {
    let is_private = |path: &Path| {
        PRIVATE_NAMES
            .iter()
            .any(|name| path.file_name().is_some_and(|found| found == *name))
    };
    let mut found = Vec::new();
    let mut waiting = vec![folder.to_path_buf()];
    let mut seen = 0;
    while let Some(current) = waiting.pop() {
        if is_private(&current) {
            found.push(current);
            continue;
        }
        for entry in fs::read_dir(&current).into_iter().flatten().flatten() {
            seen += 1;
            if seen > LOOK_LIMIT {
                return found;
            }
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) || is_private(&path) {
                waiting.push(path);
            }
        }
    }
    found.sort();
    found
}

fn cost(read_only: bool) -> Vec<&'static str> {
    if read_only {
        return vec![
            "the user grusmi can read the whole folder while it is shared; what limits each program is its scopes",
            NEW_FILES,
            NO_LINKS,
            "adding a folder restarts the service",
        ];
    }
    vec![
        "the user grusmi can read and write the whole folder while it is shared; what limits each program is its scopes",
        "a file a program writes belongs to grusmi: you can read, edit and delete it, but not change its permissions, and it counts in the quota of grusmi",
        NEW_FILES,
        NO_LINKS,
        "adding a folder restarts the service",
    ]
}

pub(crate) struct ShareRequest {
    pub folder: PathBuf,
    pub node: String,
    pub out: PathBuf,
    pub read_only: bool,
    pub socket: Option<PathBuf>,
}

pub(crate) fn run(
    request: ShareRequest,
    environment: &Environment,
    json: bool,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let uid = current_uid()?;
    if uid == 0 {
        return Err(Failure::usage(
            "run it as the owner of the folder, not as root",
        ));
    }
    if !valid_file_prefix(&request.node) || TAKEN_NAMES.contains(&request.node.as_str()) {
        return Err(Failure::usage(format!(
            "the node name {:?} must be a lowercase letter followed by lowercase letters, digits or `_`, not start with sys_ and not be files, fs, http or openai",
            request.node
        )));
    }
    let (folder, literal) = shareable(&request.folder, environment, uid)?;
    let target = empty_folder(&request.out)?;
    let lands_in = target.ancestors().find_map(|at| at.canonicalize().ok());
    if lands_in.is_some_and(|at| at.starts_with(&folder)) {
        return Err(Failure::usage(format!(
            "`{}` is inside the shared folder, so programs could change the scripts you will run",
            target.display()
        ))
        .with_hint("name a folder outside it with --out <dir>"));
    }
    let plan = SharePlan {
        folder: literal,
        owner: current_user()?,
        node: request.node,
        read_only: request.read_only,
    };
    let files = share_files(&plan);
    write_files(
        &target,
        files
            .iter()
            .map(|file| (file.path.as_str(), file.mode, file.text.as_str())),
    )?;
    let written = |name: &str| shell_word(&target.join(name));
    let (conf, node) = (
        format!("folder-{}.conf", plan.node),
        format!("{}.toml", plan.node),
    );
    let grusmi = match &request.socket {
        Some(socket) => format!("grusmi --socket {}", shell_word(socket)),
        None => "grusmi".to_owned(),
    };
    let steps = [
        format!("sh {}", written("share.sh")),
        format!(
            "sudo install -D -m 0644 {} {DROP_INS}/{conf} && sudo systemctl daemon-reload && sudo systemctl restart grusmid",
            written(&conf)
        ),
        format!("{grusmi} node add {}", written(&node)),
    ];
    let undo = [
        format!("{grusmi} node remove {}", plan.node),
        format!(
            "sudo rm {DROP_INS}/{conf} && sudo systemctl daemon-reload && sudo systemctl restart grusmid"
        ),
        format!("sh {}", written("unshare.sh")),
    ];
    let warnings: Vec<String> = private_folders(&folder)
        .iter()
        .map(|path| format!("it has {}, which programs could read", path.display()))
        .collect();
    let cost = cost(plan.read_only);
    if json {
        let names: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        print_value(
            out,
            json!({
                "dir": target,
                "files": names,
                "cost": cost,
                "warnings": warnings,
                "steps": steps,
                "undo": undo,
            }),
        )?;
        return Ok(0);
    }
    let mut lines = vec![format!("nothing was shared yet; to share {}:", plan.folder)];
    lines.extend(cost.iter().map(|cost| format!("  - {cost}")));
    lines.extend(warnings.iter().map(|warning| format!("warning: {warning}")));
    lines.push(format!("next: review {}, then run:", shell_word(&target)));
    lines.extend(numbered(&steps));
    lines.push("to undo it:".to_owned());
    lines.extend(numbered(&undo));
    print_text(out, &lines.join("\n"))?;
    Ok(0)
}

fn numbered(commands: &[String]) -> impl Iterator<Item = String> + '_ {
    commands
        .iter()
        .enumerate()
        .map(|(index, command)| format!("  {}. {command}", index + 1))
}
