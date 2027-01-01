use std::collections::BTreeSet;

use grusmi_abi::control::{Call, NOT_FOUND, RpcError};
use grusmi_abi::flows::node_of;
use grusmi_abi::inbox::InboxItem;
use grusmi_abi::network::MCP_DRIVER;
use grusmi_abi::registry::{Origin, RegistryView, Status};
use grusmi_abi::session::{SessionKept, never_started};
use grusmi_abi::{Executable, NodeManifest};
use grusmi_hal::BoxFuture;
use serde_json::{Value, json};
use tracing::{info, warn};

use super::{ApiError, Daemon, DriverRegistry, registry_error, rejected};
use crate::sessions::Sessions;

type Errand = BoxFuture<'static, Result<Value, RpcError>>;

pub(super) fn talks_to_a_server(call: &Call) -> bool {
    matches!(
        call,
        Call::SessionLook { .. }
            | Call::SessionFinish { .. }
            | Call::SessionKeep { keep: false, .. }
            | Call::SessionRenew { .. }
            | Call::SessionEnd { .. }
    )
}

pub(super) fn with_account(
    node: &NodeManifest,
    sessions: &Sessions,
    registry: &DriverRegistry,
) -> NodeManifest {
    let known = registry.accounts_of(node);
    let signed_in = match sessions.account_of(node) {
        None => known.into_iter().next(),
        Some(fresh) => known
            .into_iter()
            .find(|known| *known == fresh)
            .or(Some(fresh)),
    };
    NodeManifest {
        signed_in,
        ..node.clone()
    }
}

pub(super) fn with_accounts(
    nodes: &[NodeManifest],
    sessions: &Sessions,
    registry: &DriverRegistry,
) -> Vec<NodeManifest> {
    let nodes = nodes.iter();
    nodes
        .map(|node| with_account(node, sessions, registry))
        .collect()
}

pub(super) fn equip(sessions: &Sessions, registry: &DriverRegistry) {
    sessions.use_package(registry.package(MCP_DRIVER));
}

impl Daemon {
    pub(super) fn equip_sessions(&self) {
        if !self.sessions.is_empty() {
            equip(&self.sessions, &self.registry);
        }
    }

    pub(super) fn signed_node(&self, node: NodeManifest) -> Result<NodeManifest, RpcError> {
        self.sessions.check_node(&node).map_err(rejected)?;
        Ok(with_account(&node, &self.sessions, &self.registry))
    }

    fn users_of(&self, session: &str) -> Vec<NodeManifest> {
        let nodes = self.registry.list().nodes.into_iter();
        nodes
            .map(|entry| entry.manifest)
            .filter(|node| node.session.as_deref() == Some(session))
            .collect()
    }

    fn check_started(&self, session: &str) -> Result<(), RpcError> {
        if self.sessions.has(session) {
            return Ok(());
        }
        Err(RpcError::new(NOT_FOUND, never_started(session)))
    }

    fn admit_session(&self, origin: &Origin) -> Result<(), RpcError> {
        self.registry.admit_session(origin).map_err(registry_error)
    }

    fn note_session(
        &self,
        event: &str,
        name: &str,
        digest: &str,
        origin: &Origin,
    ) -> Result<(), RpcError> {
        let noted = self.registry.note_session(event, name, digest, origin);
        noted.map_err(rejected)
    }

    pub(super) fn session_errand(&self, call: Call, origin: &Origin) -> Result<Errand, RpcError> {
        if !matches!(call, Call::SessionEnd { .. }) {
            self.admit_session(origin)?;
        }
        equip(&self.sessions, &self.registry);
        let sessions = || self.sessions.clone();
        Ok(match call {
            Call::SessionLook { wanted, accepted } => {
                let look = sessions().look(*wanted, accepted);
                Box::pin(async move { Ok(json!(look.await.map_err(rejected)?)) })
            }
            Call::SessionFinish { name, answer } => {
                let finish = sessions().finish(name, answer);
                Box::pin(async move { Ok(json!(finish.await.map_err(rejected)?)) })
            }
            Call::SessionKeep { name, digest, .. } => {
                let forget = sessions().forget(name, digest);
                Box::pin(async move { Ok(json!(forget.await.map_err(rejected)?)) })
            }
            Call::SessionRenew { name } => {
                self.check_started(&name)?;
                self.note_session("session_renewed", &name, "", origin)?;
                let renew = sessions().renew(name);
                Box::pin(async move {
                    renew.await.map_err(rejected)?;
                    Ok(json!({}))
                })
            }
            Call::SessionEnd { name } => {
                self.check_started(&name)?;
                self.note_session("session_ended", &name, "", origin)?;
                let users = self.users_of(&name).into_iter();
                let nodes = users.map(|node| node.name).collect();
                let end = sessions().end(name);
                Box::pin(async move {
                    let mut ended = end.await.map_err(rejected)?;
                    ended.nodes = nodes;
                    Ok(json!(ended))
                })
            }
            _ => return Err(rejected("this is not a session call")),
        })
    }

