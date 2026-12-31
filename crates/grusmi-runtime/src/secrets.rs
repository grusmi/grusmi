use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use grusmi_abi::valid_name;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_credential: Option<String>,
}

fn valid_variable(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn check_secret_files(secrets: &BTreeMap<String, SecretFile>) -> Result<(), String> {
    for (name, secret) in secrets {
        if !valid_name(name) {
            return Err(format!(
                "secret name `{name}` must use lowercase letters, digits, `_` or `-`"
            ));
        }
        match (&secret.from_env, &secret.from_file, &secret.from_credential) {
            (Some(variable), None, None) if valid_variable(variable) => {}
            (Some(variable), None, None) => {
                return Err(format!("secret `{name}`: invalid variable `{variable}`"));
            }
            (None, Some(_), None) => {}
            (None, None, Some(credential)) if valid_name(credential) => {}
            (None, None, Some(credential)) => {
                return Err(format!(
                    "secret `{name}`: invalid credential name `{credential}`"
                ));
            }
            _ => {
                return Err(format!(
                    "secret `{name}` needs exactly one of from_env, from_file or from_credential"
                ));
            }
        }
    }
    Ok(())
}

fn without_newline(text: &str) -> String {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text)
        .to_owned()
}

pub struct SecretStore {
    secrets: BTreeMap<String, SecretFile>,
    credentials: Option<PathBuf>,
}

impl SecretStore {
    pub fn from_files(
        secrets: BTreeMap<String, SecretFile>,
        credentials: Option<PathBuf>,
    ) -> SecretStore {
        SecretStore {
            secrets,
            credentials,
        }
    }

    pub fn credential_problems(&self) -> Vec<String> {
        self.secrets
            .iter()
            .filter(|(_, secret)| secret.from_credential.is_some())
            .filter_map(|(name, _)| self.reveal(name).err())
            .collect()
    }

    fn read_credential(&self, name: &str, credential: &str) -> Result<String, String> {
        let folder = self.credentials.as_ref().ok_or_else(|| {
            format!("secret `{name}` comes from a systemd credential and this process has none")
        })?;
        fs::read_to_string(folder.join(credential))
            .map(|text| without_newline(&text))
            .map_err(|_| {
                format!(
                    "secret `{name}` is not available: systemd gave no readable credential `{credential}`"
                )
            })
    }

    pub fn reveal(&self, name: &str) -> Result<String, String> {
        let missing = || format!("secret `{name}` is not available");
        let secret = self.secrets.get(name).ok_or_else(missing)?;
        let value = match (&secret.from_env, &secret.from_file, &secret.from_credential) {
            (Some(variable), _, _) => std::env::var(variable).map_err(|_| missing())?,
            (None, Some(path), _) => {
                without_newline(&fs::read_to_string(path).map_err(|_| missing())?)
            }
            (None, None, Some(credential)) => self.read_credential(name, credential)?,
            (None, None, None) => return Err(missing()),
        };
        if value.is_empty() {
            return Err(missing());
        }
        Ok(value)
    }
}
