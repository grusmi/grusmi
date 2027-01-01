use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use grusmi_abi::bridge::SURVEY_OP;
use grusmi_abi::network::{NetworkRule, network_rules};
use grusmi_abi::registry::{DriverState, ProcessView};
use grusmi_abi::{
    Confidentiality, DriverClass, Isolation, JobId, LaunchFailure, Layer, NodeManifest,
};
use grusmi_driver::redact::Late;
use grusmi_driver::{
    DEVICE_DEADLINE, LaunchRequest, Launcher, Limits, Running, SecretReader, StartError, Starter,
    Supervised, Supervisor,
};
use grusmi_egress::{Dialer, LocalServer, Proxy};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, DriverError};
use grusmi_runtime::{CoreSlot, SecretStore, setting};
use serde_json::json;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::time::timeout;

use crate::drivers::{Drivers, Link, LinkRequest};
use crate::registry::Package;
use crate::servers::ServerNode;
use crate::sessions::{Drawer, Errand, Errands, Messenger, Sessions};

pub const PROCESS_PREFIX: &str = "grusmi-driver:";

const DEVICE_MARGIN: Duration = Duration::from_secs(10);
const SURVEY_DEADLINE: Duration = Duration::from_secs(60);
const SURVEYS_AT_ONCE: usize = 2;
const ERRAND_DEADLINE: Duration = Duration::from_secs(60);
const LONGEST_DEVICE_CALL: Duration = Duration::from_secs(60 * 60);

#[derive(Clone)]
enum Keeper {
    One(Arc<Supervisor>),
    OnePerJob(Arc<ServerNode>),
}

impl Keeper {
    fn view(&self) -> ProcessView {
        match self {
            Keeper::One(supervisor) => supervisor.view(),
            Keeper::OnePerJob(servers) => servers.view(),
        }
    }

    fn leave(self, node: &str, leaving: &Leaving) {
        match self {
            Keeper::One(supervisor) => leaving.stop(node.to_owned(), supervisor),
            Keeper::OnePerJob(servers) => {
                for server in servers.stop() {
                    leaving.stop(server.seat, server.supervisor);
                }
            }
        }
    }
}

struct Seat {
    node_digest: String,
    tree_digest: String,
    keeper: Keeper,
}

impl Seat {
    fn serves(&self, node: &NodeManifest, package: &Package) -> bool {
        self.node_digest == node.digest()
            && self.tree_digest == package.tree_digest
            && !matches!(
                self.keeper.view().state,
                DriverState::Degraded | DriverState::Stopped
            )
    }
}

#[derive(Clone, Default)]
struct Leaving(watch::Sender<BTreeMap<String, usize>>);

struct Departure {
    node: String,
    leaving: Leaving,
}

impl Leaving {
    fn stop(&self, node: String, supervisor: Arc<Supervisor>) {
        self.0
            .send_modify(|leaving| *leaving.entry(node.clone()).or_default() += 1);
        let departure = Departure {
            node,
            leaving: self.clone(),
        };
        tokio::spawn(async move {
            supervisor.stop().await;
            drop(departure);
        });
    }

    async fn until(&self, done: impl Fn(&BTreeMap<String, usize>) -> bool) {
        let _ = self.0.subscribe().wait_for(done).await;
    }
}

impl Drop for Departure {
    fn drop(&mut self) {
        self.leaving.0.send_modify(|leaving| {
            if let Entry::Occupied(mut waiting) = leaving.entry(mem::take(&mut self.node)) {
                *waiting.get_mut() -= 1;
                if *waiting.get() == 0 {
                    waiting.remove();
                }
            }
        });
    }
}

pub struct DriverPool {
    launcher: Arc<Launcher>,
    dialer: Arc<Dialer>,
    seats: BTreeMap<String, Seat>,
    leaving: Leaving,
    surveys: Arc<Semaphore>,
    asked: AtomicU64,
}

