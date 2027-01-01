use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use grusmi_abi::JobId;
use grusmi_abi::device::Manifest;
use grusmi_abi::registry::{DriverState, ProcessView};
use grusmi_abi::server_box::ServerBox;
use grusmi_devices::Ended;
use grusmi_driver::{Starter, Supervised, Supervisor};
use grusmi_egress::LocalServer;
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};

use crate::berths::{Berth, Berths};

pub(crate) type StarterOf =
    Box<dyn Fn(&str, Arc<dyn LocalServer>) -> Arc<dyn Starter> + Send + Sync>;

pub(crate) struct ServerNode {
    plan: Supervised,
    server_box: ServerBox,
    berths: Arc<Berths>,
    starter: StarterOf,
    jobs: Mutex<Jobs>,
}

#[derive(Default)]
struct Jobs {
    live: BTreeMap<JobId, JobServer>,
    ended: Ended,
    is_stopped: bool,
}

#[derive(Clone)]
pub(crate) struct JobServer {
    pub(crate) seat: String,
    pub(crate) supervisor: Arc<Supervisor>,
    berth: Arc<Berth>,
}

struct OfJob {
    device: Arc<dyn DeviceDriver>,
    berth: Arc<Berth>,
}

struct Gone(Manifest);

fn permanent(reason: &str) -> DriverError {
    DriverError::Permanent {
        reason: reason.to_owned(),
    }
}

impl ServerNode {
    pub(crate) fn new(
        plan: Supervised,
        server_box: ServerBox,
        berths: &Arc<Berths>,
        starter: StarterOf,
    ) -> Arc<ServerNode> {
        Arc::new(ServerNode {
            plan,
            server_box,
            berths: Arc::clone(berths),
            starter,
            jobs: Mutex::default(),
        })
    }

    fn jobs(&self) -> MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn surveyed(&self, number: u64) -> JobServer {
        self.server(&format!("survey-{number}"), None)
    }

    fn server(&self, user: &str, job: Option<JobId>) -> JobServer {
        let seat = format!("{}#{user}", self.plan.node);
        let owner = job.map(|job| (job, self.plan.node.clone()));
        let berth = Berth::new(&self.berths, &self.server_box, owner);
        let starter = (self.starter)(&seat, Arc::clone(&berth) as Arc<dyn LocalServer>);
        JobServer {
            seat,
            supervisor: Supervisor::new(self.plan.clone(), starter),
            berth,
        }
    }

    pub(crate) fn end(&self, job: JobId) -> Option<JobServer> {
        let mut jobs = self.jobs();
        jobs.ended.add(job);
        jobs.live.remove(&job)
    }

    pub(crate) fn stop(&self) -> Vec<JobServer> {
        let mut jobs = self.jobs();
        jobs.is_stopped = true;
        std::mem::take(&mut jobs.live).into_values().collect()
    }

    pub(crate) fn view(&self) -> ProcessView {
        let jobs = self.jobs();
        let views = jobs.live.values().rev();
        let mut views = views.map(|server| server.supervisor.view());
        views
            .find(|view| view.state != DriverState::Idle)
            .unwrap_or(ProcessView {
                state: if jobs.is_stopped {
                    DriverState::Stopped
                } else {
                    DriverState::Idle
                },
                generation: 0,
                pid: None,
                fence: None,
                reason: None,
            })
    }
}

impl JobServer {
    pub(crate) fn device(&self) -> Arc<dyn DeviceDriver> {
        Arc::new(OfJob {
            device: self.supervisor.device(),
            berth: Arc::clone(&self.berth),
        })
    }
}

impl Driver for ServerNode {
    fn describe(&self) -> Manifest {
        let mut manifest = self.plan.manifest.clone();
        manifest.ops.extend(self.plan.ops.iter().cloned());
        manifest
    }
}

impl DeviceDriver for ServerNode {
    fn call<'a>(&'a self, _call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async { Err(permanent("a local server only answers to a job")) })
    }

    fn for_job(&self, job: JobId) -> Option<Arc<dyn DeviceDriver>> {
        let mut jobs = self.jobs();
        if jobs.is_stopped || jobs.ended.holds(job) {
            return Some(Arc::new(Gone(self.describe())));
        }
        let server = jobs
            .live
            .entry(job)
            .or_insert_with(|| self.server(&job.0.to_string(), Some(job)));
        Some(server.device())
    }
}

impl Driver for OfJob {
    fn describe(&self) -> Manifest {
        self.device.describe()
    }

    fn probe(&self) -> BoxFuture<'_, bool> {
        self.device.probe()
    }
}

impl DeviceDriver for OfJob {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            match self.device.call(call).await {
                Err(DriverError::Permanent { reason }) => Err(DriverError::Permanent {
                    reason: self.berth.explained(reason).await,
                }),
                answer => answer,
            }
        })
    }
}

impl Driver for Gone {
    fn describe(&self) -> Manifest {
        self.0.clone()
    }
}

impl DeviceDriver for Gone {
    fn call<'a>(&'a self, _call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async { Err(permanent("the job of this local server ended")) })
    }
}
