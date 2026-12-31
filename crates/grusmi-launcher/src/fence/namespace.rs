use std::env;
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use rustix::fs::{CWD, fstat};
use rustix::mount::{
    MountFlags, MountPropagationFlags, MoveMountFlags, OpenTreeFlags, UnmountFlags, mount,
    mount_change, mount_remount, move_mount, open_tree, unmount,
};
use rustix::process::{getgid, getuid, pivot_root};

use super::Opened;
use crate::{privileges, raw};

pub const TRIAL: &str = "grusmi-namespace";

fn step<E: std::fmt::Display>(what: &str) -> impl FnOnce(E) -> String {
    move |error| format!("{what}: {error}")
}

pub fn rehearse() -> Result<(), String> {
    let output = Command::new("/proc/self/exe")
        .arg0(TRIAL)
        .arg(std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .map_err(step("cannot rehearse"))?;
    if output.status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if reason.is_empty() {
        Err(format!("the rehearsal ended with {}", output.status))
    } else {
        Err(reason)
    }
}

pub fn trial() -> Result<(), String> {
    let parent = env::args()
        .nth(1)
        .and_then(|text| text.parse().ok())
        .ok_or("a rehearsal needs the process that asked for it")?;
    tie_to(parent)?;
    enter(&[], parent)
}

fn tie_to(parent: u32) -> Result<(), String> {
    privileges::die_with(parent).map_err(|failure| failure.reason)
}

fn map_identity(maps_the_group: bool) -> io::Result<()> {
    let (uid, gid) = (getuid().as_raw(), getgid().as_raw());
    raw::unshare_user_and_mounts()?;
    fs::write("/proc/self/setgroups", "deny")?;
    fs::write("/proc/self/uid_map", format!("{uid} {uid} 1"))?;
    if maps_the_group {
        fs::write("/proc/self/gid_map", format!("{gid} {gid} 1"))?;
    }
    Ok(())
}

fn clone_tree(opened: &Opened) -> Result<OwnedFd, String> {
    let named = |what: &str| format!("{what} {}", opened.path.display());
    let tree = open_tree(
        CWD,
        &opened.path,
        OpenTreeFlags::OPEN_TREE_CLONE
            | OpenTreeFlags::AT_RECURSIVE
            | OpenTreeFlags::OPEN_TREE_CLOEXEC,
    )
    .map_err(step(&named("cannot clone")))?;
    let status = fstat(&tree).map_err(step(&named("cannot inspect")))?;
    if (status.st_dev, status.st_ino) != opened.identity {
        return Err(named("another file took the place of"));
    }
    raw::make_read_only(&tree).map_err(step(&named("cannot make read-only")))?;
    Ok(tree)
}

fn attach(tree: &OwnedFd, opened: &Opened) -> Result<(), String> {
    let named = |what: &str| format!("{what} {}", opened.path.display());
    let target = opened
        .path
        .strip_prefix("/")
        .map_err(|_| named("not an absolute path:"))?;
    if !target.exists() {
        let folder = if opened.directory {
            Some(target)
        } else {
            target.parent()
        };
        folder
            .map_or(Ok(()), |folder| {
                DirBuilder::new().recursive(true).mode(0o755).create(folder)
            })
            .and_then(|()| {
                if opened.directory {
                    Ok(())
                } else {
                    File::create(target).map(drop)
                }
            })
            .map_err(step(&named("cannot make room for")))?;
    }
    move_mount(
        tree,
        "",
        CWD,
        target,
        MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH,
    )
    .map_err(step(&named("cannot attach")))
}

pub fn enter(opened: &[Opened], parent: u32) -> Result<(), String> {
    let restricted = MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC;
    let mut ordered: Vec<&Opened> = opened.iter().collect();
    ordered.sort_by(|left, right| left.path.cmp(&right.path));
    ordered.dedup_by(|inner, outer| inner.path.starts_with(&outer.path));

    let creates_folders = !ordered.is_empty();
    map_identity(creates_folders).map_err(step("cannot create"))?;
    tie_to(parent)?;
    mount_change(
        "/",
        MountPropagationFlags::PRIVATE | MountPropagationFlags::REC,
    )
    .map_err(step("cannot make the mounts private"))?;
    let trees = ordered
        .iter()
        .map(|opened| clone_tree(opened))
        .collect::<Result<Vec<_>, _>>()?;

    let root = env::current_dir().map_err(step("cannot find the new root"))?;
    mount("tmpfs", &root, "tmpfs", restricted, c"mode=0755,size=1m")
        .map_err(step("cannot mount the new root"))?;
    env::set_current_dir(&root).map_err(step("cannot enter the new root"))?;
    for (tree, opened) in trees.iter().zip(ordered) {
        attach(tree, opened)?;
    }
    pivot_root(".", ".").map_err(step("cannot change the root"))?;
    unmount(".", UnmountFlags::DETACH).map_err(step("cannot leave the old root"))?;
    env::set_current_dir("/").map_err(step("cannot enter the root"))?;
    mount_remount(
        Path::new("/"),
        MountFlags::BIND | MountFlags::RDONLY | restricted,
        c"",
    )
    .map_err(step("cannot make the root read-only"))
}
