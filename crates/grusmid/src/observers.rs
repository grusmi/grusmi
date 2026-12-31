use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use grusmi_abi::control::{Client, JobEvent, JobSummary};
use grusmi_abi::{JobId, LineTable};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::sync::oneshot;

pub const OBSERVER_QUEUE: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    Event(JobEvent),
    Finished(Box<JobSummary>),
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    Event(JobEvent),
    Finished(Box<JobSummary>),
}

impl From<Option<Observed>> for Next {
    fn from(observed: Option<Observed>) -> Next {
        match observed {
            Some(Observed::Event(event)) => Next::Event(event),
            Some(Observed::Finished(summary)) => Next::Finished(summary),
            None => Next::Stopped,
        }
    }
}

pub struct Attached {
    pub line_table: LineTable,
    pub events: Receiver<JobEvent>,
    pub done: oneshot::Receiver<JobSummary>,
    ended: Option<Next>,
}

impl Attached {
    pub async fn next(&mut self) -> Next {
        poll_fn(|context| self.poll_next(context)).await
    }

    pub fn poll_next(&mut self, context: &mut Context<'_>) -> Poll<Next> {
        if self.ended.is_none() {
            if let Poll::Ready(Some(event)) = self.events.poll_recv(context) {
                return Poll::Ready(Next::Event(event));
            }
            self.ended = Some(match ready!(Pin::new(&mut self.done).poll(context)) {
                Ok(summary) => Next::Finished(Box::new(summary)),
                Err(_) => Next::Stopped,
            });
        }
        if let Ok(event) = self.events.try_recv() {
            return Poll::Ready(Next::Event(event));
        }
        Poll::Ready(self.ended.replace(Next::Stopped).unwrap_or(Next::Stopped))
    }
}

struct Watcher {
    events: Sender<JobEvent>,
    done: oneshot::Sender<JobSummary>,
}

#[derive(Default)]
pub struct JobObservers {
    watchers: BTreeMap<JobId, Vec<Watcher>>,
    waiters: BTreeMap<JobId, Vec<oneshot::Sender<JobSummary>>>,
    subscribers: Vec<(Client, Sender<Observed>)>,
}

impl JobObservers {
    pub fn wait(&mut self, job: JobId) -> oneshot::Receiver<JobSummary> {
        let (done, ended) = oneshot::channel();
        let waiters = self.waiters.entry(job).or_default();
        waiters.retain(|waiter| !waiter.is_closed());
        waiters.push(done);
        ended
    }

    pub fn observe(
        &mut self,
        job: JobId,
        past: Vec<JobEvent>,
        summary: Option<JobSummary>,
    ) -> Attached {
        let (done, ended) = oneshot::channel();
        let (events, received) = mpsc::channel(past.len() + OBSERVER_QUEUE);
        for event in past {
            let _ = events.try_send(event);
        }
        match summary {
            Some(summary) => {
                let _ = done.send(summary);
            }
            None => {
                let watchers = self.watchers.entry(job).or_default();
                watchers.retain(|watcher| !watcher.events.is_closed());
                watchers.push(Watcher { events, done });
            }
        }
        Attached {
            line_table: LineTable::default(),
            events: received,
            done: ended,
            ended: None,
        }
    }

    pub fn subscribe(&mut self, client: Client) -> Receiver<Observed> {
        let (observed, received) = mpsc::channel(OBSERVER_QUEUE);
        self.subscribers.retain(|(_, sender)| !sender.is_closed());
        self.subscribers.push((client, observed));
        received
    }

    fn publish(&mut self, owner: Option<&Client>, observed: &Observed) {
        self.subscribers.retain(|(client, sender)| {
            if owner.is_some_and(|owner| owner.is_same_owner(client)) {
                sender.try_send(observed.clone()).is_ok()
            } else {
                !sender.is_closed()
            }
        });
    }

    pub fn forward(&mut self, event: &JobEvent, owner: Option<&Client>) {
        if let Some(watchers) = self.watchers.get_mut(&event.job()) {
            watchers.retain(|watcher| watcher.events.try_send(event.clone()).is_ok());
        }
        self.publish(owner, &Observed::Event(event.clone()));
    }

    pub fn settle(&mut self, summary: &JobSummary, owner: Option<&Client>) {
        let watching = self.watchers.remove(&summary.job).unwrap_or_default();
        let waiting = self.waiters.remove(&summary.job).unwrap_or_default();
        for done in watching
            .into_iter()
            .map(|watcher| watcher.done)
            .chain(waiting)
        {
            let _ = done.send(summary.clone());
        }
        let without_output = JobSummary {
            output: None,
            value: None,
            ..summary.clone()
        };
        self.publish(owner, &Observed::Finished(Box::new(without_output)));
    }

    pub fn subscribers(&self) -> usize {
        self.subscribers.len()
    }

    pub fn watchers(&self, job: JobId) -> usize {
        self.watchers.get(&job).map_or(0, Vec::len)
    }

    pub fn waiters(&self, job: JobId) -> usize {
        self.waiters.get(&job).map_or(0, Vec::len)
    }
}
