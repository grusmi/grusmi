use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use grusmi_abi::session::{
    Ask, AskTask, Asked, CLIENT_SECRET, CODE, Grant, REFRESH, SecretWay, TOKEN, VERIFIER, encoded,
    read_scopes,
};
use grusmi_abi::with_the_misleading;
use http::HeaderValue;
use serde_json::{Map, Value};

use super::page::{Page, Pages};
use crate::wire::Trouble;

const FINAL: [&str; 6] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "token_revoked",
    "account_inactive",
    "user_removed_from_team",
];
const LONGEST_CODE: usize = 60;
const LONGEST_TOKEN: usize = 16 * 1024;
const LONGEST_ID: usize = 128;
const LONGEST_TITLE: usize = 60;
const BEARER: &str = "bearer";

type Object = Map<String, Value>;
type Pairs = Vec<(&'static str, String)>;

fn refused(code: impl Into<String>, is_final: bool) -> Asked {
    Asked::Refused {
        code: code.into(),
        is_final,
    }
}

fn credential(
    task: &AskTask,
    secrets: &BTreeMap<String, String>,
) -> Result<(Option<HeaderValue>, Pairs), String> {
    let client = || ("client_id", task.client.clone());
    let secret = secrets.get(CLIENT_SECRET);
    match (task.secret, secret) {
        (None, _) => Ok((None, vec![client()])),
        (Some(_), None) => Err("the secret of the app is missing".to_owned()),
        (Some(SecretWay::Body), Some(secret)) => {
            Ok((None, vec![client(), ("client_secret", secret.clone())]))
        }
        (Some(SecretWay::Header), Some(secret)) => {
            let encoded = |text: &str| encoded(&[("", text)]).split_off(1);
            let pair = format!("{}:{}", encoded(&task.client), encoded(secret));
            let mut header = HeaderValue::from_str(&format!("Basic {}", STANDARD.encode(pair)))
                .map_err(|_| "the secret of the app cannot travel in a header".to_owned())?;
            header.set_sensitive(true);
            Ok((Some(header), Vec::new()))
        }
    }
}

fn question(task: &AskTask, secrets: &BTreeMap<String, String>) -> Result<Pairs, String> {
    let given = |name: &str| {
        let secret = secrets.get(name).cloned();
        secret.ok_or_else(|| format!("the session has no {name}"))
    };
    let resource = ("resource", task.resource.clone());
    Ok(match &task.ask {
        Ask::Exchange { redirect } => vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", given(CODE)?),
            ("code_verifier", given(VERIFIER)?),
            ("redirect_uri", redirect.clone()),
            resource,
        ],
        Ask::Renew => vec![
            ("grant_type", "refresh_token".to_owned()),
            ("refresh_token", given(REFRESH)?),
            resource,
        ],
        Ask::Revoke { is_refresh } => {
            let kind = if *is_refresh {
                "refresh_token"
            } else {
                "access_token"
            };
            vec![
                ("token", given(TOKEN)?),
                ("token_type_hint", kind.to_owned()),
            ]
        }
    })
}

fn text<'o>(object: &'o Object, name: &str) -> Option<&'o str> {
    object.get(name).and_then(Value::as_str)
}

fn id(text: Option<&str>) -> Option<String> {
    text.filter(|text| {
        (1..=LONGEST_ID).contains(&text.len())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b'"')
    })
    .map(str::to_owned)
}

fn title(text: Option<&str>) -> Option<String> {
    let clean: String = with_the_misleading(text?)
        .filter(|(letter, is_misleading)| !is_misleading && *letter != '"')
        .map(|(letter, _)| letter)
        .take(LONGEST_TITLE)
        .collect();
    let clean = clean.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

fn subject(task: &AskTask, token: &str) -> Option<String> {
    let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    let claims: Object = serde_json::from_slice(&payload).ok()?;
    let is_for_this_client = match claims.get("aud")? {
        Value::String(only) => *only == task.client,
        Value::Array(several) => several.iter().any(|one| *one == task.client.as_str()),
        _ => false,
    };
    let is_from_the_server = text(&claims, "iss") == Some(task.issuer.as_str());
    id(text(&claims, "sub")).filter(|_| is_for_this_client && is_from_the_server)
}

fn is_usable(token: &str) -> bool {
    (1..=LONGEST_TOKEN).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_graphic())
}

