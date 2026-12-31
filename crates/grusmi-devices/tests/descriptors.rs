use std::fs::{self, File};

use grusmi_devices::compare_folders;
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use tempfile::TempDir;

const FEW: u64 = 40;

#[test]
fn comparing_deep_folders_opens_few_files_at_once() {
    let dir = TempDir::new().unwrap();
    let deep = vec!["d"; 120].join("/");
    for (side, content) in [("old", "a\n"), ("new", "b\n")] {
        for place in [deep.clone(), format!("x/.git/{deep}")] {
            let folder = dir.path().join(side).join(place);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("a.txt"), content).unwrap();
        }
    }
    let open = |side: &str| File::open(dir.path().join(side)).unwrap();
    let (old, new) = (open("old"), open("new"));
    let limit = Rlimit {
        current: Some(FEW),
        ..getrlimit(Resource::Nofile)
    };
    setrlimit(Resource::Nofile, limit).unwrap();
    let compared = compare_folders(&old, &new, 1_000);
    assert!(compared.is_ok(), "{compared:?}");
}