impl DriverPool {
    pub fn new(launcher: Launcher, dialer: Arc<Dialer>) -> DriverPool {
        DriverPool {
            launcher: Arc::new(launcher),
            dialer,
            seats: BTreeMap::new(),
            leaving: Leaving::default(),
            surveys: Arc::new(Semaphore::new(SURVEYS_AT_ONCE)),
            asked: AtomicU64::new(0),
        }
    }

    fn planned(
        &self,
        node: &NodeManifest,
        package: Package,
        secrets: &Arc<SecretStore>,
        sessions: &Arc<Sessions>,
    ) -> Result<(Supervised, NodeStarter), String> {
        let network = network_rules(node)?;
        if let Some(entries) = network.with_private_names_marked() {
            return Err(format!(
                "add network = {entries:?} and approve the node again"
            ));
        }
        let served = package.manifest.takes_node_ops() && !node.ops.is_empty();
        let ops = if served {
            node.specs_of_ops()
        } else {
            Vec::new()
        };
        let limits = limits(node);
        let late = Late::default();
        let drawer = node
            .session
            .as_ref()
            .map(|_| Drawer::new(sessions, node, &late) as Arc<dyn LocalServer>);
        let starter = NodeStarter {
            launcher: Arc::clone(&self.launcher),
            dialer: Arc::clone(&self.dialer),
            leaving: self.leaving.clone(),
            node: node.name.clone(),
            seat: node.name.clone(),
            server: None,
            session: drawer,
            binary: package.binary,
            sha256: package.sha256,
            paths: node.paths.iter().map(PathBuf::from).collect(),
            isolation: node.isolation,
            rules: network.rules,
            deadline: limits.total,
        };
        let plan = Supervised {
            node: node.name.clone(),
            manifest: package.manifest,
            ops,
            settings: node.settings_with_ops(),
            secrets: reader(node, secrets)?,
            late,
            limits,
            confidentiality: node.max_confidentiality,
        };
        Ok((plan, starter))
    }

    fn keeper(
        &self,
        node: &NodeManifest,
        package: Package,
        LinkRequest {
            secrets,
            berths,
            sessions,
            ..
        }: &LinkRequest<'_>,
    ) -> Result<Keeper, String> {
        let (plan, starter) = self.planned(node, package, secrets, sessions)?;
        let Some(server_box) = &node.server_box else {
            return Ok(Keeper::One(Supervisor::new(plan, Arc::new(starter))));
        };
        berths.admits(server_box)?;
        let starter_of = Box::new(move |seat: &str, server: Arc<dyn LocalServer>| {
            Arc::new(NodeStarter {
                seat: seat.to_owned(),
                server: Some(server),
                ..starter.clone()
            }) as Arc<dyn Starter>
        });
        let servers = ServerNode::new(plan, server_box.clone(), berths, starter_of);
        Ok(Keeper::OnePerJob(servers))
    }
}

fn limits(node: &NodeManifest) -> Limits {
    let device = || {
        let asked = setting(node, "timeout_secs")
            .and_then(|seconds| seconds.trim().parse().ok())
            .map_or(Duration::ZERO, Duration::from_secs);
        let total = asked
            .saturating_add(DEVICE_MARGIN)
            .clamp(DEVICE_DEADLINE, LONGEST_DEVICE_CALL);
        Limits {
            silence: total,
            total,
        }
    };
    node.core.as_ref().map_or_else(device, |core| Limits {
        silence: Duration::from_millis(core.timeout.as_millis()),
        total: Duration::from_millis(core.longest_answer().as_millis()),
    })
}

fn reader(node: &NodeManifest, secrets: &Arc<SecretStore>) -> Result<SecretReader, String> {
    let (names, store) = (node.secrets.clone(), Arc::clone(secrets));
    let subject = format!("node `{}`", node.name);
    let read: SecretReader = Arc::new(move || {
        names
            .iter()
            .map(|name| {
                let value = store.reveal(name).map_err(|_| {
                    format!("{subject} needs the secret `{name}`, which is not available")
                })?;
                Ok((name.clone(), value.into_bytes()))
            })
            .collect()
    });
    read().map(|_| read)
}

