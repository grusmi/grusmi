use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq)]
pub enum Leaf {
    File { executable: bool, content: Vec<u8> },
    Link(PathBuf),
    EmptyFolder,
    Other,
}

pub type Tree = BTreeMap<PathBuf, Leaf>;

pub fn leaves(root: &Path) -> Tree {
    let mut leaves = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let metadata = path.symlink_metadata().unwrap();
            let leaf = if metadata.is_symlink() {
                Leaf::Link(fs::read_link(&path).unwrap())
            } else if metadata.is_dir() {
                if fs::read_dir(&path).unwrap().next().is_some() {
                    pending.push(path);
                    continue;
                }
                Leaf::EmptyFolder
            } else if metadata.is_file() {
                Leaf::File {
                    executable: metadata.mode() & 0o100 != 0,
                    content: fs::read(&path).unwrap(),
                }
            } else {
                Leaf::Other
            };
            leaves.insert(path.strip_prefix(root).unwrap().to_path_buf(), leaf);
        }
    }
    leaves
}
