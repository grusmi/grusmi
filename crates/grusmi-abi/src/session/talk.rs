use serde::{Deserialize, Serialize};

use super::address::SecureAddress;
use super::form::{decoded, encoded};

pub const TASK_SETTING: &str = "session_task";
pub const LOOK_OP: &str = "session_look";
pub const ASK_OP: &str = "session_ask";

pub const CODE: &str = "code";
pub const VERIFIER: &str = "verifier";
pub const REFRESH: &str = "refresh";
pub const TOKEN: &str = "token";
pub const CLIENT_SECRET: &str = "client_secret";

pub const MOST_SCOPES: usize = 100;
const LONGEST_SCOPE: usize = 200;

pub fn is_a_scope(text: &str) -> bool {
    (1..=LONGEST_SCOPE).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !b"\"\\,".contains(&byte))
}

pub fn read_scopes(text: &str) -> Result<Vec<String>, String> {
    let scopes = text.split([' ', ',']).filter(|scope| !scope.is_empty());
    let scopes: Vec<String> = scopes.map(str::to_owned).collect();
    if scopes.len() > MOST_SCOPES || !scopes.iter().all(|scope| is_a_scope(scope)) {
        return Err("the server names permissions that cannot be read".to_owned());
    }
    Ok(scopes)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookTask {
    pub url: String,
    pub reach: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signing {
    pub issuer: String,
    pub resource: String,
    pub authorize: String,
    pub token: String,
    #[serde(default)]
    pub revoke: Option<String>,
    pub promises_issuer: bool,
    pub takes_documents: bool,
    pub registers: bool,
    #[serde(default)]
    pub has_a_renewal_scope: bool,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub asked: Vec<String>,
    #[serde(default)]
    pub offered: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Looked {
    Found(Box<Signing>),
    Elsewhere { address: String },
    Unprotected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretWay {
    Header,
    Body,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    Exchange { redirect: String },
    Renew,
    Revoke { is_refresh: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskTask {
    pub address: String,
    pub issuer: String,
    pub resource: String,
    pub client: String,
    pub secret: Option<SecretWay>,
    pub ask: Ask,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub access: String,
    #[serde(default)]
    pub refresh: Option<String>,
    #[serde(default)]
    pub lasts_secs: Option<u64>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Grant")
            .field("lasts_secs", &self.lasts_secs)
            .field("scopes", &self.scopes)
            .field("user", &self.user)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Asked {
    Granted(Box<Grant>),
    Done,
    Refused { code: String, is_final: bool },
    Unsent { reason: String },
    Lost { reason: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAnswer {
    Key(String),
    Unable(String),
}

#[derive(Clone, PartialEq, Eq)]
pub struct BrowserAnswer {
    pub state: String,
    pub code: Option<String>,
    pub issuer: Option<String>,
    pub error: Option<String>,
}

impl BrowserAnswer {
    pub fn read(text: &str) -> Option<BrowserAnswer> {
        let text = text.trim();
        let query = text.split_once('?').map_or(text, |(_, query)| query);
        let query = query.split('#').next().unwrap_or_default();
        let pairs = decoded(query);
        let only = |name: &str| {
            let mut values = pairs.iter().filter(|(known, _)| known == name);
            match (values.next(), values.next()) {
                (_, Some(_)) => None,
                (found, None) => Some(found.map(|(_, value)| value.clone())),
            }
        };
        let answer = BrowserAnswer {
            state: only("state")??,
            code: only("code")?,
            issuer: only("iss")?,
            error: only("error")?,
        };
        let says_something = answer.code.is_some() || answer.error.is_some();
        (says_something && !answer.state.is_empty()).then_some(answer)
    }

    pub fn is_from(&self, signing: &Signing) -> bool {
        match &self.issuer {
            Some(issuer) => *issuer == signing.issuer,
            None => !signing.promises_issuer,
        }
    }
}

pub fn authorization_url(
    signing: &Signing,
    client: &str,
    redirect: &str,
    state: &str,
    challenge: &str,
    scopes: &[String],
) -> String {
    let scopes = scopes.join(" ");
    let mut pairs = vec![
        ("response_type", "code"),
        ("client_id", client),
        ("redirect_uri", redirect),
        ("state", state),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("resource", signing.resource.as_str()),
    ];
    if !scopes.is_empty() {
        pairs.push(("scope", &scopes));
    }
    let has_query = signing
        .authorize
        .parse::<SecureAddress>()
        .is_ok_and(|address| address.has_query());
    let joint = if has_query { '&' } else { '?' };
    format!("{}{joint}{}", signing.authorize, encoded(&pairs))
}