impl Drivers for DriverPool {
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String> {
        let node = request.node;
        let package = request.package.clone()?;
        if node.class == DriverClass::Accelerator {
            return Err("accelerators cannot be used yet".to_owned());
        }
        let reused = self
            .seats
            .get(&node.name)
            .filter(|seat| seat.serves(node, &package))
            .map(|seat| seat.keeper.clone());
        let keeper = match reused {
            Some(keeper) => keeper,
            None => {
                let seat = Seat {
                    node_digest: node.digest(),
                    tree_digest: package.tree_digest.clone(),
                    keeper: self.keeper(node, package, &request)?,
                };
                let keeper = seat.keeper.clone();
                if let Some(replaced) = self.seats.insert(node.name.clone(), seat) {
                    replaced.keeper.leave(&node.name, &self.leaving);
                }
                keeper
            }
        };
        Ok(match (node.class, keeper) {
            (DriverClass::Core, Keeper::One(supervisor)) => Link::Core(CoreSlot {
                spec: node.core_spec()?,
                driver: supervisor.core(),
            }),
            (_, Keeper::One(supervisor)) => Link::Device(supervisor.device()),
            (_, Keeper::OnePerJob(servers)) => Link::Device(servers),
        })
    }

    fn survey(
        &self,
        request: LinkRequest<'_>,
    ) -> Result<BoxFuture<'static, Result<String, String>>, String> {
        let bare = NodeManifest {
            ops: Vec::new(),
            ..request.node.clone()
        };
        let place = Arc::clone(&self.surveys)
            .try_acquire_owned()
            .map_err(|_| "other servers are being asked now; try again".to_owned())?;
        let keeper = self.keeper(&bare, request.package.clone()?, &request)?;
        let (supervisor, device) = match keeper {
            Keeper::One(supervisor) => (Arc::clone(&supervisor), supervisor.device()),
            Keeper::OnePerJob(servers) => {
                let asked = self.asked.fetch_add(1, Ordering::Relaxed);
                let server = servers.surveyed(asked);
                (Arc::clone(&server.supervisor), server.device())
            }
        };
        Ok(Box::pin(async move {
            let answer = surveyed(&supervisor, device).await;
            supervisor.stop().await;
            drop(place);
            answer
        }))
    }

    fn errands(&self) -> Arc<dyn Errands> {
        Arc::new(Courier {
            launcher: Arc::clone(&self.launcher),
            dialer: Arc::clone(&self.dialer),
            leaving: self.leaving.clone(),
            sent: AtomicU64::new(0),
        })
    }

    fn end_job(&mut self, job: JobId) {
        for seat in self.seats.values() {
            if let Keeper::OnePerJob(servers) = &seat.keeper
                && let Some(server) = servers.end(job)
            {
                self.leaving.stop(server.seat, server.supervisor);
            }
        }
    }

    fn retain(&mut self, nodes: &BTreeSet<String>) -> BoxFuture<'static, ()> {
        let gone = self.seats.extract_if(.., |name, _| !nodes.contains(name));
        for (node, seat) in gone {
            seat.keeper.leave(&node, &self.leaving);
        }
        let leaving = self.leaving.clone();
        Box::pin(async move { leaving.until(BTreeMap::is_empty).await })
    }

    fn views(&self) -> BTreeMap<String, ProcessView> {
        self.seats
            .iter()
            .map(|(node, seat)| (node.clone(), seat.keeper.view()))
            .collect()
    }
}

fn plain_call(op: &str) -> DeviceCall {
    DeviceCall {
        op: op.to_owned(),
        arguments: json!({}),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    }
}

