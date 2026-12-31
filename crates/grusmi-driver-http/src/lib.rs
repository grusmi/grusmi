#![deny(clippy::print_stdout)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use grusmi_abi::device::Manifest;
use grusmi_devices::{Fetch, Fetched, HttpDriver, http_manifest};
use grusmi_egress::{EgressError, EgressSlot, HttpsClient, Refusal, cause, https_client};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use http_body_util::BodyExt;
use tokio::net::UnixStream;
use tokio::time::timeout;
use url::Url;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Http {
    egress: EgressSlot,
    driver: RwLock<Option<Arc<HttpDriver>>>,
}

struct Session {
    timeout: Duration,
    client: HttpsClient,
}

fn permanent(reason: impl Into<String>) -> DriverError {
    DriverError::Permanent {
        reason: reason.into(),
    }
}

fn timeout_of(settings: &BTreeMap<String, String>) -> Result<Duration, DriverError> {
    let Some(text) = settings.get("timeout_secs") else {
        return Ok(DEFAULT_TIMEOUT);
    };
    text.trim()
        .parse()
        .ok()
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .ok_or_else(|| permanent("the setting `timeout_secs` is not a number of seconds"))
}

impl Http {
    pub fn new(egress: UnixStream) -> Http {
        Http {
            egress: EgressSlot::new(egress),
            driver: RwLock::default(),
        }
    }

    fn configured(&self) -> Result<Arc<HttpDriver>, DriverError> {
        self.driver
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| permanent("the driver is not configured"))
    }

    async fn prepare(&self, settings: &BTreeMap<String, String>) -> Result<(), DriverError> {
        let timeout = timeout_of(settings)?;
        let egress = self.egress.open().await.map_err(permanent)?;
        let roots = settings.get("ca_file").map(Path::new);
        let client = https_client(egress, roots).map_err(permanent)?;
        let hosts = settings
            .get("hosts")
            .into_iter()
            .flat_map(|hosts| hosts.split(','));
        let driver = HttpDriver::with_fetch(hosts, Arc::new(Session { timeout, client }))
            .map_err(permanent)?;
        *self.driver.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(driver));
        Ok(())
    }
}

impl Session {
    async fn get(&self, destination: &Url, limit: usize) -> Result<Fetched, DriverError> {
        let url = destination
            .as_str()
            .parse()
            .map_err(|error| permanent(format!("invalid url: {error}")))?;
        let response = self
            .client
            .get(url)
            .await
            .map_err(|error| match cause(&*error) {
                Some(EgressError::Refused(Refusal::NotListed | Refusal::Private)) => {
                    HttpDriver::refused(destination.host_str().unwrap_or_default())
                }
                _ => permanent(format!("request failed: {error}")),
            })?;
        let status = response.status();
        let mut answer = Fetched {
            status: status.as_u16(),
            body: Vec::new(),
        };
        let mut body = response.into_body();
        while status.is_success() && answer.body.len() <= limit {
            let Some(frame) = body.frame().await else {
                break;
            };
            let frame =
                frame.map_err(|error| permanent(format!("cannot read the response: {error}")))?;
            if let Some(data) = frame.data_ref() {
                let room = limit + 1 - answer.body.len();
                answer.body.extend_from_slice(&data[..data.len().min(room)]);
            }
        }
        Ok(answer)
    }
}

impl Fetch for Session {
    fn fetch<'a>(&'a self, url: Url, limit: usize) -> BoxFuture<'a, Result<Fetched, DriverError>> {
        Box::pin(async move {
            timeout(self.timeout, self.get(&url, limit))
                .await
                .unwrap_or_else(|_| {
                    Err(permanent(format!(
                        "request failed: no answer in {} s",
                        self.timeout.as_secs()
                    )))
                })
        })
    }
}

impl Driver for Http {
    fn describe(&self) -> Manifest {
        http_manifest()
    }

    fn configure<'a>(
        &'a self,
        settings: &'a BTreeMap<String, String>,
        _secrets: &'a BTreeMap<String, Vec<u8>>,
    ) -> BoxFuture<'a, Result<(), DriverError>> {
        Box::pin(self.prepare(settings))
    }
}

impl DeviceDriver for Http {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move { self.configured()?.call(call).await })
    }

    fn look<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<Vec<u8>, DriverError>> {
        Box::pin(async move { self.configured()?.look(call).await })
    }
}
