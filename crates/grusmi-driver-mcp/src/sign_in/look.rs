use grusmi_abi::session::{LookTask, Looked, RENEWAL_SCOPE, SecureAddress, Signing, read_scopes};
use http::StatusCode;
use serde_json::{Map, Value};

use super::page::Pages;
use crate::answer::quoted;
use crate::challenge::{Challenge, challenge};

const RESOURCE: &str = "/.well-known/oauth-protected-resource";
const SERVER: &str = "/.well-known/oauth-authorization-server";
const OPENID: &str = "/.well-known/openid-configuration";
const CHALLENGE_METHOD: &str = "S256";

type Object = Map<String, Value>;

enum Stop {
    Elsewhere(String),
    Problem(String),
}

impl From<String> for Stop {
    fn from(reason: String) -> Stop {
        Stop::Problem(reason)
    }
}

struct Looking<'l> {
    pages: &'l Pages,
    reach: &'l [String],
}

fn problem(reason: impl Into<String>) -> Stop {
    Stop::Problem(reason.into())
}

fn read_address(text: &str, what: &str) -> Result<SecureAddress, Stop> {
    text.parse().map_err(|reason| {
        problem(format!(
            "the server gives {what} that cannot be used, {}: {reason}",
            quoted(text)
        ))
    })
}

fn text<'o>(object: &'o Object, name: &str) -> Option<&'o str> {
    object.get(name).and_then(Value::as_str)
}

fn texts(object: &Object, name: &str) -> Vec<String> {
    let list = object.get(name).and_then(Value::as_array);
    let texts = list.into_iter().flatten().filter_map(Value::as_str);
    texts.map(str::to_owned).collect()
}

fn says(object: &Object, name: &str) -> bool {
    object.get(name) == Some(&Value::Bool(true))
}

impl Looking<'_> {
    async fn document(&self, address: &str) -> Result<Option<Object>, Stop> {
        let place = read_address(address, "an address")?.place();
        if !self.reach.contains(&place) {
            return Err(Stop::Elsewhere(place));
        }
        let page = self
            .pages
            .get(address)
            .await
            .map_err(|trouble| problem(trouble.reason()))?;
        if page.status.is_redirection() {
            return Err(problem(format!(
                "{place} sends to another address, and Grusmi does not follow it"
            )));
        }
        if page.status != StatusCode::OK {
            return Ok(None);
        }
        if let Err(reason) = &page.body {
            return Err(problem(format!("{place}: {reason}")));
        }
        Ok(page.object())
    }

    async fn first(&self, addresses: &[String]) -> Result<Option<Object>, Stop> {
        for address in addresses {
            if let Some(document) = self.document(address).await? {
                return Ok(Some(document));
            }
        }
        Ok(None)
    }

    async fn resource(
        &self,
        url: &SecureAddress,
        challenge: &Challenge,
    ) -> Result<Option<Object>, Stop> {
        if let Some(named) = &challenge.metadata {
            read_address(named, "an address for its sign-in data")?;
            return self.first(std::slice::from_ref(named)).await;
        }
        let origin = url.origin();
        let mut addresses = vec![format!("{origin}{RESOURCE}{}", url.path())];
        if !url.path().is_empty() {
            addresses.push(format!("{origin}{RESOURCE}"));
        }
        self.first(&addresses).await
    }

    async fn server(&self, issuer: &str) -> Result<Object, Stop> {
        let address = read_address(issuer, "an address to sign in")?;
        if address.has_query() {
            return Err(problem("the address to sign in has a query"));
        }
        let (origin, path) = (address.origin(), address.path());
        let mut addresses = vec![
            format!("{origin}{SERVER}{path}"),
            format!("{origin}{OPENID}{path}"),
        ];
        if !path.is_empty() {
            addresses.push(format!("{origin}{path}{OPENID}"));
        }
        let place = address.place();
        let document = self.first(&addresses).await?;
        let document =
            document.ok_or_else(|| problem(format!("{place} does not say how to sign in")))?;
        match text(&document, "issuer") {
            Some(said) if said == issuer => Ok(document),
            said => Err(problem(format!(
                "{place} gives the sign-in data of another server, {}",
                quoted(said.unwrap_or_default())
            ))),
        }
    }
}

fn endpoint(document: &Object, name: &str, what: &str) -> Result<String, Stop> {
    let address = text(document, name)
        .ok_or_else(|| problem(format!("the server does not say where to {what}")))?;
    read_address(address, &format!("an address to {what}"))?;
    Ok(address.to_owned())
}

fn scopes(text: Option<&str>) -> Result<Vec<String>, Stop> {
    Ok(read_scopes(text.unwrap_or_default())?)
}

async fn found(pages: &Pages, task: &LookTask) -> Result<Looked, Stop> {
    let looking = Looking {
        pages,
        reach: &task.reach,
    };
    let url: SecureAddress = task.url.parse().map_err(Stop::Problem)?;
    let knocked = pages
        .knock(&task.url)
        .await
        .map_err(|trouble| problem(trouble.reason()))?;
    if knocked.status.is_redirection() {
        return Err(problem(
            "the server sends to another address, and Grusmi does not follow it",
        ));
    }
    let challenge = challenge(&knocked.headers);
    let Some(resource) = looking.resource(&url, &challenge).await? else {
        return if knocked.status.is_success() {
            Ok(Looked::Unprotected)
        } else {
            Err(problem(format!(
                "the server answers HTTP {} and does not say where to sign in",
                knocked.status.as_u16()
            )))
        };
    };
    let named = text(&resource, "resource").unwrap_or_default();
    if !read_address(named, "a name for its data")?.covers(&url) {
        return Err(problem(format!(
            "its sign-in data is for another server, {}",
            quoted(named)
        )));
    }
    let issuers = texts(&resource, "authorization_servers");
    let issuer = issuers
        .first()
        .ok_or_else(|| problem("the server does not say where to sign in"))?;
    let server = looking.server(issuer).await?;
    let methods = texts(&server, "code_challenge_methods_supported");
    if !methods.iter().any(|method| method == CHALLENGE_METHOD) {
        return Err(problem(
            "the server does not say that it protects the code of a sign-in (PKCE with S256), and without it Grusmi does not go on",
        ));
    }
    let revoke = text(&server, "revocation_endpoint");
    Ok(Looked::Found(Box::new(Signing {
        issuer: issuer.clone(),
        resource: named.to_owned(),
        authorize: endpoint(&server, "authorization_endpoint", "sign in")?,
        token: endpoint(&server, "token_endpoint", "ask for keys")?,
        revoke: revoke
            .map(|_| endpoint(&server, "revocation_endpoint", "sign out"))
            .transpose()?,
        promises_issuer: says(&server, "authorization_response_iss_parameter_supported"),
        takes_documents: says(&server, "client_id_metadata_document_supported"),
        registers: text(&server, "registration_endpoint").is_some(),
        has_a_renewal_scope: texts(&server, "scopes_supported")
            .iter()
            .any(|scope| scope == RENEWAL_SCOPE),
        methods: texts(&server, "token_endpoint_auth_methods_supported"),
        asked: scopes(challenge.scope.as_deref())?,
        offered: scopes(Some(&texts(&resource, "scopes_supported").join(" ")))?,
    })))
}

pub(crate) async fn look(pages: &Pages, task: &LookTask) -> Result<Looked, String> {
    match found(pages, task).await {
        Ok(looked) => Ok(looked),
        Err(Stop::Elsewhere(address)) => Ok(Looked::Elsewhere { address }),
        Err(Stop::Problem(reason)) => Err(reason),
    }
}
