use std::io;

use tokio::io::{AsyncRead, AsyncReadExt};

const CHUNK: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Whole(usize),
    Last(usize),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub bytes: Vec<u8>,
    pub cut: bool,
}

pub(crate) enum Interrupted {
    TooMuchOutput,
    Broken(io::Error),
}

impl Kept {
    fn add(&mut self, chunk: &[u8], keep: Keep) -> Result<(), Interrupted> {
        self.bytes.extend_from_slice(chunk);
        let (Keep::Whole(limit) | Keep::Last(limit)) = keep;
        let Some(extra) = self.bytes.len().checked_sub(limit).filter(|&n| n > 0) else {
            return Ok(());
        };
        self.cut = true;
        match keep {
            Keep::Whole(_) => {
                self.bytes.truncate(limit);
                Err(Interrupted::TooMuchOutput)
            }
            Keep::Last(_) => {
                self.bytes.drain(..extra);
                Ok(())
            }
        }
    }

    pub(crate) async fn fill(
        &mut self,
        mut pipe: impl AsyncRead + Unpin,
        keep: Keep,
    ) -> Result<(), Interrupted> {
        let mut chunk = [0; CHUNK];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) => return Ok(()),
                Ok(read) => self.add(&chunk[..read], keep)?,
                Err(error) => return Err(Interrupted::Broken(error)),
            }
        }
    }
}
