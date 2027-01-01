mod attempt;
mod drawer;
mod errand;
mod kept;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use grusmi_abi::inbox::InboxItem;
use grusmi_abi::network::NetworkRule;
use grusmi_abi::session::{
    ASK_OP, Ask, AskTask, Asked, BrowserAnswer, CLIENT_SECRET, CODE, Grant, LOOK_OP, LookTask,
    Looked, REDIRECT_PORTS, REFRESH, SecureAddress, SessionBegun, SessionEnded, SessionGranted,
    SessionLook, SessionRow, SignedIn, Signing, TASK_SETTING, TOKEN, VERIFIER, Wanted,
    authorization_url, ended, never_started, redirect_to, start_command,
};
use grusmi_abi::{NodeManifest, join_with, valid_name};
use grusmi_driver::Secrets;
use grusmi_runtime::SecretStore;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::OwnedMutexGuard;
use tracing::warn;

use self::attempt::{
    Attempt, Given, Open, Stage, TIME_TO_ANSWER_MS, app_for, challenge_of, declared, judge,
    offer_of, random, rule_of_another, rule_of_the_server, scopes_for,
};
pub(crate) use self::drawer::Drawer;
pub use self::errand::{Errand, Errands, Messenger, Nobody};
use self::kept::{App, Closed, Kept, Terms, Token, Tokens, digest_of, load, remove, save};
use crate::registry::{Clock, Package};

const CA_FILE: &str = "ca_file";
const MARGIN_MS: u64 = 5 * 60 * 1_000;
const JUST_RENEWED_MS: u64 = 60 * 1_000;
const HOUR_MS: u64 = 60 * 60 * 1_000;
const DAY_MS: u64 = 24 * HOUR_MS;
const BETWEEN_TRIES_MS: u64 = 30 * 1_000;
const MOST_PLACES: usize = 4;
const MOST_UNANSWERED: u8 = 2;
const NO_ANSWER: &str = "the server left two renewals without an answer";
const MCP_MISSING: &str = "the driver mcp is not ready";

struct Session {
    turn: Arc<tokio::sync::Mutex<()>>,
    kept: Mutex<Kept>,
    stumble: Mutex<Option<Stumble>>,
}

#[derive(Clone)]
struct Stumble {
    at_ms: u64,
    reason: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Trouble {
    Over,
    Now(String),
}

pub struct Sessions {
    dir: PathBuf,
    clock: Clock,
    secrets: Arc<SecretStore>,
    errands: Arc<dyn Errands>,
    package: Mutex<Result<Package, String>>,
    known: Mutex<BTreeMap<String, Arc<Session>>>,
    attempts: Mutex<BTreeMap<String, Attempt>>,
    checked: Mutex<BTreeMap<String, u64>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Session {
    fn new(kept: Kept) -> Arc<Session> {
        Arc::new(Session {
            turn: Arc::default(),
            kept: Mutex::new(kept),
            stumble: Mutex::default(),
        })
    }

    fn kept(&self) -> Kept {
        lock(&self.kept).clone()
    }
}

fn end_of(kept: &Kept, now_ms: u64) -> Option<Closed> {
    let Some(tokens) = &kept.tokens else {
        let unknown = || Closed {
            reason: "its keys are gone".to_owned(),
            at_ms: kept.renewed_ms,
        };
        return Some(kept.closed.clone().unwrap_or_else(unknown));
    };
    let expires = tokens.expires_ms.filter(|expires| *expires <= now_ms)?;
    tokens.refresh.is_none().then(|| Closed {
        reason: "its time passed, and the server gave no way to renew it".to_owned(),
        at_ms: expires,
    })
}

fn is_within(since_ms: u64, now_ms: u64, limit_ms: u64) -> bool {
    now_ms
        .checked_sub(since_ms)
        .is_some_and(|passed| passed < limit_ms)
}

fn rule_if_own(terms: &Terms, place: &SecureAddress) -> Option<NetworkRule> {
    let url: SecureAddress = terms.url.parse().ok()?;
    let rule = rule_of_the_server(&url, &[]).ok()?;
    place.is_at(&rule).then_some(rule)
}

fn read<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|_| "the driver mcp gave an odd answer".to_owned())
}

