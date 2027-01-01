use std::fs;
use std::num::NonZeroU64;

use grusmi_abi::server_box::{Folder, ServerBox};

use crate::error::Failure;

const USUAL_PLACE: &str = "/data";
const CHANGE: &str = "change";
const SHELL_MARKS: [char; 12] = ['"', '\'', '\\', '$', '`', '|', '&', ';', '<', '>', '(', ')'];

pub(crate) struct LocalServer {
    pub(crate) image: String,
    pub(crate) run: Option<String>,
    pub(crate) folders: Vec<String>,
    pub(crate) memory_mb: Option<NonZeroU64>,
}

fn words(run: &str) -> Result<Vec<String>, Failure> {
    if run.contains(SHELL_MARKS) {
        return Err(Failure::usage(
            "--run takes a program and its words, without quotes: no shell reads it",
        )
        .with_hint("write words with spaces in `run`, in the file of the node"));
    }
    Ok(run.split_whitespace().map(str::to_owned).collect())
}

fn folder(written: &str) -> Result<Folder, Failure> {
    let parts: Vec<&str> = written.split(':').collect();
    let (path, at, change) = match parts.as_slice() {
        [path] => (path, USUAL_PLACE, false),
        [path, CHANGE] => (path, USUAL_PLACE, true),
        [path, at] => (path, *at, false),
        [path, at, CHANGE] => (path, *at, true),
        _ => {
            return Err(Failure::usage(format!(
                "`{written}` is not a folder: write it as in ~/papers, ~/papers:/data or ~/papers:/data:change"
            )));
        }
    };
    let found = fs::canonicalize(path)
        .map_err(|error| Failure::usage(format!("the folder {path} cannot be used: {error}")))?;
    let path = found
        .into_os_string()
        .into_string()
        .map_err(|_| Failure::usage("the path of a folder must be valid UTF-8"))?;
    Ok(Folder {
        path,
        at: at.to_owned(),
        change,
    })
}

impl LocalServer {
    pub(crate) fn declared(&self) -> Result<ServerBox, Failure> {
        let run = words(self.run.as_deref().unwrap_or_default())?;
        let folders = self.folders.iter().map(|written| folder(written));
        let folders = folders.collect::<Result<Vec<Folder>, Failure>>()?;
        let mut server_box = ServerBox::new(self.image.clone(), run, folders);
        if let Some(memory_mb) = self.memory_mb {
            server_box.memory_mb = memory_mb;
        }
        server_box.check().map_err(Failure::usage)?;
        Ok(server_box)
    }

    pub(crate) fn flags(&self) -> Vec<String> {
        let run = self.run.iter().map(|run| ("--run", run.clone()));
        let folders = self.folders.iter();
        let folders = folders.map(|folder| ("--folder", folder.clone()));
        let memory_mb = self.memory_mb.iter();
        let memory_mb = memory_mb.map(|memory_mb| ("--memory-mb", memory_mb.to_string()));
        let image = [("--mcp-box", self.image.clone())].into_iter();
        let flags = image.chain(run).chain(folders).chain(memory_mb);
        flags
            .flat_map(|(name, value)| [name.to_owned(), value])
            .collect()
    }
}

fn folder_told(folder: &Folder) -> String {
    format!("{folder}, as {}", folder.at)
}

pub(crate) fn box_lines(server_box: &ServerBox) -> Vec<String> {
    let mut lines = vec![
        "  server:              in a box without network, one for each job".to_owned(),
        format!("    image:             {}", server_box.image),
        format!("    runs:              {}", server_box.run_told()),
        format!(
            "    memory:            {} MiB at most",
            server_box.memory_mb
        ),
    ];
    if server_box.folders.is_empty() {
        lines.push("    folders:           (none)".to_owned());
        return lines;
    }
    lines.extend(
        server_box
            .folders
            .iter()
            .map(|folder| format!("    folder:            {}", folder_told(folder))),
    );
    lines.push(
        "    note: where SELinux is on, its label lets every box of your user use these folders"
            .to_owned(),
    );
    lines
}
