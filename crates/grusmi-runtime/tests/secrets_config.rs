use grusmi_runtime::{DaemonFile, SecretStore};
use tempfile::TempDir;

fn daemon(dir: &TempDir) -> DaemonFile {
    let token = dir.path().join("npm-token");
    std::fs::write(&token, "fake-npm-value\n").unwrap();
    DaemonFile::parse(&format!(
        "[secrets.github]\nfrom_env = \"GRUSMI_TEST_NEVER_SET\"\n\n[secrets.npm]\nfrom_file = {:?}\n",
        token.display().to_string()
    ))
    .unwrap()
}

#[test]
fn a_secret_comes_from_one_origin() {
    for (text, word) in [
        ("[secrets.x]\n", "exactly one"),
        (
            "[secrets.x]\nfrom_env = \"A\"\nfrom_file = \"/tmp/x\"\n",
            "exactly one",
        ),
        (
            "[secrets.x]\nfrom_env = \"A\"\nfrom_credential = \"x\"\n",
            "exactly one",
        ),
        ("[secrets.\"Bad Name\"]\nfrom_env = \"A\"\n", "name"),
    ] {
        let error = DaemonFile::parse(text).unwrap_err();
        assert!(error.contains(word), "{text}: {error}");
    }
}

#[test]
fn a_file_secret_is_read_at_each_use_without_its_newline() {
    let dir = TempDir::new().unwrap();
    let store = SecretStore::from_files(daemon(&dir).secrets, None);
    assert_eq!(store.reveal("npm").unwrap(), "fake-npm-value");
    std::fs::write(dir.path().join("npm-token"), "fake-npm-rotated").unwrap();
    assert_eq!(store.reveal("npm").unwrap(), "fake-npm-rotated");
    std::fs::write(dir.path().join("npm-token"), "fake-npm-windows\r\n").unwrap();
    assert_eq!(store.reveal("npm").unwrap(), "fake-npm-windows");
    assert!(store.reveal("github").is_err());
    assert!(store.reveal("ghost").is_err());
}

fn credentials(folder: Option<&TempDir>) -> SecretStore {
    let file = DaemonFile::parse("[secrets.openai]\nfrom_credential = \"openai\"\n").unwrap();
    SecretStore::from_files(file.secrets, folder.map(|dir| dir.path().to_path_buf()))
}

#[test]
fn a_credential_is_read_from_its_directory() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("openai"), "fake-credential\n").unwrap();
    let store = credentials(Some(&dir));
    assert_eq!(store.reveal("openai").unwrap(), "fake-credential");
    assert_eq!(store.credential_problems(), Vec::<String>::new());
}

#[test]
fn a_missing_credential_names_the_secret_and_not_its_value() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("other"), "fake-credential").unwrap();
    let error = credentials(Some(&dir)).reveal("openai").unwrap_err();
    assert!(error.contains("`openai`"), "{error}");
    assert!(!error.contains("fake-credential"), "{error}");
    let store = credentials(None);
    let error = store.reveal("openai").unwrap_err();
    assert_eq!(
        error,
        "secret `openai` comes from a systemd credential and this process has none"
    );
    assert_eq!(store.credential_problems(), [error]);
}

#[test]
fn a_credential_name_cannot_be_a_path() {
    for name in ["../openai", "a/b", "", "/etc/shadow", ".", "Open AI"] {
        let error =
            DaemonFile::parse(&format!("[secrets.x]\nfrom_credential = \"{name}\"\n")).unwrap_err();
        assert!(error.contains("credential"), "{name}: {error}");
    }
}
