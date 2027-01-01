use serde_json::{Value, json};

use super::address::SecureAddress;

pub const PUBLIC_CLIENT: &str = "https://grusmi.com/oauth/client.json";
pub const REDIRECT_PORTS: [u16; 3] = [47_631, 47_632, 47_633];
pub const CALLBACK_PATH: &str = "/callback";

pub fn redirect_to(port: u16) -> String {
    format!("http://localhost:{port}{CALLBACK_PATH}")
}

pub fn is_a_document(client: &str) -> bool {
    client
        .parse::<SecureAddress>()
        .is_ok_and(|address| !address.path().is_empty())
}

pub fn client_document() -> Value {
    json!({
        "client_id": PUBLIC_CLIENT,
        "client_name": "Grusmi",
        "client_uri": "https://grusmi.com",
        "application_type": "native",
        "redirect_uris": REDIRECT_PORTS.map(redirect_to),
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    })
}
