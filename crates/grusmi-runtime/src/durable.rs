use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub fn write_durably(path: &Path, content: impl AsRef<[u8]>) -> Result<(), String> {
    let mut staged = path.as_os_str().to_owned();
    staged.push(".new");
    write_private(Path::new(&staged), content.as_ref())
        .and_then(|()| fs::rename(&staged, path))
        .and_then(|()| sync_folder_of(path))
        .map_err(|error| format!("cannot write `{}`: {error}", path.display()))
}

pub fn private_folder(path: &Path) -> Result<(), String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .and_then(|()| fs::set_permissions(path, fs::Permissions::from_mode(0o700)))
        .map_err(|error| format!("cannot create `{}`: {error}", path.display()))
}

fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(content)?;
    file.sync_all()
}

fn sync_folder_of(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(folder) => File::open(folder)?.sync_all(),
        None => Ok(()),
    }
}
