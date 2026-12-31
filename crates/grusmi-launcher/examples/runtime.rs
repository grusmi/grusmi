use std::error::Error;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream as Channel;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::sleep;

const PAUSE: Duration = Duration::from_millis(5);

async fn answer(line: String) -> String {
    sleep(PAUSE).await;
    eprintln!("echoing {line}");
    format!("echo {line}\n")
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn Error>> {
    let channel = Channel::from(io::stdin().as_fd().try_clone_to_owned()?);
    channel.set_nonblocking(true)?;
    let (reader, mut writer) = UnixStream::from_std(channel)?.into_split();
    let mut lines = BufReader::new(reader).lines();
    eprintln!("the runtime started");
    while let Some(line) = lines.next_line().await? {
        let reply = tokio::spawn(answer(line)).await?;
        writer.write_all(reply.as_bytes()).await?;
    }
    Ok(())
}