    pub(super) fn session_call(&mut self, call: Call, origin: &Origin) -> Result<Value, RpcError> {
        match call {
            Call::SessionBegin { name, digest, port } => {
                self.admit_session(origin)?;
                let begun = self.sessions.begin(&name, &digest, port);
                Ok(json!(begun.map_err(rejected)?))
            }
            Call::SessionKeep { name, digest, .. } => {
                self.admit_session(origin)?;
                self.sessions.keep(&name, &digest).map_err(rejected)?;
                self.note_session("session_started", &name, &digest, origin)?;
                let waiting = self.sign_in_nodes(&name, origin)?;
                self.reload = true;
                Ok(json!(SessionKept { waiting }))
            }
            Call::Sessions => Ok(json!(self.sessions.rows(&self.registry.nodes_in_force()))),
            _ => Err(rejected("this is not a session call")),
        }
    }

    fn sign_in_nodes(&mut self, session: &str, origin: &Origin) -> Result<Vec<String>, RpcError> {
        let mut waiting = Vec::new();
        for node in self.users_of(session) {
            if self.sessions.account_of(&node).is_none() {
                continue;
            }
            let signed = with_account(&node, &self.sessions, &self.registry);
            let entry = self
                .registry
                .sign_in_node(signed, origin)
                .map_err(registry_error)?;
            if entry.state == Status::Pending {
                waiting.push(node.name);
            }
        }
        Ok(waiting)
    }

    fn sessions_of(&self, executable: &Executable) -> Vec<&NodeManifest> {
        let held: BTreeSet<&str> = executable
            .can
            .iter()
            .map(|held| node_of(&held.op))
            .collect();
        let nodes = self.config.nodes.iter();
        nodes
            .filter(|node| node.session.is_some() && held.contains(node.prefix()))
            .collect()
    }

    pub(super) fn check_sessions(&self, executable: &Executable) -> Result<(), ApiError> {
        let nodes = self.sessions_of(executable).into_iter();
        let problem = nodes
            .filter_map(|node| self.sessions.problem_of(node))
            .next();
        problem.map_or(Ok(()), |problem| Err(ApiError::FailedPrecondition(problem)))
    }

    pub(super) fn mark_sessions(&self, view: &mut RegistryView) {
        for entry in &mut view.nodes {
            let in_force = self.linked.effective.nodes.iter();
            let problem = in_force
                .filter(|node| node.name == entry.manifest.name)
                .find_map(|node| self.sessions.problem_of(node));
            entry.degraded = entry.degraded.take().or(problem);
        }
    }

    pub(super) fn session_notices(&self) -> Vec<InboxItem> {
        self.sessions.notices(&self.registry.nodes_in_force())
    }

    pub(super) fn check_scheduled_sessions(&self) {
        if self.sessions.is_empty() {
            return;
        }
        let schedules = self.schedules.all().into_iter();
        let used: BTreeSet<String> = schedules
            .filter(|schedule| schedule.paused.is_none())
            .filter_map(|schedule| self.programs.get(&schedule.program))
            .flat_map(|executable| self.sessions_of(executable))
            .filter_map(|node| node.session.clone())
            .collect();
        let due = self.sessions.to_check(&used);
        if due.is_empty() {
            return;
        }
        equip(&self.sessions, &self.registry);
        for name in due {
            let renew = self.sessions.clone().renew(name.clone());
            tokio::spawn(async move {
                match renew.await {
                    Ok(()) => info!(session = name, "the session is ready for its schedules"),
                    Err(problem) => warn!(session = name, "{problem}"),
                }
            });
        }
    }
}
