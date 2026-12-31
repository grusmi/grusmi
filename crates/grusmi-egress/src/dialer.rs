use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::{Instant, sleep_until};

use crate::network::Network;

const LOG_WINDOW: Duration = Duration::from_secs(60);
const LOGGED_REFUSALS: usize = 10;
const LOGGED_TUNNELS: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quotas {
    pub lookups: usize,
    pub node_lookups: usize,
    pub burst: u32,
    pub pace: Duration,
}

impl Default for Quotas {
    fn default() -> Quotas {
        Quotas {
            lookups: 64,
            node_lookups: 4,
            burst: 64,
            pace: Duration::from_millis(125),
        }
    }
}

type Answer = Option<Vec<IpAddr>>;
type Flights = Arc<Mutex<HashMap<String, watch::Receiver<Answer>>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct LineLimit {
    limit: usize,
    recent: VecDeque<Instant>,
    suppressed: u64,
}

impl LineLimit {
    fn new(limit: usize) -> Mutex<LineLimit> {
        Mutex::new(LineLimit {
            limit,
            recent: VecDeque::new(),
            suppressed: 0,
        })
    }

    pub(crate) fn admit(&mut self, now: Instant) -> Option<u64> {
        self.recent
            .retain(|logged| now.duration_since(*logged) < LOG_WINDOW);
        if self.recent.len() >= self.limit {
            self.suppressed += 1;
            return None;
        }
        self.recent.push_back(now);
        Some(self.take_suppressed())
    }

    pub(crate) fn take_suppressed(&mut self) -> u64 {
        std::mem::take(&mut self.suppressed)
    }
}

struct Pace {
    due: Instant,
    slack: Duration,
    step: Duration,
}

impl Pace {
    fn new(quotas: &Quotas) -> Pace {
        Pace {
            due: Instant::now(),
            slack: quotas.pace.saturating_mul(quotas.burst.saturating_sub(1)),
            step: quotas.pace,
        }
    }

    fn take(&mut self, now: Instant) -> Result<(), Instant> {
        let due = self.due.max(now);
        if due.duration_since(now) > self.slack {
            return Err(due - self.slack);
        }
        self.due = due + self.step;
        Ok(())
    }
}

pub(crate) struct Budget {
    lookups: Arc<Semaphore>,
    turns: tokio::sync::Mutex<Pace>,
    refusals: Mutex<LineLimit>,
    tunnels: Mutex<LineLimit>,
}

impl Budget {
    fn new(quotas: &Quotas) -> Budget {
        Budget {
            lookups: Arc::new(Semaphore::new(quotas.node_lookups)),
            turns: tokio::sync::Mutex::new(Pace::new(quotas)),
            refusals: LineLimit::new(LOGGED_REFUSALS),
            tunnels: LineLimit::new(LOGGED_TUNNELS),
        }
    }

    pub(crate) fn refusals(&self) -> MutexGuard<'_, LineLimit> {
        lock(&self.refusals)
    }

    pub(crate) fn tunnels(&self) -> MutexGuard<'_, LineLimit> {
        lock(&self.tunnels)
    }
}

struct Flight {
    name: String,
    flights: Flights,
    _permits: [OwnedSemaphorePermit; 2],
}

impl Drop for Flight {
    fn drop(&mut self) {
        lock(&self.flights).remove(&self.name);
    }
}

pub struct Dialer {
    network: Arc<dyn Network>,
    quotas: Quotas,
    lookups: Arc<Semaphore>,
    flights: Flights,
    nodes: Mutex<HashMap<String, Arc<Budget>>>,
}

impl Dialer {
    pub fn new(network: Arc<dyn Network>) -> Arc<Dialer> {
        Dialer::with(network, Quotas::default())
    }

    pub fn with(network: Arc<dyn Network>, quotas: Quotas) -> Arc<Dialer> {
        Arc::new(Dialer {
            network,
            quotas,
            lookups: Arc::new(Semaphore::new(quotas.lookups)),
            flights: Flights::default(),
            nodes: Mutex::default(),
        })
    }

    pub(crate) fn budget(&self, node: &str) -> Arc<Budget> {
        let mut nodes = lock(&self.nodes);
        if let Some(budget) = nodes.get(node) {
            return Arc::clone(budget);
        }
        let budget = Arc::new(Budget::new(&self.quotas));
        nodes.insert(node.to_owned(), Arc::clone(&budget));
        budget
    }

    fn in_flight(&self, name: &str) -> Option<watch::Receiver<Answer>> {
        lock(&self.flights).get(name).cloned()
    }

    async fn take_off(&self, node: &str, name: &str) -> Option<watch::Receiver<Answer>> {
        let own = Arc::clone(&self.budget(node).lookups);
        let own = own.acquire_owned().await.ok()?;
        let shared = Arc::clone(&self.lookups).acquire_owned().await.ok()?;
        let mut flights = lock(&self.flights);
        if let Some(flight) = flights.get(name) {
            return Some(flight.clone());
        }
        let (landed, answer) = watch::channel(None);
        flights.insert(name.to_owned(), answer.clone());
        let network = Arc::clone(&self.network);
        let flight = Flight {
            name: name.to_owned(),
            flights: Arc::clone(&self.flights),
            _permits: [own, shared],
        };
        tokio::spawn(async move {
            let addresses = network.resolve(&flight.name).await.unwrap_or_default();
            drop(flight);
            landed.send_replace(Some(addresses));
        });
        Some(answer)
    }

    pub async fn resolve(&self, node: &str, name: &str) -> Vec<IpAddr> {
        let flight = match self.in_flight(name) {
            Some(flight) => Some(flight),
            None => self.take_off(node, name).await,
        };
        let Some(mut flight) = flight else {
            return Vec::new();
        };
        match flight.wait_for(Option::is_some).await {
            Ok(answer) => answer.clone().unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    pub async fn turn(&self, node: &str) {
        let budget = self.budget(node);
        let mut pace = budget.turns.lock().await;
        while let Err(due) = pace.take(Instant::now()) {
            sleep_until(due).await;
        }
    }

    pub(crate) async fn connect(&self, address: SocketAddr) -> std::io::Result<TcpStream> {
        self.network.connect(address).await
    }
}