fn granted(task: &AskTask, answer: &Object, known: Option<&String>) -> Asked {
    let access = text(answer, "access_token").unwrap_or_default();
    let refresh = text(answer, "refresh_token").filter(|token| !token.is_empty());
    let kind = text(answer, "token_type").unwrap_or(BEARER);
    let is_right =
        is_usable(access) && refresh.is_none_or(is_usable) && kind.eq_ignore_ascii_case(BEARER);
    if !is_right {
        return refused("a key that cannot be used", true);
    }
    let named = text(answer, "scope").filter(|scopes| !scopes.trim().is_empty());
    let Ok(scopes) = named.map(read_scopes).transpose() else {
        return refused("permissions that cannot be read", true);
    };
    let team = answer.get("team").and_then(Value::as_object);
    let of_team = |name: &str| team.and_then(|team| text(team, name));
    let workspace = id(text(answer, "workspace_id").or_else(|| of_team("id")));
    let name = text(answer, "workspace_name").or_else(|| of_team("name"));
    let user = id(text(answer, "user_id"));
    let subject = || text(answer, "id_token").and_then(|token| subject(task, token));
    let lasts = answer.get("expires_in").and_then(|lasts| {
        let number = lasts.as_u64();
        number.or_else(|| lasts.as_str()?.parse().ok())
    });
    Asked::Granted(Box::new(Grant {
        access: access.to_owned(),
        refresh: refresh
            .filter(|token| known.is_none_or(|known| known != token))
            .map(str::to_owned),
        lasts_secs: lasts,
        scopes,
        user: user.or_else(subject),
        workspace,
        title: title(name),
    }))
}

fn code_of(page: &Page, answer: &Object) -> String {
    let code = text(answer, "error").filter(|code| {
        (1..=LONGEST_CODE).contains(&code.len())
            && code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte))
    });
    code.map_or_else(|| format!("HTTP {}", page.status.as_u16()), str::to_owned)
}

fn told(task: &AskTask, page: &Page, known: Option<&String>) -> Asked {
    if let Err(reason) = &page.body
        && page.status.is_success()
    {
        return Asked::Lost {
            reason: reason.clone(),
        };
    }
    let answer = page.object().unwrap_or_default();
    let is_well = page.status.is_success() && answer.get("ok") != Some(&Value::Bool(false));
    let is_revoked = is_well && matches!(task.ask, Ask::Revoke { .. });
    if is_revoked {
        return Asked::Done;
    }
    if is_well && answer.contains_key("access_token") {
        return granted(task, &answer, known);
    }
    let code = code_of(page, &answer);
    let is_final = !page.status.is_server_error() && FINAL.contains(&code.as_str());
    refused(code, is_final)
}

pub(crate) async fn ask(
    pages: &Pages,
    task: &AskTask,
    secrets: &BTreeMap<String, String>,
) -> Result<Asked, String> {
    let (header, own) = credential(task, secrets)?;
    let mut form = question(task, secrets)?;
    form.extend(own);
    let pairs: Vec<(&str, &str)> = form
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let posted = pages
        .post_form(&task.address, encoded(&pairs), header)
        .await;
    Ok(match posted {
        Ok(page) => told(task, &page, secrets.get(REFRESH)),
        Err(Trouble::Lost(reason)) => Asked::Lost { reason },
        Err(trouble) => Asked::Unsent {
            reason: trouble.reason().to_owned(),
        },
    })
}
