use std::error::Error;
use std::io;
use std::net::SocketAddr;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream as Channel;
use std::path::Path;

use grusmi_egress::{Egress, HttpsClient, cause, https_client};
use http_body_util::BodyExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};

type Failure = Box<dyn Error + Send + Sync>;

async fn fetch(client: &HttpsClient, url: &str) -> Result<String, Failure> {
    let response = client.get(url.parse()?).await?;
    let status = response.status().as_u16();
    let body = response.into_body().collect().await?.to_bytes();
    println!("a library prints {} bytes", body.len());
    Ok(format!("{status} {}", body.len()))
}

async fn connect(address: &str) -> Result<String, Failure> {
    TcpStream::connect(address.parse::<SocketAddr>()?).await?;
    Ok("connected".to_owned())
}

fn explain(error: &(dyn Error + 'static)) -> String {
    if let Some(found) = cause(error) {
        return found.to_string();
    }
    let mut text = error.to_string();
    let mut next = error.source();
    while let Some(error) = next {
        text = format!("{text}: {error}");
        next = error.source();
    }
    text
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Failure> {
    let egress = Egress::over(Egress::from_stdout()?).await?;
    let channel = Channel::from(io::stdin().as_fd().try_clone_to_owned()?);
    channel.set_nonblocking(true)?;
    let (reader, mut writer) = UnixStream::from_std(channel)?.into_split();
    let mut lines = BufReader::new(reader).lines();
    let mut client = https_client(egress.clone(), None)?;
    while let Some(line) = lines.next_line().await? {
        let answer = match line.split_once(' ') {
            Some(("roots", path)) => https_client(egress.clone(), Some(Path::new(path)))
                .map(|trusting| {
                    client = trusting;
                    "trusted".to_owned()
                })
                .map_err(Failure::from),
            Some(("direct", address)) => connect(address).await,
            _ => fetch(&client, &line).await,
        };
        let answer = answer.unwrap_or_else(|error| format!("error: {}", explain(&*error)));
        writer.write_all(format!("{answer}\n").as_bytes()).await?;
    }
    Ok(())
}
