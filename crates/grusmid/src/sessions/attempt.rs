use std::collections::BTreeSet;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use grusmi_abi::join_with;
use grusmi_abi::network::NetworkRule;
use grusmi_abi::session::{
    Account, Grant, PUBLIC_CLIENT, RENEWAL_SCOPE, SecretWay, SecureAddress, SessionOffer, SignedIn,
    Signing, Wanted, is_a_document, is_a_scope,
};
use sha2::{Digest, Sha256};

use super::kept::{App, Terms, Token, digest_of};

pub(crate) const TIME_TO_ANSWER_MS: u64 = 10 * 60 * 1_000;
const RANDOM_BYTES: usize = 32;
const LONGEST_CLIENT: usize = 2_048;

pub(crate) struct Open {
    pub(crate) state: Token,
    pub(crate) verifier: Token,
    pub(crate) redirect: String,
}

pub(crate) struct Given {
    pub(crate) grant: Grant,
    pub(crate) signed_in: SignedIn,
    pub(crate) digest: String,
}

pub(crate) enum Stage {
    Offered,
    Open(Open),
    Given(Box<Given>),
}

pub(crate) struct Attempt {
    pub(crate) terms: Terms,
    pub(crate) digest: String,
    pub(crate) until_ms: u64,
    pub(crate) stage: Stage,
}

pub(crate) fn random() -> Result<Token, String> {
    let mut bytes = [0_u8; RANDOM_BYTES];
    let mut filled = 0;
    while filled < bytes.len() {
        let flags = rustix::rand::GetRandomFlags::empty();
        filled += rustix::rand::getrandom(&mut bytes[filled..], flags)
            .map_err(|error| format!("the machine gives no random numbers: {error}"))?;
    }
    Ok(Token::from(URL_SAFE_NO_PAD.encode(bytes)))
}

pub(crate) fn challenge_of(verifier: &Token) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.text().as_bytes()))
}

pub(crate) fn declared(network: &[String]) -> Result<Vec<NetworkRule>, String> {
    network
        .iter()
        .map(|entry| {
            entry
                .parse()
                .map_err(|reason| format!("--network {entry}: {reason}"))
        })
        .collect()
}

fn marked(rule: NetworkRule) -> NetworkRule {
    NetworkRule {
        private: true,
        ..rule
    }
}

pub(crate) fn rule_of_the_server(
    url: &SecureAddress,
    declared: &[NetworkRule],
) -> Result<NetworkRule, String> {
    if let Some(rule) = declared.iter().find(|rule| url.is_at(rule)) {
        return Ok(rule.clone());
    }
    let rule = url.rule();
    if !rule.is_of_an_own_network() {
        return Ok(rule);
    }
    let marked = marked(rule);
    if marked.to_string().ends_with("/private") {
        return Err(format!(
            "{} is a name of your own network: if it is right, add --network {marked}",
            url.host
        ));
    }
    Ok(marked)
}

pub(crate) fn rule_of_another(
    address: &SecureAddress,
    declared: &[NetworkRule],
) -> Result<NetworkRule, String> {
    if let Some(rule) = declared.iter().find(|rule| address.is_at(rule)) {
        return Ok(rule.clone());
    }
    let rule = address.rule();
    if rule.is_of_an_own_network() {
        return Err(format!(
            "the server sends to {}, an address of your own network, and you did not allow it: if it is right, add --network {}",
            address.place(),
            marked(rule)
        ));
    }
    Ok(rule)
}

fn way_of(methods: &[String]) -> Result<SecretWay, String> {
    let has = |method: &str| methods.iter().any(|known| known == method);
    if methods.is_empty() || has("client_secret_basic") {
        Ok(SecretWay::Header)
    } else if has("client_secret_post") {
        Ok(SecretWay::Body)
    } else {
        Err("the server takes the secret of an app in no way that Grusmi knows".to_owned())
    }
}

pub(crate) fn app_for(
    wanted: &Wanted,
    earlier: Option<&App>,
    signing: &Signing,
) -> Result<App, String> {
    let id = wanted
        .client
        .clone()
        .or_else(|| earlier.map(|app| app.id.clone()))
        .unwrap_or_else(|| PUBLIC_CLIENT.to_owned());
    let is_plain = id.len() <= LONGEST_CLIENT && id.bytes().all(|byte| byte.is_ascii_graphic());
    if id.is_empty() || !is_plain {
        return Err("the id of the app is not one word".to_owned());
    }
    if is_a_document(&id) && !signing.takes_documents {
        let registers = if signing.registers {
            ". It offers to register new ones by itself, and Grusmi does not do that"
        } else {
            ""
        };
        return Err(format!(
            "the server does not take an app that only has a public page{registers}: make your own app there and give its id with --client"
        ));
    }
    let same_app = earlier.filter(|app| app.id == id);
    let secret = wanted
        .client_secret
        .clone()
        .or_else(|| Some(same_app?.secret.as_ref()?.0.clone()));
    let secret = secret
        .map(|name| Ok::<_, String>((name, way_of(&signing.methods)?)))
        .transpose()?;
    Ok(App { id, secret })
}