async fn surveyed(
    supervisor: &Supervisor,
    device: Arc<dyn DeviceDriver>,
) -> Result<String, String> {
    answered(supervisor, device, SURVEY_OP, SURVEY_DEADLINE).await
}

async fn answered(
    supervisor: &Supervisor,
    device: Arc<dyn DeviceDriver>,
    op: &str,
    deadline: Duration,
) -> Result<String, String> {
    let answer = timeout(deadline, device.call(&plain_call(op)))
        .await
        .map_err(|_| "the server did not answer in time".to_owned())?;
    answer.map_err(|error| told(supervisor, error))
}

fn told(supervisor: &Supervisor, error: DriverError) -> String {
    match error {
        DriverError::Permanent { reason } => reason,
        _ => supervisor
            .view()
            .reason
            .unwrap_or_else(|| "the driver did not answer".to_owned()),
    }
}

struct Courier {
    launcher: Arc<Launcher>,
    dialer: Arc<Dialer>,
    leaving: Leaving,
    sent: AtomicU64,
}

struct Parting {
    seat: String,
    supervisor: Arc<Supervisor>,
    leaving: Leaving,
}

impl Messenger for Parting {
    fn ask(self: Box<Self>, op: &'static str) -> BoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            let device = self.supervisor.device();
            answered(&self.supervisor, device, op, ERRAND_DEADLINE).await
        })
    }
}

impl Errands for Courier {
    fn prepare(&self, errand: Errand) -> BoxFuture<'static, Result<Box<dyn Messenger>, String>> {
        let Errand {
            name,
            package,
            settings,
            network,
            paths,
            secrets,
        } = errand;
        let rules = network
            .iter()
            .map(|rule| rule.parse())
            .collect::<Result<Vec<NetworkRule>, _>>();
        let sent = self.sent.fetch_add(1, Ordering::Relaxed);
        let (node, seat) = (format!("session-{name}"), format!("session-{name}#{sent}"));
        let limits = Limits {
            silence: DEVICE_DEADLINE,
            total: DEVICE_DEADLINE,
        };
        let plan = Supervised {
            node: node.clone(),
            manifest: package.manifest,
            ops: Vec::new(),
            settings,
            secrets: Arc::new(move || Ok(secrets.clone())),
            late: Late::default(),
            limits,
            confidentiality: Confidentiality::Confidential,
        };
        let (launcher, dialer) = (Arc::clone(&self.launcher), Arc::clone(&self.dialer));
        let leaving = self.leaving.clone();
        Box::pin(async move {
            let starter = NodeStarter {
                launcher,
                dialer,
                leaving: leaving.clone(),
                node,
                seat: seat.clone(),
                server: None,
                session: None,
                binary: package.binary,
                sha256: package.sha256,
                paths: paths.into_iter().map(PathBuf::from).collect(),
                isolation: Isolation::Full,
                rules: rules?,
                deadline: limits.total,
            };
            let ready = Parting {
                seat,
                supervisor: Supervisor::new(plan, Arc::new(starter)),
                leaving,
            };
            let started = ready.supervisor.start().await;
            started.map_err(|error| told(&ready.supervisor, error))?;
            Ok(Box::new(ready) as Box<dyn Messenger>)
        })
    }
}

impl Drop for Parting {
    fn drop(&mut self) {
        let supervisor = Arc::clone(&self.supervisor);
        self.leaving.stop(mem::take(&mut self.seat), supervisor);
    }
}

#[derive(Clone)]
struct NodeStarter {
    launcher: Arc<Launcher>,
    leaving: Leaving,
    dialer: Arc<Dialer>,
    node: String,
    seat: String,
    server: Option<Arc<dyn LocalServer>>,
    session: Option<Arc<dyn LocalServer>>,
    binary: PathBuf,
    sha256: String,
    paths: Vec<PathBuf>,
    isolation: Isolation,
    rules: Vec<NetworkRule>,
    deadline: Duration,
}

