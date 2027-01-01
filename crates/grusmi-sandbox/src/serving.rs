use std::io;
use std::process::ExitStatus;
use std::time::Duration;

use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{oneshot, watch};
use tokio::time::{sleep, timeout};

use crate::boxes::{BoxError, BoxSpec, Boxes, CODES_OF_PODMAN, Running, is_started};
use crate::cleaning::Held;
use crate::output::Kept;

const TIME_TO_LEAVE: Duration = Duration::from_secs(2);
const TIME_TO_FINISH_SPEAKING: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Exited { code: Option<i32>, errors: Kept },
    NotStarted { errors: Kept },
    TooOld,
}

#[derive(Clone, Debug)]
pub struct Epitaph(watch::Receiver<Option<End>>);

impl Epitaph {
    pub async fn read(&self, patience: Duration) -> Option<End> {
        let mut written = self.0.clone();
        let end = timeout(patience, written.wait_for(Option::is_some)).await;
        end.ok()?.ok()?.clone()
    }
}

pub struct Serving {
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub held: Box<dyn Send>,
    pub epitaph: Epitaph,
}

struct Keeper {
    program: String,
    spec: BoxSpec,
    running: Running,
    asked_to_leave: oneshot::Receiver<()>,
    told: watch::Sender<Option<End>>,
}

impl Keeper {
    async fn end(&mut self) -> Option<io::Result<ExitStatus>> {
        tokio::select! {
            status = self.running.wait() => return Some(status),
            _ = &mut self.asked_to_leave => {}
            () = sleep(self.spec.time) => return None,
        }
        timeout(TIME_TO_LEAVE, self.running.wait()).await.ok()
    }

    async fn keep(mut self, stderr: ChildStderr) {
        let keep = self.spec.stderr;
        let speaking = tokio::spawn(async move {
            let mut errors = Kept::default();
            let _ = errors.fill(stderr, keep).await;
            errors
        });
        let status = self.end().await;
        let end = match status {
            None => End::TooOld,
            Some(status) => {
                let code = status.ok().and_then(|status| status.code());
                let errors = timeout(TIME_TO_FINISH_SPEAKING, speaking).await;
                let errors = errors.ok().and_then(Result::ok).unwrap_or_default();
                let is_of_podman = code.is_some_and(|code| CODES_OF_PODMAN.contains(&code));
                if is_of_podman && !is_started(&self.program, &self.running.name).await {
                    End::NotStarted { errors }
                } else {
                    End::Exited { code, errors }
                }
            }
        };
        self.told.send_replace(Some(end));
        self.running.remove().await;
    }
}

impl Boxes {
    pub fn serve(&self, spec: &BoxSpec, held: Held) -> Result<Serving, BoxError> {
        let (running, stdin, stdout, stderr) = self.start(spec, held)?;
        let (leave, asked_to_leave) = oneshot::channel::<()>();
        let (told, written) = watch::channel(None);
        let keeper = Keeper {
            program: self.program().to_owned(),
            spec: spec.clone(),
            running,
            asked_to_leave,
            told,
        };
        tokio::spawn(keeper.keep(stderr));
        Ok(Serving {
            stdin,
            stdout,
            held: Box::new(leave),
            epitaph: Epitaph(written),
        })
    }
}