pub(crate) fn scopes_for(
    wanted: &Wanted,
    earlier: Option<&Terms>,
    signing: &Signing,
) -> Result<Vec<String>, String> {
    let given = || wanted.scopes.iter().chain(&wanted.add_scopes);
    if let Some(odd) = given().find(|scope| !is_a_scope(scope)) {
        return Err(format!("{odd:?} is not the name of a permission"));
    }
    let base = if wanted.scopes.is_empty() {
        earlier.map_or(&signing.asked, |terms| &terms.scopes)
    } else {
        &wanted.scopes
    };
    let mut scopes: Vec<String> = Vec::new();
    for scope in base.iter().chain(&wanted.add_scopes) {
        if !scopes.contains(scope) {
            scopes.push(scope.clone());
        }
    }
    Ok(scopes)
}

fn place(address: &str) -> String {
    address
        .parse::<SecureAddress>()
        .map_or_else(|_| address.to_owned(), |address| address.place())
}

fn notes_for(terms: &Terms) -> Vec<String> {
    let mut notes = Vec::new();
    let signing = &terms.signing;
    let takes_none = signing.methods.is_empty() || signing.methods.iter().any(|way| way == "none");
    if terms.app.secret.is_none() && !takes_none {
        notes.push(
            "the server does not say that it takes an app without a secret: if it refuses it, add --client-secret <name>"
                .to_owned(),
        );
    }
    let has_it = terms.scopes.iter().any(|scope| scope == RENEWAL_SCOPE);
    if signing.has_a_renewal_scope && !has_it {
        notes.push(format!(
            "the server may only let you renew with one more permission: --add-scope {RENEWAL_SCOPE}"
        ));
    }
    notes
}

fn changes_of(terms: &Terms, earlier: &Terms) -> Vec<String> {
    let fields = [
        ("server", &terms.url, &earlier.url),
        ("issuer", &terms.signing.issuer, &earlier.signing.issuer),
        (
            "address to sign in",
            &terms.signing.authorize,
            &earlier.signing.authorize,
        ),
        (
            "address that gives the keys",
            &terms.signing.token,
            &earlier.signing.token,
        ),
        ("app", &terms.app.id, &earlier.app.id),
    ];
    let mut changes: Vec<String> = fields
        .into_iter()
        .filter(|(_, now, before)| now != before)
        .map(|(what, now, before)| format!("its {what} was {before} and is {now}"))
        .collect();
    let told = |scopes: &[String]| match scopes {
        [] => "none".to_owned(),
        scopes => join_with(scopes, "and"),
    };
    if terms.scopes != earlier.scopes {
        changes.push(format!(
            "its permissions were {} and are {}",
            told(&earlier.scopes),
            told(&terms.scopes)
        ));
    }
    changes
}

pub(crate) fn offer_of(terms: &Terms, earlier: Option<&Terms>) -> SessionOffer {
    let signing = &terms.signing;
    SessionOffer {
        name: terms.name.clone(),
        url: terms.url.clone(),
        issuer: signing.issuer.clone(),
        sign_in_at: place(&signing.authorize),
        keys_from: place(&signing.token),
        client: terms.app.id.clone(),
        client_secret: terms.app.secret.as_ref().map(|(name, _)| name.clone()),
        scopes: terms.scopes.clone(),
        offered: signing.offered.clone(),
        must_choose: terms.scopes.is_empty() && !signing.offered.is_empty(),
        notes: notes_for(terms),
        changes: earlier.map_or_else(Vec::new, |earlier| changes_of(terms, earlier)),
        digest: digest_of(terms),
    }
}

pub(crate) struct Judged {
    pub(crate) signed_in: SignedIn,
    pub(crate) missing: Vec<String>,
    pub(crate) extra: Vec<String>,
}

pub(crate) fn judge(terms: &Terms, grant: &Grant, now_ms: u64) -> Judged {
    let given = grant.scopes.clone().unwrap_or_else(|| terms.scopes.clone());
    let given: BTreeSet<String> = given.into_iter().collect();
    let asked: BTreeSet<String> = terms.scopes.iter().cloned().collect();
    let extra = if asked.is_empty() {
        Vec::new()
    } else {
        given.difference(&asked).cloned().collect()
    };
    let account = match &grant.user {
        Some(user) => Account::Named {
            user: user.clone(),
            workspace: grant.workspace.clone(),
            title: grant.title.clone(),
        },
        None => Account::Unnamed { since_ms: now_ms },
    };
    Judged {
        missing: asked.difference(&given).cloned().collect(),
        extra,
        signed_in: SignedIn {
            issuer: terms.signing.issuer.clone(),
            account,
            scopes: given,
        },
    }
}
