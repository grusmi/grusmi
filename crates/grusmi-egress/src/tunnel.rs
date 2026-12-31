use std::future::poll_fn;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use h2::{Reason, RecvStream, SendStream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, sleep_until};

use crate::unread::{Claim, Ledger};

const CHUNK: usize = 16 * 1024;
const QUEUED_PIECES: u32 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Traffic {
    pub(crate) sent: u64,
    pub(crate) received: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ending {
    Closed,
    Cancelled,
    Failed,
    Idle,
    Stopped,
}

impl Ending {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Ending::Closed => "closed",
            Ending::Cancelled => "cancelled",
            Ending::Failed => "failed",
            Ending::Idle => "idle",
            Ending::Stopped => "stopped",
        }
    }
}

struct Progress {
    traffic: Traffic,
    last: Instant,
    broken: bool,
}

struct Meter(Mutex<Progress>);

impl Meter {
    fn new() -> Meter {
        Meter(Mutex::new(Progress {
            traffic: Traffic::default(),
            last: Instant::now(),
            broken: false,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Progress> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn count(&self, add: impl FnOnce(&mut Traffic)) {
        let mut progress = self.lock();
        add(&mut progress.traffic);
        progress.last = Instant::now();
    }

    async fn quiet_for(&self, idle: Duration) {
        loop {
            let last = self.lock().last;
            let Some(deadline) = last.checked_add(idle) else {
                return std::future::pending().await;
            };
            if deadline <= Instant::now() {
                return;
            }
            sleep_until(deadline).await;
        }
    }
}

pub(crate) struct Inlet {
    stream: RecvStream,
    claim: Claim,
    waiting: BytesMut,
    ended: bool,
}

impl Inlet {
    pub(crate) fn new(stream: RecvStream, ledger: &Ledger) -> Inlet {
        let claim = ledger.claim(stream.stream_id().as_u32());
        Inlet {
            stream,
            claim,
            waiting: BytesMut::new(),
            ended: false,
        }
    }

    pub(crate) async fn collect(&mut self) -> Ending {
        while !self.ended {
            match gather(&mut self.stream, &self.claim).await {
                Ok(gathered) => self.keep(gathered),
                Err(ending) => return ending,
            }
        }
        std::future::pending().await
    }

    fn keep(&mut self, gathered: Gathered) {
        self.waiting.extend_from_slice(&gathered.bytes);
        self.ended = gathered.ended;
    }
}

#[derive(Default)]
struct Gathered {
    bytes: BytesMut,
    ended: bool,
}

async fn gather(stream: &mut RecvStream, claim: &Claim) -> Result<Gathered, Ending> {
    poll_fn(|context| {
        let mut gathered = Gathered::default();
        loop {
            match stream.poll_data(context) {
                Poll::Ready(Some(Ok(bytes))) => gathered.bytes.extend_from_slice(&bytes),
                Poll::Ready(Some(Err(_))) => return Poll::Ready(Err(Ending::Cancelled)),
                Poll::Ready(None) => {
                    gathered.ended = true;
                    break;
                }
                Poll::Pending => break,
            }
        }
        claim.settle();
        if gathered.ended || !gathered.bytes.is_empty() {
            Poll::Ready(Ok(gathered))
        } else {
            Poll::Pending
        }
    })
    .await
}

async fn upload(
    mut inlet: Inlet,
    mut destination: OwnedWriteHalf,
    meter: &Meter,
) -> Result<(), Ending> {
    loop {
        tokio::select! {
            biased;
            gathered = gather(&mut inlet.stream, &inlet.claim), if !inlet.ended => {
                inlet.keep(gathered?);
            }
            written = destination.write(&inlet.waiting), if !inlet.waiting.is_empty() => {
                let Ok(written @ 1..) = written else {
                    meter.lock().broken = true;
                    return Ok(());
                };
                inlet.waiting.advance(written);
                meter.count(|traffic| traffic.sent += written as u64);
                inlet
                    .stream
                    .flow_control()
                    .release_capacity(written)
                    .map_err(|_| Ending::Cancelled)?;
            }
            else => break,
        }
    }
    let _ = destination.shutdown().await;
    Ok(())
}

struct Piece {
    bytes: Bytes,
    _slot: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Piece {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

struct Outbox {
    stream: SendStream<Bytes>,
    slots: Arc<Semaphore>,
}

impl Outbox {
    fn new(stream: SendStream<Bytes>) -> Outbox {
        Outbox {
            stream,
            slots: Arc::new(Semaphore::new(QUEUED_PIECES as usize)),
        }
    }

    async fn cancelled(&mut self) {
        let _ = poll_fn(|context| self.stream.poll_reset(context)).await;
    }

    async fn slots(&mut self, wanted: u32) -> Result<OwnedSemaphorePermit, Ending> {
        let slots = Arc::clone(&self.slots);
        tokio::select! {
            biased;
            () = self.cancelled() => Err(Ending::Cancelled),
            granted = slots.acquire_many_owned(wanted) => granted.map_err(|_| Ending::Cancelled),
        }
    }

    async fn capacity(&mut self, wanted: usize) -> Result<usize, Ending> {
        self.stream.reserve_capacity(wanted);
        let ready = self.stream.capacity();
        if ready > 0 {
            return Ok(ready.min(wanted));
        }
        match poll_fn(|context| self.stream.poll_capacity(context)).await {
            Some(Ok(granted)) => Ok(granted.min(wanted)),
            _ => Err(Ending::Cancelled),
        }
    }

    fn queue(
        &mut self,
        bytes: Bytes,
        slot: OwnedSemaphorePermit,
        last: bool,
    ) -> Result<(), Ending> {
        let piece = Bytes::from_owner(Piece { bytes, _slot: slot });
        self.stream
            .send_data(piece, last)
            .map_err(|_| Ending::Cancelled)
    }

    async fn send(&mut self, buffer: &mut BytesMut, meter: &Meter) -> Result<(), Ending> {
        while !buffer.is_empty() {
            let slot = self.slots(1).await?;
            let granted = self.capacity(buffer.len()).await?;
            self.queue(buffer.split_to(granted).freeze(), slot, false)?;
            meter.count(|traffic| traffic.received += granted as u64);
        }
        Ok(())
    }

    async fn finish(&mut self) -> Result<(), Ending> {
        let slot = self.slots(1).await?;
        self.queue(Bytes::new(), slot, true)
    }

    async fn delivered(&mut self) -> Result<(), Ending> {
        self.slots(QUEUED_PIECES).await.map(drop)
    }
}

async fn download(
    driver: &mut Outbox,
    mut destination: OwnedReadHalf,
    meter: &Meter,
) -> Result<(), Ending> {
    let mut buffer = BytesMut::new();
    loop {
        buffer.reserve(CHUNK);
        let read = tokio::select! {
            biased;
            () = driver.cancelled() => return Err(Ending::Cancelled),
            read = destination.read_buf(&mut buffer) => read.map_err(|_| Ending::Failed)?,
        };
        if read == 0 && meter.lock().broken {
            return Err(Ending::Failed);
        }
        if read == 0 {
            return driver.finish().await;
        }
        driver.send(&mut buffer, meter).await?;
    }
}

async fn transfer(
    inlet: Inlet,
    driver: &mut Outbox,
    destination: TcpStream,
    meter: &Meter,
) -> Ending {
    let (reader, writer) = destination.into_split();
    let uploaded = Notify::new();
    let both = tokio::try_join!(
        async {
            upload(inlet, writer, meter).await?;
            uploaded.notify_one();
            Ok(())
        },
        async {
            download(driver, reader, meter).await?;
            tokio::select! {
                biased;
                () = uploaded.notified() => Ok(()),
                () = driver.cancelled() => Err(Ending::Cancelled),
            }
        },
    );
    let ended = match both {
        Ok(_) if meter.lock().broken => Ending::Failed,
        Ok(_) => Ending::Closed,
        Err(ended) => ended,
    };
    match ended {
        Ending::Failed => driver.delivered().await.err().unwrap_or(Ending::Failed),
        ended => ended,
    }
}

pub(crate) async fn copy(
    inlet: Inlet,
    response: SendStream<Bytes>,
    destination: TcpStream,
    idle: Duration,
    stopped: impl Future<Output = ()>,
) -> (Traffic, Ending) {
    let meter = Meter::new();
    let mut driver = Outbox::new(response);
    let ended = tokio::select! {
        biased;
        () = stopped => Ending::Stopped,
        ended = transfer(inlet, &mut driver, destination, &meter) => ended,
        () = meter.quiet_for(idle) => Ending::Idle,
    };
    if matches!(ended, Ending::Failed | Ending::Idle) {
        driver.stream.send_reset(Reason::CONNECT_ERROR);
    }
    let traffic = meter.lock().traffic;
    (traffic, ended)
}
