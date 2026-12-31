use std::path::{Path, PathBuf};

use grusmid::{is_same_folder, mounted_from};

const MOUNTS: &str = "\
61 1 0:34 /root / rw,relatime shared:1 - btrfs /dev/sda3 rw,subvol=/root
80 61 0:50 / /home rw,nosuid - tmpfs tmpfs rw,mode=755
81 80 0:34 /home/ana/notes /home/ana/notes rw,relatime shared:2 - btrfs /dev/sda3 rw,subvol=/home
82 80 0:34 /home/ana/dise\\303\\261o\\040dos /home/ana/dise\u{f1}o\\040dos rw - btrfs /dev/sda3 rw
83 80 0:34 /home/ana/first /home/ana/twice rw - btrfs /dev/sda3 rw
84 83 0:34 /home/ana/second /home/ana/twice rw - btrfs /dev/sda3 rw
broken
";

#[test]
fn the_source_of_a_mount_is_the_last_one_on_its_folder() {
    let from = |folder: &str| mounted_from(MOUNTS, Path::new(folder));
    assert_eq!(from("/home/ana/notes"), Some("/home/ana/notes".into()));
    assert_eq!(from("/home/ana/twice"), Some("/home/ana/second".into()));
    assert_eq!(from("/home/ana/missing"), None);
    assert_eq!(
        from("/home/ana/diseño dos"),
        Some(PathBuf::from("/home/ana/diseño dos"))
    );
}

#[test]
fn a_mounted_folder_has_to_come_from_the_folder_it_is_named_after() {
    let is_same =
        |source: &str| is_same_folder(Path::new(source), Path::new("/home/ana/box/notes"));
    for source in [
        "/home/ana/box/notes",
        "/ana/box/notes",
        "/@/home/ana/box/notes",
        "/homes/ana/box/notes",
        "/notes",
        "/",
    ] {
        assert!(is_same(source), "{source}");
    }
    for source in [
        "/home/ana/private",
        "/home/ana/other/notes",
        "/ana/other/notes",
        "/home/bea/box/notes",
        "/home/ana/box/notes/inner",
    ] {
        assert!(!is_same(source), "{source}");
    }
}
