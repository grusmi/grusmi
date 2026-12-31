use std::collections::BTreeMap;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

const PREFACE_BYTES: usize = 24;
const HEADER_BYTES: usize = 9;
const DATA: u8 = 0;
const READ_BYTES: usize = 4 * 1024;
const FRAME_COST: usize = 512;
const STREAM_COST: usize = 128 * 1024;
const CONNECTION_COST: usize = 512 * 1024;

#[derive(Default)]
struct Unread {
    frames: usize,
    claimed: bool,
}

#[derive(Default)]
struct Counts {
    streams: BTreeMap<u32, Unread>,
    newest: u32,
    reader: Option<Waker>,
}

impl Counts {
    fn arrived(&mut self, stream: u32) {
        if stream > self.newest || self.streams.contains_key(&stream) {
            self.streams.entry(stream).or_default().frames += 1;
        }
    }

    fn is_full(&self) -> bool {
        let costs = self.streams.values().map(|unread| unread.frames);
        let (largest, total) = costs.fold((0, 0), |(largest, total), frames| {
            (frames.max(largest), total + frames)
        });
        largest * FRAME_COST >= STREAM_COST || total * FRAME_COST >= CONNECTION_COST
    }

    fn resume(&mut self) {
        if !self.is_full()
            && let Some(reader) = self.reader.take()
        {
            reader.wake();
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Ledger(Arc<Mutex<Counts>>);

impl Ledger {
    fn lock(&self) -> MutexGuard<'_, Counts> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn claim(&self, stream: u32) -> Claim {
        let mut counts = self.lock();
        counts.newest = counts.newest.max(stream);
        counts.streams.entry(stream).or_default().claimed = true;
        Claim {
            ledger: self.clone(),
            stream,
        }
    }

    pub(crate) fn forget_unclaimed(&self) {
        let mut counts = self.lock();
        counts.streams.retain(|_, unread| unread.claimed);
        counts.resume();
    }
}

pub(crate) struct Claim {
    ledger: Ledger,
    stream: u32,
}

impl Claim {
    pub(crate) fn settle(&self) {
        let mut counts = self.ledger.lock();
        if let Some(unread) = counts.streams.get_mut(&self.stream) {
            unread.frames = 0;
        }
        counts.resume();
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut counts = self.ledger.lock();
        counts.streams.remove(&self.stream);
        counts.resume();
    }
}

struct Frames {
    skipping: usize,
    header: [u8; HEADER_BYTES],
    filled: usize,
}

impl Frames {
    fn new() -> Frames {
        Frames {
            skipping: PREFACE_BYTES,
            header: [0; HEADER_BYTES],
            filled: 0,
        }
    }

    fn read(&mut self, mut bytes: &[u8], mut on_data: impl FnMut(u32)) {
        while !bytes.is_empty() {
            let skipped = self.skipping.min(bytes.len());
            self.skipping -= skipped;
            bytes = &bytes[skipped..];
            let taken = (HEADER_BYTES - self.filled).min(bytes.len());
            self.header[self.filled..self.filled + taken].copy_from_slice(&bytes[..taken]);
            self.filled += taken;
            bytes = &bytes[taken..];
            if self.filled == HEADER_BYTES {
                let [a, b, c, kind, _flags, stream @ ..] = self.header;
                self.filled = 0;
                self.skipping = u32::from_be_bytes([0, a, b, c]) as usize;
                if kind == DATA {
                    on_data(u32::from_be_bytes(stream) & (u32::MAX >> 1));
                }
            }
        }
    }
}

pub(crate) struct Counted<S> {
    inner: S,
    frames: Frames,
    ledger: Ledger,
}

impl<S> Counted<S> {
    pub(crate) fn new(inner: S, ledger: Ledger) -> Counted<S> {
        Counted {
            inner,
            frames: Frames::new(),
            ledger,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        {
            let mut counts = this.ledger.lock();
            if counts.is_full() {
                counts.reader = Some(context.waker().clone());
                return Poll::Pending;
            }
        }
        let room = buffer.remaining().min(READ_BYTES);
        let mut chunk = ReadBuf::new(buffer.initialize_unfilled_to(room));
        ready!(Pin::new(&mut this.inner).poll_read(context, &mut chunk))?;
        let read = chunk.filled().len();
        let mut counts = this.ledger.lock();
        this.frames
            .read(chunk.filled(), |stream| counts.arrived(stream));
        drop(counts);
        buffer.advance(read);
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(context, bytes)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        slices: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(context, slices)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::Wake;

    use tokio::io::{AsyncWriteExt, DuplexStream, duplex};

    use super::*;

    const MOST_IN_A_STREAM: usize = STREAM_COST / FRAME_COST;
    const MOST_IN_A_CONNECTION: usize = CONNECTION_COST / FRAME_COST;
    const FRAME: usize = HEADER_BYTES + 1;
    const FRAMES_IN_A_READ: usize = READ_BYTES / FRAME + 1;

    #[derive(Default)]
    struct Alarm(AtomicBool);

    impl Wake for Alarm {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn read_once(counted: &mut Counted<DuplexStream>, waker: &Waker) -> Option<usize> {
        let mut bytes = vec![0; 64 * 1024];
        let mut buffer = ReadBuf::new(&mut bytes);
        let mut context = Context::from_waker(waker);
        match Pin::new(counted).poll_read(&mut context, &mut buffer) {
            Poll::Ready(read) => {
                read.unwrap();
                Some(buffer.filled().len())
            }
            Poll::Pending => None,
        }
    }

    fn one_byte(stream: u32) -> Vec<u8> {
        [&[0, 0, 1, DATA, 0][..], &stream.to_be_bytes(), b"x"].concat()
    }

    async fn counted(streams: impl Iterator<Item = u32>) -> (Counted<DuplexStream>, Ledger) {
        let (mut driver, daemon) = duplex(1024 * 1024);
        let ledger = Ledger::default();
        driver.write_all(&[b'p'; PREFACE_BYTES]).await.unwrap();
        for stream in streams {
            driver.write_all(&one_byte(stream)).await.unwrap();
        }
        (Counted::new(daemon, ledger.clone()), ledger)
    }

    fn read_until_it_pauses(counted: &mut Counted<DuplexStream>) -> usize {
        let read: usize = std::iter::from_fn(|| read_once(counted, Waker::noop())).sum();
        read.saturating_sub(PREFACE_BYTES) / FRAME
    }

    #[tokio::test]
    async fn one_stream_leaves_few_frames_unread() {
        let (mut counted, ledger) = counted(std::iter::repeat_n(1, 10_000)).await;
        let claim = ledger.claim(1);
        for _ in 0..4 {
            let read = read_until_it_pauses(&mut counted);
            assert!(
                (MOST_IN_A_STREAM..=MOST_IN_A_STREAM + FRAMES_IN_A_READ).contains(&read),
                "{read}"
            );
            claim.settle();
        }
    }

    #[tokio::test]
    async fn many_streams_share_the_limit_of_the_connection() {
        let ids = (0..10_000).map(|index| 1 + 2 * (index % 16));
        let (mut counted, ledger) = counted(ids).await;
        let claims: Vec<Claim> = (0..16).map(|index| ledger.claim(1 + 2 * index)).collect();
        let read = read_until_it_pauses(&mut counted);
        assert!(
            (MOST_IN_A_CONNECTION..=MOST_IN_A_CONNECTION + FRAMES_IN_A_READ).contains(&read),
            "{read}"
        );
        drop(claims);
        assert!(read_until_it_pauses(&mut counted) > 0);
    }

    #[tokio::test]
    async fn a_paused_connection_wakes_up_when_its_streams_are_read() {
        let (mut counted, ledger) = counted(std::iter::repeat_n(1, 10_000)).await;
        let claim = ledger.claim(1);
        read_until_it_pauses(&mut counted);
        let alarm = Arc::new(Alarm::default());
        let waker = Waker::from(Arc::clone(&alarm));
        assert_eq!(read_once(&mut counted, &waker), None);
        assert!(!alarm.0.load(Ordering::SeqCst));
        claim.settle();
        assert!(alarm.0.load(Ordering::SeqCst));
        assert!(read_once(&mut counted, &waker).is_some());
    }

    #[tokio::test]
    async fn frames_that_nobody_will_read_do_not_count() {
        let (mut counted, ledger) = counted(std::iter::repeat_n(1, 5_000)).await;
        drop(ledger.claim(1));
        assert_eq!(read_until_it_pauses(&mut counted), 5_000);

        let (mut counted, ledger) = self::counted(std::iter::repeat_n(3, 5_000)).await;
        assert!(read_until_it_pauses(&mut counted) < 5_000);
        ledger.forget_unclaimed();
        assert!(read_until_it_pauses(&mut counted) > 0);
    }

    #[test]
    fn a_header_split_between_reads_is_still_a_header() {
        let mut bytes = vec![b'p'; PREFACE_BYTES];
        bytes.extend([0, 0, 0, 4, 0, 0, 0, 0, 0]);
        bytes.extend(one_byte(0x8000_0001));
        bytes.extend(one_byte(7));
        for size in 1..bytes.len() {
            let mut frames = Frames::new();
            let mut seen = Vec::new();
            for piece in bytes.chunks(size) {
                frames.read(piece, |stream| seen.push(stream));
            }
            assert_eq!(seen, [1, 7], "{size}");
        }
    }
}
