use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use grusmi_abi::session::{Grant, SecretWay, SignedIn, Signing};
use grusmi_abi::valid_name;
use grusmi_runtime::{private_folder, write_durably};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SUFFIX: &str = ".json";
const STAGED: &str = ".new";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Token(String);

impl Token {
    pub(crate) fn text(&self) -> &str {
        &self.0
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        self.0.clone().into_bytes()
    }

    pub(crate) fn mark(&self) -> String {
        hex(self.0.as_bytes())
    }
}

impl From<String> for Token {
    fn from(text: String) -> Token {
        Token(text)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[secret]")
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn digest_of(value: &impl Serialize) -> String {
    hex(&serde_json::to_vec(value).expect("a session always serializes"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct App {
    pub(crate) id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) secret: Option<(String, SecretWay)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Terms {
    pub(crate) name: String,
    pub(crate) url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) network: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ca_file: Option<String>,
    pub(crate) app: App,
    pub(crate) scopes: Vec<String>,
    pub(crate) signing: Signing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tokens {
    pub(crate) access: Token,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refresh: Option<Token>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) expires_ms: Option<u64>,
    #[serde(default)]
    pub(crate) unanswered: u8,
}

impl Tokens {
    pub(crate) fn of(grant: &Grant, earlier: Option<&Tokens>, now_ms: u64) -> Tokens {
        let fresh = grant.refresh.clone().map(Token);
        let lasts = |seconds: u64| now_ms.saturating_add(seconds.saturating_mul(1_000));
        Tokens {
            access: Token(grant.access.clone()),
            refresh: fresh.or_else(|| earlier?.refresh.clone()),
            expires_ms: grant.lasts_secs.map(lasts),
            unanswered: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Closed {
    pub(crate) reason: String,
    pub(crate) at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Kept {
    pub(crate) terms: Terms,
    pub(crate) signed_in: SignedIn,
    pub(crate) started_ms: u64,
    pub(crate) renewed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tokens: Option<Tokens>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) closed: Option<Closed>,
}

pub(crate) fn file_of(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{SUFFIX}"))
}

pub(crate) fn save(dir: &Path, kept: &Kept) -> Result<(), String> {
    private_folder(dir)?;
    let text = serde_json::to_vec_pretty(kept).map_err(|error| error.to_string())?;
    write_durably(&file_of(dir, &kept.terms.name), text)
}

pub(crate) fn remove(dir: &Path, name: &str) -> Result<(), String> {
    let path = file_of(dir, name);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("cannot remove `{}`: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

fn read(path: &Path, name: &str) -> Result<Kept, String> {
    let shown = path.display();
    let bytes = fs::read(path).map_err(|error| format!("cannot read `{shown}`: {error}"))?;
    let kept: Kept = serde_json::from_slice(&bytes)
        .map_err(|_| format!("the session in `{shown}` cannot be read: start it again"))?;
    if kept.terms.name != name || !valid_name(name) {
        return Err(format!("the session in `{shown}` has another name"));
    }
    Ok(kept)
}

pub(crate) fn load(dir: &Path) -> Result<(Vec<Kept>, Vec<String>), String> {
    private_folder(dir)?;
    let listed =
        fs::read_dir(dir).map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?;
    let (mut found, mut problems) = (Vec::new(), Vec::new());
    for entry in listed.flatten() {
        let Ok(file) = entry.file_name().into_string() else {
            continue;
        };
        if file.ends_with(STAGED) {
            let _ = fs::remove_file(entry.path());
            continue;
        }
        let Some(name) = file.strip_suffix(SUFFIX) else {
            continue;
        };
        let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o600));
        match read(&entry.path(), name) {
            Ok(kept) => found.push(kept),
            Err(problem) => problems.push(problem),
        }
    }
    Ok((found, problems))
}
