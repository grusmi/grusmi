use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use grusmi_hal::{CoreEvent, CoreStream, DriverError};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_stream::Stream;

const QUEUED_EVENTS: usize = 32;

pub type Produced = Result<CoreEvent, DriverError>;

struct Production {
    events: mpsc::Receiver<Produced>,
    task: JoinHandle<()>,
}

impl Stream for Production {
    type Item = Produced;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Produced>> {
        self.events.poll_recv(context)
    }
}

impl Drop for Production {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn produce<F>(work: impl FnOnce(mpsc::Sender<Produced>) -> F) -> CoreStream
where
    F: Future<Output = Result<(), DriverError>> + Send + 'static,
{
    let (sender, events) = mpsc::channel(QUEUED_EVENTS);
    let work = work(sender.clone());
    let task = tokio::spawn(async move {
        if let Err(error) = work.await {
            let _ = sender.send(Err(error)).await;
        }
    });
    Box::pin(Production { events, task })
}
