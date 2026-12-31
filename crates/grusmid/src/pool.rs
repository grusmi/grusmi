use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::bridge::SURVEY_OP;
use grusmi_abi::network::{NetworkRule, network_rules};
use grusmi_abi::registry::{DriverState, ProcessView};
use grusmi_abi::{Confidentiality, DriverClass, Isolation, LaunchFailure, Layer, NodeManifest};
use grusmi_driver::{
    DEVICE_DEADLINE, LaunchRequest, Launcher, Limits, Running, SecretReader, StartError, Starter,
    Supervised, Supervisor,
};
use grusmi_egress::{Dialer, Proxy};
use grusmi_hal::{BoxFuture, DeviceCall, DriverError};
use grusmi_runtime::{CoreSlot, SecretStore, setting};
use serde_json::json;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::time::timeout;

use crate::drivers::{Drivers, Link, LinkRequest};
use crate::registry::Package;

pub const PROCESS_PREFIX: &str = "grusmi-driver:";

const DEVICE_MARGIN: Duration = Duration::from_secs(10);
const SURVEY_DEADLINE: Duration = Duration::from_secs(60);
const SURVEYS_AT_ONCE: usize = 2;
const LONGEST_DEVICE_CALL: Duration = Duration::from_secs(60 * 60);

struct Seat {
    node_digest: String,
    tree_digest: String,
    supervisor: Arc<Supervisor>,
}

impl Seat {
    fn serves(&self, node: &NodeManifest, package: &Package) -> bool {
        self.node_digest == node.digest()
            && self.tree_digest == package.tree_digest
            && !matches!(
                self.supervisor.view().state,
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
}

impl DriverPool {
    pub fn new(launcher: Launcher, dialer: Arc<Dialer>) -> DriverPool {
        DriverPool {
            launcher: Arc::new(launcher),
            dialer,
            seats: BTreeMap::new(),
            leaving: Leaving::default(),
            surveys: Arc::new(Semaphore::new(SURVEYS_AT_ONCE)),
        }
    }

    fn supervisor(
        &self,
        node: &NodeManifest,
        package: Package,
        secrets: &Arc<SecretStore>,
    ) -> Result<Arc<Supervisor>, String> {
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
        let starter = NodeStarter {
            launcher: Arc::clone(&self.launcher),
            dialer: Arc::clone(&self.dialer),
            leaving: self.leaving.clone(),
            node: node.name.clone(),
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
            limits,
            confidentiality: node.max_confidentiality,
        };
        Ok(Supervisor::new(plan, Arc::new(starter)))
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
        let LinkRequest {
            node,
            package,
            secrets,
        } = request;
        let package = package?;
        if node.class == DriverClass::Accelerator {
            return Err("accelerators cannot be used yet".to_owned());
        }
        let reused = self
            .seats
            .get(&node.name)
            .filter(|seat| seat.serves(node, &package))
            .map(|seat| Arc::clone(&seat.supervisor));
        let supervisor = match reused {
            Some(supervisor) => supervisor,
            None => {
                let seat = Seat {
                    node_digest: node.digest(),
                    tree_digest: package.tree_digest.clone(),
                    supervisor: self.supervisor(node, package, secrets)?,
                };
                let supervisor = Arc::clone(&seat.supervisor);
                if let Some(replaced) = self.seats.insert(node.name.clone(), seat) {
                    self.leaving.stop(node.name.clone(), replaced.supervisor);
                }
                supervisor
            }
        };
        Ok(match node.class {
            DriverClass::Core => Link::Core(CoreSlot {
                spec: node.core_spec()?,
                driver: supervisor.core(),
            }),
            _ => Link::Device(supervisor.device()),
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
        let supervisor = self.supervisor(&bare, request.package?, request.secrets)?;
        Ok(Box::pin(async move {
            let answer = surveyed(&supervisor).await;
            supervisor.stop().await;
            drop(place);
            answer
        }))
    }

    fn retain(&mut self, nodes: &BTreeSet<String>) -> BoxFuture<'static, ()> {
        let gone = self.seats.extract_if(.., |name, _| !nodes.contains(name));
        for (node, seat) in gone {
            self.leaving.stop(node, seat.supervisor);
        }
        let leaving = self.leaving.clone();
        Box::pin(async move { leaving.until(BTreeMap::is_empty).await })
    }

    fn views(&self) -> BTreeMap<String, ProcessView> {
        self.seats
            .iter()
            .map(|(node, seat)| (node.clone(), seat.supervisor.view()))
            .collect()
    }
}

async fn surveyed(supervisor: &Supervisor) -> Result<String, String> {
    let call = DeviceCall {
        op: SURVEY_OP.to_owned(),
        arguments: json!({}),
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: Vec::new(),
        resolved: None,
    };
    let device = supervisor.device();
    let answer = timeout(SURVEY_DEADLINE, device.call(&call))
        .await
        .map_err(|_| "the server did not answer in time".to_owned())?;
    answer.map_err(|error| match error {
        DriverError::Permanent { reason } => reason,
        _ => supervisor
            .view()
            .reason
            .unwrap_or_else(|| "the driver did not answer".to_owned()),
    })
}

struct NodeStarter {
    launcher: Arc<Launcher>,
    leaving: Leaving,
    dialer: Arc<Dialer>,
    node: String,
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
                .until(|leaving| !leaving.contains_key(&self.node))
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
