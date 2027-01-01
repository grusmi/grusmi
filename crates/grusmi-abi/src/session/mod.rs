mod account;
mod address;
mod client;
mod form;
mod talk;
mod view;

pub use account::{Account, SignedIn};
pub use address::SecureAddress;
pub use client::{
    CALLBACK_PATH, PUBLIC_CLIENT, REDIRECT_PORTS, client_document, is_a_document, redirect_to,
};
pub use form::{decoded, encoded};
pub use talk::{
    ASK_OP, Ask, AskTask, Asked, BrowserAnswer, CLIENT_SECRET, CODE, Grant, KeyAnswer, KeyRequest,
    LOOK_OP, LookTask, Looked, MOST_SCOPES, REFRESH, SecretWay, Signing, TASK_SETTING, TOKEN,
    VERIFIER, authorization_url, is_a_scope, read_scopes,
};
pub use view::{
    SessionBegun, SessionEnded, SessionGranted, SessionKept, SessionLook, SessionOffer, SessionRow,
    Wanted,
};

pub const RENEWAL_SCOPE: &str = "offline_access";

pub const SESSION_HOST: &str = "session";
pub const SESSION_PORT: u16 = 1;
pub const SESSION_SETTING: &str = "session";

pub fn start_command(name: &str) -> String {
    format!("grusmi session start {name}")
}

pub fn ended(name: &str) -> String {
    format!(
        "your session {name} ended: sign in again with {}",
        start_command(name)
    )
}

pub fn never_started(name: &str) -> String {
    format!(
        "there is no session `{name}`: sign in with {} --mcp <url>",
        start_command(name)
    )
}