impl Sessions {
    pub(crate) fn open(
        dir: &Path,
        clock: Clock,
        secrets: &Arc<SecretStore>,
        errands: Arc<dyn Errands>,
    ) -> Result<(Arc<Sessions>, Vec<String>), String> {
        let (found, problems) = load(dir)?;
        let known = found
            .into_iter()
            .map(|kept| (kept.terms.name.clone(), Session::new(kept)));
        let sessions = Sessions {
            dir: dir.to_path_buf(),
            clock,
            secrets: Arc::clone(secrets),
            errands,
            package: Mutex::new(Err(MCP_MISSING.to_owned())),
            known: Mutex::new(known.collect()),
            attempts: Mutex::default(),
            checked: Mutex::default(),
        };
        Ok((Arc::new(sessions), problems))
    }

    pub(crate) fn use_package(&self, package: Result<Package, String>) {
        *lock(&self.package) = package;
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn session(&self, name: &str) -> Option<Arc<Session>> {
        lock(&self.known).get(name).cloned()
    }

    fn is_current(&self, name: &str, session: &Arc<Session>) -> bool {
        let known = lock(&self.known);
        known.get(name).is_some_and(|it| Arc::ptr_eq(it, session))
    }

    async fn turn_of(&self, name: &str) -> Option<(Arc<Session>, OwnedMutexGuard<()>)> {
        loop {
            let session = self.session(name)?;
            let turn = Arc::clone(&session.turn).lock_owned().await;
            if self.is_current(name, &session) {
                return Some((session, turn));
            }
        }
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        lock(&self.known).contains_key(name)
    }

    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.known).is_empty()
    }

    async fn run<T: DeserializeOwned>(
        &self,
        terms: &Terms,
        network: Vec<String>,
        (op, task): (&'static str, &impl Serialize),
        secrets: Secrets,
        before: impl FnOnce() -> Result<(), String>,
    ) -> Result<T, String> {
        let task = serde_json::to_string(task).map_err(|error| error.to_string())?;
        let mut settings = BTreeMap::from([(TASK_SETTING.to_owned(), task)]);
        let ca_file = terms.ca_file.clone();
        settings.extend(ca_file.clone().map(|path| (CA_FILE.to_owned(), path)));
        let errand = Errand {
            name: terms.name.clone(),
            package: lock(&self.package).clone()?,
            settings,
            network,
            paths: ca_file.into_iter().collect(),
            secrets,
        };
        let messenger = self.errands.prepare(errand).await?;
        before()?;
        read(&messenger.ask(op).await?)
    }

    async fn ask(
        &self,
        terms: &Terms,
        address: &str,
        ask: Ask,
        mut secrets: Secrets,
        before: impl FnOnce() -> Result<(), String>,
    ) -> Result<Asked, String> {
        let place: SecureAddress = address.parse()?;
        let rule = rule_of_another(&place, &declared(&terms.network)?)
            .or_else(|problem| rule_if_own(terms, &place).ok_or(problem))?;
        let secret = match &terms.app.secret {
            None => None,
            Some((name, way)) => {
                let secret = self.secrets.reveal(name)?;
                secrets.insert(CLIENT_SECRET.to_owned(), secret.into_bytes());
                Some(*way)
            }
        };
        let task = AskTask {
            address: address.to_owned(),
            issuer: terms.signing.issuer.clone(),
            resource: terms.signing.resource.clone(),
            client: terms.app.id.clone(),
            secret,
            ask,
        };
        let network = vec![rule.to_string()];
        self.run(terms, network, (ASK_OP, &task), secrets, before)
            .await
    }

    fn save(&self, session: &Arc<Session>, change: impl FnOnce(&mut Kept)) -> Result<(), String> {
        let known = lock(&self.known);
        let mut kept = lock(&session.kept);
        change(&mut kept);
        match known.get(&kept.terms.name) {
            Some(current) if Arc::ptr_eq(current, session) => save(&self.dir, &kept),
            _ => Ok(()),
        }
    }

    fn close(&self, session: &Arc<Session>, reason: &str) {
        let closed = Closed {
            reason: reason.to_owned(),
            at_ms: self.now(),
        };
        let saved = self.save(session, |kept| {
            kept.tokens = None;
            kept.closed = Some(closed);
        });
        let name = session.kept().terms.name;
        warn!(session = name, "the session ended: {reason}");
        if let Err(error) = saved {
            warn!(session = name, %error, "the end of the session could not be kept");
        }
    }

    async fn close_there(
        &self,
        terms: &Terms,
        token: &Token,
        is_refresh: bool,
    ) -> Result<(), String> {
        let address = terms.signing.revoke.clone().ok_or(
            "the server gives no way to close it from here: close it in the settings of your account",
        )?;
        let secrets = Secrets::from([(TOKEN.to_owned(), token.bytes())]);
        let ask = Ask::Revoke { is_refresh };
        match self.ask(terms, &address, ask, secrets, || Ok(())).await? {
            Asked::Done => Ok(()),
            Asked::Refused { code, .. } => Err(format!("the server did not close it: {code}")),
            Asked::Unsent { reason } | Asked::Lost { reason } => Err(reason),
            Asked::Granted(_) => Err("the server gave an odd answer".to_owned()),
        }
    }

    async fn give_back(&self, terms: &Terms, grant: &Grant) -> Result<(), String> {
        let refresh = grant.refresh.clone().map(Token::from);
        let access = Token::from(grant.access.clone());
        let is_refresh = refresh.is_some();
        self.close_there(terms, &refresh.unwrap_or(access), is_refresh)
            .await
    }

    async fn renewed(&self, session: &Arc<Session>) -> Result<(), Trouble> {
        let renewed = self.try_to_renew(session).await;
        let stumble = match &renewed {
            Err(Trouble::Now(reason)) => Some(Stumble {
                at_ms: self.now(),
                reason: reason.clone(),
            }),
            _ => None,
        };
        *lock(&session.stumble) = stumble;
        renewed
    }

    async fn try_to_renew(&self, session: &Arc<Session>) -> Result<(), Trouble> {
        let kept = session.kept();
        let (terms, tokens) = match &kept.tokens {
            Some(tokens) => (&kept.terms, tokens),
            None => return Err(Trouble::Over),
        };
        let Some(refresh) = &tokens.refresh else {
            self.close(session, "the server gave no way to renew it");
            return Err(Trouble::Over);
        };
        let unanswered = tokens.unanswered;
        if unanswered >= MOST_UNANSWERED {
            self.close(session, NO_ANSWER);
            return Err(Trouble::Over);
        }
        let count = |count: u8| {
            self.save(session, |kept| {
                if let Some(tokens) = &mut kept.tokens {
                    tokens.unanswered = count;
                }
            })
        };
        let secrets = Secrets::from([(REFRESH.to_owned(), refresh.bytes())]);
        let address = terms.signing.token.clone();
        let asked = self
            .ask(terms, &address, Ask::Renew, secrets, || {
                count(unanswered + 1).inspect_err(|_| {
                    if let Some(tokens) = &mut lock(&session.kept).tokens {
                        tokens.unanswered = unanswered;
                    }
                })
            })
            .await;
        let is_sent = || {
            let tokens = lock(&session.kept).tokens.clone();
            tokens.is_some_and(|tokens| tokens.unanswered > unanswered)
        };
        match asked {
            Ok(Asked::Granted(grant)) => self.take(session, &grant).await,
            Ok(Asked::Refused { code, is_final }) if is_final => {
                self.close(session, &format!("the server no longer takes it ({code})"));
                Err(Trouble::Over)
            }
            Ok(Asked::Refused { code, .. }) => {
                let _ = count(unanswered);
                Err(Trouble::Now(format!("the server answered {code}")))
            }
            Ok(Asked::Unsent { reason }) => {
                let _ = count(unanswered);
                Err(Trouble::Now(reason))
            }
            Ok(Asked::Done) => Err(Trouble::Now("the server gave an odd answer".to_owned())),
            Ok(Asked::Lost { reason }) | Err(reason) => {
                if is_sent() && unanswered + 1 >= MOST_UNANSWERED {
                    self.close(session, NO_ANSWER);
                    return Err(Trouble::Over);
                }
                Err(Trouble::Now(reason))
            }
        }
    }

    async fn take(&self, session: &Arc<Session>, grant: &Grant) -> Result<(), Trouble> {
        let kept = session.kept();
        let before = &kept.signed_in;
        let (user, workspace) = (grant.user.as_deref(), grant.workspace.as_deref());
        let is_another = before.account.is_another(user, workspace);
        let given: BTreeSet<String> = grant.scopes.iter().flatten().cloned().collect();
        let extra: Vec<String> = if before.scopes.is_empty() {
            Vec::new()
        } else {
            given.difference(&before.scopes).cloned().collect()
        };
        let problem = if is_another {
            Some("the server changed its account, and nobody signed in again".to_owned())
        } else if !extra.is_empty() {
            Some(format!(
                "the server gave it more permissions, {}, and nobody signed in again",
                join_with(&extra, "and")
            ))
        } else {
            None
        };
        if let Some(problem) = problem {
            self.close(session, &problem);
            let _ = self.give_back(&kept.terms, grant).await;
            return Err(Trouble::Over);
        }
        let now = self.now();
        let saved = self.save(session, |kept| {
            kept.tokens = Some(Tokens::of(grant, kept.tokens.as_ref(), now));
            kept.renewed_ms = now;
        });
        if let Err(error) = saved {
            warn!(session = kept.terms.name, %error, "a renewed session could not be kept");
        }
        Ok(())
    }

    fn unfit(kept: &Kept, node: &NodeManifest) -> Option<String> {
        let (name, resource) = (&kept.terms.name, &kept.terms.signing.resource);
        let url = node.settings.get("url").map_or("", |url| url.trim());
        let covers = || {
            let resource: SecureAddress = resource.parse().ok()?;
            Some(resource.covers(&url.parse().ok()?))
        };
        (covers() != Some(true))
            .then(|| format!("the session {name} is for {resource}, and not for {url}"))
    }

    fn changed(kept: &Kept, node: &NodeManifest) -> Option<String> {
        let Some(approved) = &node.signed_in else {
            return Some(never_started(&kept.terms.name));
        };
        let changes = kept.signed_in.changes_since(approved);
        (!changes.is_empty()).then(|| {
            format!(
                "{}: to go on with it, approve it with grusmi node approve {}",
                join_with(&changes, "and"),
                node.name
            )
        })
    }

    pub(crate) fn problem_of(&self, node: &NodeManifest) -> Option<String> {
        let name = node.session.as_ref()?;
        let Some(session) = self.session(name) else {
            return Some(match node.signed_in {
                Some(_) => ended(name),
                None => never_started(name),
            });
        };
        let kept = session.kept();
        Sessions::unfit(&kept, node)
            .or_else(|| end_of(&kept, self.now()).map(|_| ended(name)))
            .or_else(|| Sessions::changed(&kept, node))
    }

    pub(crate) fn check_node(&self, node: &NodeManifest) -> Result<(), String> {
        let Some(name) = &node.session else {
            return Ok(());
        };
        let session = self.session(name).ok_or_else(|| never_started(name))?;
        let kept = session.kept();
        match Sessions::unfit(&kept, node) {
            Some(problem) => Err(problem),
            None if end_of(&kept, self.now()).is_some() => Err(ended(name)),
            None => Ok(()),
        }
    }

    pub(crate) fn account_of(&self, node: &NodeManifest) -> Option<SignedIn> {
        let kept = self.session(node.session.as_ref()?)?.kept();
        Sessions::unfit(&kept, node)
            .is_none()
            .then_some(kept.signed_in)
    }

    async fn keys(&self, node: &NodeManifest, refused: Option<&str>) -> Result<Tokens, String> {
        let name = node.session.as_deref().unwrap_or_default();
        let (session, _turn) = self.turn_of(name).await.ok_or_else(|| ended(name))?;
        if let Some(problem) = self.problem_of(node) {
            return Err(problem);
        }
        let now = self.now();
        let kept = session.kept();
        let tokens = kept.tokens.ok_or_else(|| ended(name))?;
        let is_refused = refused == Some(tokens.access.mark().as_str());
        let since = now.saturating_sub(kept.renewed_ms);
        let left = tokens.expires_ms.map(|expires| expires.saturating_sub(now));
        let is_near = left.is_some_and(|left| left < MARGIN_MS.min((left + since) / 2));
        if is_refused && is_within(kept.renewed_ms, now, JUST_RENEWED_MS) {
            return Err(format!(
                "the server does not accept your session {name}, and it was just renewed"
            ));
        }
        if !is_refused && (!is_near || tokens.refresh.is_none()) {
            return Ok(tokens);
        }
        let earlier = lock(&session.stumble).clone();
        let recent = earlier.filter(|known| is_within(known.at_ms, now, BETWEEN_TRIES_MS));
        let renewed = match recent {
            Some(stumble) => Err(Trouble::Now(stumble.reason)),
            None => self.renewed(&session).await,
        };
        match renewed {
            Ok(()) => {
                let fresh = session.kept().tokens;
                fresh.ok_or_else(|| ended(name))
            }
            Err(Trouble::Over) => Err(ended(name)),
            Err(Trouble::Now(_)) if !is_refused && left != Some(0) => Ok(tokens),
            Err(Trouble::Now(reason)) => Err(format!(
                "your session {name} could not be renewed now: {reason}"
            )),
        }
    }

    pub(crate) async fn renew(self: Arc<Self>, name: String) -> Result<(), String> {
        let found = self.turn_of(&name).await;
        let (session, _turn) = found.ok_or_else(|| never_started(&name))?;
        let tokens = session.kept().tokens.ok_or_else(|| ended(&name))?;
        if tokens.refresh.is_none() {
            return Err(format!(
                "the server gave no way to renew it: when it ends, sign in again with {}",
                start_command(&name)
            ));
        }
        match self.renewed(&session).await {
            Ok(()) => Ok(()),
            Err(Trouble::Over) => {
                let reason = session.kept().closed.map(|closed| closed.reason);
                let reason = reason.map(|reason| format!(" ({reason})"));
                Err(format!("{}{}", ended(&name), reason.unwrap_or_default()))
            }
            Err(Trouble::Now(reason)) => Err(format!("it could not be renewed now: {reason}")),
        }
    }

    pub(crate) async fn end(self: Arc<Self>, name: String) -> Result<SessionEnded, String> {
        let found = self.turn_of(&name).await;
        let (session, _turn) = found.ok_or_else(|| never_started(&name))?;
        let kept = session.kept();
        let closed = match &kept.tokens {
            None => Err("it had already ended".to_owned()),
            Some(tokens) => {
                let token = tokens.refresh.as_ref().unwrap_or(&tokens.access);
                self.close_there(&kept.terms, token, tokens.refresh.is_some())
                    .await
            }
        };
        let mut known = lock(&self.known);
        remove(&self.dir, &name)?;
        known.remove(&name);
        Ok(SessionEnded {
            is_closed_there: closed.is_ok(),
            reason: closed.err(),
            nodes: Vec::new(),
        })
    }

    pub(crate) fn to_check(&self, names: &BTreeSet<String>) -> Vec<String> {
        let now = self.now();
        let mut checked = lock(&self.checked);
        let mut due = Vec::new();
        for name in names {
            let Some(kept) = self.session(name).map(|session| session.kept()) else {
                continue;
            };
            let can_renew = kept.tokens.is_some_and(|tokens| tokens.refresh.is_some());
            let is_old = now.saturating_sub(kept.renewed_ms) >= DAY_MS;
            let tried = checked.get(name).copied();
            let is_recent = tried.is_some_and(|tried| is_within(tried, now, HOUR_MS));
            if can_renew && is_old && !is_recent {
                checked.insert(name.clone(), now);
                due.push(name.clone());
            }
        }
        due
    }

    pub(crate) fn rows(&self, nodes: &[NodeManifest]) -> Vec<SessionRow> {
        let now = self.now();
        let sessions: Vec<Arc<Session>> = lock(&self.known).values().cloned().collect();
        let row = |session: Arc<Session>| {
            let kept = session.kept();
            let name = kept.terms.name.clone();
            let users = nodes
                .iter()
                .filter(|node| node.session.as_ref() == Some(&name));
            let problem = end_of(&kept, now).map(|closed| closed.reason);
            let offer = offer_of(&kept.terms, None);
            SessionRow {
                url: kept.terms.url,
                resource: kept.terms.signing.resource,
                signed_in: kept.signed_in,
                sign_in_at: offer.sign_in_at,
                keys_from: offer.keys_from,
                client: offer.client,
                client_secret: offer.client_secret,
                started_ms: kept.started_ms,
                renewed_ms: kept.renewed_ms,
                expires_ms: kept.tokens.as_ref().and_then(|tokens| tokens.expires_ms),
                renews: kept.tokens.is_some_and(|tokens| tokens.refresh.is_some()),
                problem,
                nodes: users.map(|node| node.name.clone()).collect(),
                name,
            }
        };
        sessions.into_iter().map(row).collect()
    }

    pub(crate) fn notices(&self, nodes: &[NodeManifest]) -> Vec<InboxItem> {
        let now = self.now();
        let sessions: Vec<Arc<Session>> = lock(&self.known).values().cloned().collect();
        sessions
            .into_iter()
            .filter_map(|session| {
                let kept = session.kept();
                let closed = end_of(&kept, now)?;
                let name = kept.terms.name;
                let users = nodes
                    .iter()
                    .filter(|node| node.session.as_ref() == Some(&name));
                Some(InboxItem::Session {
                    id: format!("session-{name}"),
                    reason: closed.reason,
                    nodes: users.map(|node| node.name.clone()).collect(),
                    since_ms: closed.at_ms,
                    name,
                })
            })
            .collect()
    }

    fn earlier(&self, name: &str) -> Option<Kept> {
        self.session(name).map(|session| session.kept())
    }

    pub(crate) async fn look(
        self: Arc<Self>,
        wanted: Wanted,
        accepted: Vec<String>,
    ) -> Result<SessionLook, String> {
        let name = &wanted.name;
        if !valid_name(name) {
            return Err(format!(
                "`{name}` cannot name a session: use lowercase letters, digits, - and _"
            ));
        }
        if accepted.len() > MOST_PLACES {
            return Err("the server sends to too many places".to_owned());
        }
        let earlier = self.earlier(name).map(|kept| kept.terms);
        let known = earlier.as_ref();
        let url = wanted
            .url
            .clone()
            .or_else(|| known.map(|terms| terms.url.clone()))
            .ok_or("say which server: grusmi session start <name> --mcp <url>")?;
        let address: SecureAddress = url
            .parse()
            .map_err(|reason| format!("{url} cannot be used: {reason}"))?;
        let network = match (wanted.network.is_empty(), known) {
            (true, Some(terms)) => terms.network.clone(),
            _ => wanted.network.clone(),
        };
        let ca_file = wanted
            .ca_file
            .clone()
            .or_else(|| known.and_then(|terms| terms.ca_file.clone()));
        let allowed = declared(&network)?;
        let server = rule_of_the_server(&address, &allowed)?;
        let place = address.place();
        if server.private && !accepted.contains(&place) {
            return Ok(SessionLook::Leave {
                reason: "it is an address of your own network".to_owned(),
                address: place,
            });
        }
        let mut rules = vec![server.to_string()];
        let mut reach = vec![place.clone()];
        for other in accepted.iter().filter(|other| **other != place) {
            let other: SecureAddress = format!("https://{other}").parse()?;
            rules.push(rule_of_another(&other, &allowed)?.to_string());
            reach.push(other.place());
        }
        rules.dedup();
        let mut terms = Terms {
            name: name.clone(),
            url: url.clone(),
            network,
            ca_file,
            app: App {
                id: String::new(),
                secret: None,
            },
            scopes: Vec::new(),
            signing: unknown(),
        };
        let task = LookTask { url, reach };
        let looked = self
            .run(&terms, rules, (LOOK_OP, &task), Secrets::new(), || Ok(()))
            .await?;
        let signing = match looked {
            Looked::Found(signing) => *signing,
            Looked::Unprotected => {
                return Err(
                    "the server lets anyone in: it needs no session, and a node uses it as it is"
                        .to_owned(),
                );
            }
            Looked::Elsewhere { address } => {
                let other: SecureAddress = format!("https://{address}").parse()?;
                rule_of_another(&other, &allowed)?;
                return Ok(SessionLook::Leave {
                    address,
                    reason: "it is where the server says that people sign in".to_owned(),
                });
            }
        };
        for endpoint in [&signing.authorize, &signing.token]
            .into_iter()
            .chain(&signing.revoke)
        {
            let endpoint: SecureAddress = endpoint.parse()?;
            if !endpoint.is_at(&server) {
                rule_of_another(&endpoint, &allowed)?;
            }
        }
        let same_issuer = known.filter(|terms| terms.signing.issuer == signing.issuer);
        terms.app = app_for(&wanted, same_issuer.map(|terms| &terms.app), &signing)?;
        if let Some((secret, _)) = &terms.app.secret {
            self.secrets.reveal(secret)?;
        }
        terms.scopes = scopes_for(&wanted, known, &signing)?;
        terms.signing = signing;
        let offer = offer_of(&terms, known);
        let attempt = Attempt {
            digest: offer.digest.clone(),
            until_ms: self.now().saturating_add(TIME_TO_ANSWER_MS),
            stage: Stage::Offered,
            terms,
        };
        self.attempts().insert(name.clone(), attempt);
        Ok(SessionLook::Offer(Box::new(offer)))
    }

    fn attempts(&self) -> MutexGuard<'_, BTreeMap<String, Attempt>> {
        let now = self.now();
        let mut attempts = lock(&self.attempts);
        attempts.retain(|_, attempt| attempt.until_ms > now);
        attempts
    }

    pub(crate) fn begin(
        &self,
        name: &str,
        digest: &str,
        port: u16,
    ) -> Result<SessionBegun, String> {
        if !REDIRECT_PORTS.contains(&port) {
            return Err(format!("port {port} is not one of the ports of a sign-in"));
        }
        let now = self.now();
        let mut attempts = self.attempts();
        let attempt = attempts
            .get_mut(name)
            .filter(|attempt| attempt.digest == digest)
            .ok_or("what you accepted is not what the server offers now: start again")?;
        if attempt.terms.scopes.is_empty() && !attempt.terms.signing.offered.is_empty() {
            return Err("choose what it may do with --scope".to_owned());
        }
        let open = Open {
            state: random()?,
            verifier: random()?,
            redirect: redirect_to(port),
        };
        let url = authorization_url(
            &attempt.terms.signing,
            &attempt.terms.app.id,
            &open.redirect,
            open.state.text(),
            &challenge_of(&open.verifier),
            &attempt.terms.scopes,
        );
        let begun = SessionBegun {
            url,
            state: open.state.text().to_owned(),
        };
        attempt.until_ms = now.saturating_add(TIME_TO_ANSWER_MS);
        attempt.stage = Stage::Open(open);
        Ok(begun)
    }

    fn answered(&self, name: &str, answer: &str) -> Result<(Terms, Open, String), String> {
        let stray = || {
            "that answer does not belong to this sign-in: paste the whole address of the page where the browser ended".to_owned()
        };
        let answer = BrowserAnswer::read(answer).ok_or_else(stray)?;
        let mut attempts = self.attempts();
        let is_ours = attempts.get(name).is_some_and(|attempt| {
            matches!(&attempt.stage, Stage::Open(open) if open.state.text() == answer.state)
        });
        if !is_ours {
            return Err(stray());
        }
        let Some(Attempt {
            terms,
            stage: Stage::Open(open),
            ..
        }) = attempts.remove(name)
        else {
            return Err(stray());
        };
        if !answer.is_from(&terms.signing) {
            return Err(
                "the answer does not come from the server that you accepted: nothing was kept"
                    .to_owned(),
            );
        }
        if let Some(error) = answer.error {
            let is_plain = error.len() <= 60
                && error
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte));
            let error = if is_plain {
                error
            } else {
                "no reason".to_owned()
            };
            return Err(format!("the server did not let you in: {error}"));
        }
        let code = answer.code.ok_or_else(stray)?;
        Ok((terms, open, code))
    }

    pub(crate) async fn finish(
        self: Arc<Self>,
        name: String,
        answer: String,
    ) -> Result<SessionGranted, String> {
        let (terms, open, code) = self.answered(&name, &answer)?;
        let secrets = Secrets::from([
            (CODE.to_owned(), code.into_bytes()),
            (VERIFIER.to_owned(), open.verifier.bytes()),
        ]);
        let ask = Ask::Exchange {
            redirect: open.redirect,
        };
        let address = terms.signing.token.clone();
        let asked = self.ask(&terms, &address, ask, secrets, || Ok(())).await?;
        let grant = match asked {
            Asked::Granted(grant) => *grant,
            Asked::Refused { code, .. } => {
                return Err(format!("the server did not give the keys: {code}"));
            }
            Asked::Unsent { reason } | Asked::Lost { reason } => return Err(reason),
            Asked::Done => return Err("the server gave an odd answer".to_owned()),
        };
        let judged = judge(&terms, &grant, self.now());
        if !judged.extra.is_empty() {
            let _ = self.give_back(&terms, &grant).await;
            return Err(format!(
                "the server gave more permissions than you asked for, {}: nothing was kept",
                join_with(&judged.extra, "and")
            ));
        }
        let earlier = self.earlier(&name).map(|kept| kept.signed_in);
        let signed_in = judged.signed_in;
        let digest = digest_of(&(&signed_in, &open.state));
        let granted = SessionGranted {
            changes: earlier.map_or_else(Vec::new, |earlier| signed_in.changes_since(&earlier)),
            missing: judged.missing,
            renews: grant.refresh.is_some(),
            digest: digest.clone(),
            signed_in: signed_in.clone(),
        };
        let attempt = Attempt {
            digest: String::new(),
            until_ms: self.now().saturating_add(TIME_TO_ANSWER_MS),
            stage: Stage::Given(Box::new(Given {
                grant,
                signed_in,
                digest,
            })),
            terms,
        };
        self.attempts().insert(name, attempt);
        Ok(granted)
    }

    fn given(&self, name: &str, digest: &str) -> Result<(Terms, Given), String> {
        let mut attempts = self.attempts();
        let is_ours = attempts.get(name).is_some_and(
            |attempt| matches!(&attempt.stage, Stage::Given(given) if given.digest == digest),
        );
        let found = is_ours.then(|| attempts.remove(name)).flatten();
        match found.map(|attempt| (attempt.terms, attempt.stage)) {
            Some((terms, Stage::Given(given))) => Ok((terms, *given)),
            _ => Err("there is nothing to keep: sign in again".to_owned()),
        }
    }

    pub(crate) fn keep(&self, name: &str, digest: &str) -> Result<(), String> {
        let (terms, given) = self.given(name, digest)?;
        let now = self.now();
        let earlier = self.earlier(name).map(|kept| kept.signed_in);
        let signed_in = given.signed_in;
        let kept = Kept {
            terms,
            signed_in: earlier
                .filter(|earlier| *earlier == signed_in)
                .unwrap_or(signed_in),
            started_ms: now,
            renewed_ms: now,
            tokens: Some(Tokens::of(&given.grant, None, now)),
            closed: None,
        };
        let mut known = lock(&self.known);
        save(&self.dir, &kept)?;
        known.insert(name.to_owned(), Session::new(kept));
        Ok(())
    }

    pub(crate) async fn forget(
        self: Arc<Self>,
        name: String,
        digest: String,
    ) -> Result<SessionEnded, String> {
        let (terms, given) = self.given(&name, &digest)?;
        let closed = self.give_back(&terms, &given.grant).await;
        Ok(SessionEnded {
            is_closed_there: closed.is_ok(),
            reason: closed.err(),
            nodes: Vec::new(),
        })
    }
}

fn unknown() -> Signing {
    Signing {
        issuer: String::new(),
        resource: String::new(),
        authorize: String::new(),
        token: String::new(),
        revoke: None,
        promises_issuer: false,
        takes_documents: false,
        registers: false,
        has_a_renewal_scope: false,
        methods: Vec::new(),
        asked: Vec::new(),
        offered: Vec::new(),
    }
}