fn refusal(failure: LaunchFailure) -> StartError {
    match failure.layer {
        Layer::Protocol | Layer::Execution => StartError::Transient(failure.to_string()),
        _ => StartError::Permanent(failure.to_string()),
    }
}

impl NodeStarter {
    async fn launch(&self) -> Result<Running, StartError> {
        let binary = File::open(&self.binary).map_err(|error| {
            StartError::Permanent(format!("cannot open the pinned binary: {error}"))
        })?;
        let request = LaunchRequest {
            name: format!("{PROCESS_PREFIX}{}", self.node),
            binary,
            sha256: self.sha256.clone(),
            paths: self.paths.clone(),
            isolation: self.isolation,
            egress: true,
        };
        let mut process = self.launcher.launch(request).await.map_err(refusal)?;
        if self.session.is_some()
            && let Err(reason) = process.memory.clone()
        {
            process.kill().await;
            return Err(StartError::Permanent(format!(
                "the driver got no session: {reason}"
            )));
        }
        let Some(egress) = process.egress.take() else {
            process.kill().await;
            return Err(StartError::Transient(
                "the launcher gave no way out to the network".to_owned(),
            ));
        };
        let proxy = Proxy::new(
            self.node.clone(),
            self.rules.clone(),
            self.deadline,
            Arc::clone(&self.dialer),
        )
        .with_server(self.server.clone())
        .with_session(self.session.clone())
        .serve(egress);
        let pid = process.pid();
        let (fence, memory) = (process.fence, process.memory.clone());
        let (channel, log, mut child) = process.into_parts();
        let (guard, released) = oneshot::channel::<()>();
        Ok(Running {
            channel,
            log: Some(Box::new(log)),
            pid: Some(pid),
            fence: Some(fence),
            memory,
            exit: Box::pin(async move {
                tokio::select! {
                    reason = child.wait() => reason,
                    _ = released => {
                        child.kill().await;
                        child.wait().await
                    }
                }
            }),
            guard: Box::new((guard, proxy)),
        })
    }
}

impl Starter for NodeStarter {
    fn start(&self) -> BoxFuture<'_, Result<Running, StartError>> {
        Box::pin(async {
            self.leaving
                .until(|leaving| !leaving.contains_key(&self.seat))
                .await;
            self.launch().await
        })
    }
}

#[cfg(test)]
mod tests {
    use grusmi_runtime::DaemonFile;

    use super::*;

    fn limits_of(class: &str, extra: &str) -> (u64, u64) {
        let text = format!(
            "[[nodes]]\nname = \"n\"\ndriver = \"acme\"\nclass = \"{class}\"\nmax_confidentiality = \"public\"\n{extra}"
        );
        let limits = limits(&DaemonFile::parse(&text).unwrap().nodes[0]);
        (limits.silence.as_secs(), limits.total.as_secs())
    }

    #[test]
    fn every_call_ends_within_the_limits_of_its_node() {
        for (class, extra, expected) in [
            ("core", "[nodes.core]\n", (120, 1_800)),
            ("core", "[nodes.core]\ntimeout = \"10m\"\n", (600, 1_800)),
            ("core", "[nodes.core]\ntimeout = \"1h\"\n", (3_600, 3_600)),
            ("core", "[nodes.core]\ntotal_timeout = \"5m\"\n", (120, 300)),
            ("device", "", (120, 120)),
            (
                "device",
                "[nodes.settings]\ntimeout_secs = \"10\"\n",
                (120, 120),
            ),
            (
                "device",
                "[nodes.settings]\ntimeout_secs = \"300\"\n",
                (310, 310),
            ),
            (
                "device",
                "[nodes.settings]\ntimeout_secs = \"999999\"\n",
                (3_600, 3_600),
            ),
        ] {
            assert_eq!(limits_of(class, extra), expected, "{class} {extra}");
        }
    }
}
