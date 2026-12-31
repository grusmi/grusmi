use std::path::Path;
use std::time::Duration;

use grusmi_abi::control::{Call, Request, ServerLine};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;

async fn first_line(socket: &Path) -> std::io::Result<String> {
    let mut stream = UnixStream::connect(socket).await?;
    let call = Call::Ps;
    let request = Request { id: 1, call }.to_line();
    let _ = stream.write_all(format!("{request}\n").as_bytes()).await;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await?;
    Ok(line)
}

pub async fn check_socket(socket: &Path, patience: Duration) -> Result<(), String> {
    let shown = socket.display();
    let line = timeout(patience, first_line(socket))
        .await
        .map_err(|_| format!("the daemon at `{shown}` does not answer"))?
        .map_err(|error| format!("cannot reach `{shown}`: {error}"))?;
    match ServerLine::parse(line.trim_end()) {
        Ok(ServerLine::Response(_)) => Ok(()),
        _ => Err(format!("what answers at `{shown}` is not grusmid")),
    }
}
