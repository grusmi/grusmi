use std::any::Any;
use std::io::{self, Read};
use std::process::{Output, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, kill_process_group, test_kill_process_group, waitid,
};
use tokio::process::Child;
use tokio::sync::{oneshot, watch};
use tracing::warn;

use crate::boxes::{client, has_started, said, state_of};

const TIME_TO_START: Duration = Duration::from_secs(30);
const TIME_TO_DIE: Duration = Duration::from_secs(2);
const TIME_TO_ANSWER: Duration = Duration::from_secs(30);
const PAUSE: Duration = Duration::from_millis(20);
const FIRST_PAUSE_TO_REMOVE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE_TO_REMOVE: Duration = Duration::from_secs(15);

pub type Held = Box<dyn Any + Send>;

pub(crate) struct Cleaner {
    program: String,
    live: Arc<watch::Sender<usize>>,
}

impl Cleaner {
    pub(crate) fn new(program: &str) -> Cleaner {
        Cleaner {
            program: program.to_owned(),
            live: Arc::new(watch::Sender::new(0)),
        }
    }

    pub(crate) fn watch(&self, longest: Duration, held: Held) -> Live {
        self.live.send_modify(|count| *count += 1);
        Live {
            program: self.program.clone(),
            started: Instant::now(),
            longest,
            _held: held,
            _counted: Counted(Arc::clone(&self.live)),
        }
    }

    pub(crate) async fn idle(&self) {
        let _ = self.live.subscribe().wait_for(|count| *count == 0).await;
    }
}

struct Counted(Arc<watch::Sender<usize>>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

pub(crate) struct Live {
    program: String,
    started: Instant,
    longest: Duration,
    _held: Held,
    _counted: Counted,
}

impl Live {
    pub(crate) fn end(self, mut client: Child, name: String, told: Option<oneshot::Sender<()>>) {
        thread::spawn(move || {
            let tell = || {
                if let Some(told) = told {
                    let _ = told.send(());
                }
            };
            let is_over = self.stop(&mut client, &name);
            let removed = self.remove(&name);
            if is_over || removed.is_ok() {
                warn_of(&name, removed);
                drop(self);
                return tell();
            }
            tell();
            warn_of(&name, self.insist(&name));
        });
    }

    fn stop(&self, client: &mut Child, name: &str) -> bool {
        let id = client.id().and_then(|id| i32::try_from(id).ok());
        let Some(group) = id.and_then(Pid::from_raw) else {
            let status = client.try_wait().ok().flatten();
            return status.is_some_and(|status| status.code().is_some());
        };
        self.let_it_start(group, name);
        let _ = kill_process_group(group, Signal::KILL);
        within(TIME_TO_DIE, || {
            !matches!(client.try_wait(), Ok(None)) && test_kill_process_group(group).is_err()
        });
        false
    }

    fn insist(&self, name: &str) -> Result<(), String> {
        let mut pause = FIRST_PAUSE_TO_REMOVE;
        loop {
            thread::sleep(pause);
            let removed = self.remove(name);
            if removed.is_ok()
                || self.started.elapsed() > self.longest.saturating_add(TIME_TO_START)
            {
                return removed;
            }
            pause = (pause * 2).min(LONGEST_PAUSE_TO_REMOVE);
        }
    }

    fn let_it_start(&self, client: Pid, name: &str) {
        within(TIME_TO_START, || {
            has_ended(client)
                || self
                    .ask(&state_of(name), TIME_TO_START)
                    .is_ok_and(|state| has_started(&state))
        });
    }

    fn remove(&self, name: &str) -> Result<(), String> {
        let removal = ["rm", "--force", "--time=0", "--ignore", name];
        let output = self
            .ask(&removal, TIME_TO_ANSWER)
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(said(&output.stderr))
        }
    }

    fn ask(&self, arguments: &[&str], limit: Duration) -> io::Result<Output> {
        let mut asked = client(&self.program)
            .into_std()
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = asked.stdout.take().map(read_apart);
        let stderr = asked.stderr.take().map(read_apart);
        if !within(limit, || !matches!(asked.try_wait(), Ok(None))) {
            let _ = kill_process_group(Pid::from_child(&asked), Signal::KILL);
            let _ = asked.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "podman did not answer",
            ));
        }
        let whole = |output: Option<mpsc::Receiver<Vec<u8>>>| {
            output
                .and_then(|output| output.recv_timeout(TIME_TO_DIE).ok())
                .unwrap_or_default()
        };
        Ok(Output {
            status: asked.wait()?,
            stdout: whole(stdout),
            stderr: whole(stderr),
        })
    }
}

fn read_apart(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (whole, read) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        let _ = whole.send(bytes);
    });
    read
}

fn warn_of(name: &str, removed: Result<(), String>) {
    if let Err(problem) = removed {
        warn!(%name, %problem, "a box could not be removed");
    }
}

fn within(limit: Duration, mut holds: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if holds() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        thread::sleep(PAUSE);
    }
}

fn has_ended(client: Pid) -> bool {
    let look = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    !matches!(waitid(WaitId::Pid(client), look), Ok(None))
}
