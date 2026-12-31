use std::env;
use std::process::ExitCode;

use grusmi_proto::v1::kernel_client::KernelClient;
use grusmi_proto::v1::{DescribeRequest, EventsRequest, LaunchRequest, StatusRequest, WaitRequest};
use tonic::Status;

fn job(text: &str) -> Result<u64, Status> {
    text.parse()
        .map_err(|_| Status::invalid_argument("the job must be a number"))
}

async fn call(socket: &str, words: &[&str]) -> Result<String, Status> {
    let mut client = KernelClient::connect(format!("unix://{socket}"))
        .await
        .map_err(|error| Status::unavailable(format!("{error:?}")))?;
    match words {
        ["launch", program, request_id, arguments @ ..] => {
            let program = (*program).to_owned();
            let described = client
                .describe(DescribeRequest {
                    program: program.clone(),
                })
                .await?;
            let request = LaunchRequest {
                program,
                digest: described.into_inner().digest,
                request_id: (*request_id).to_owned(),
                arguments_json: arguments
                    .iter()
                    .filter_map(|argument| argument.split_once('='))
                    .map(|(name, value)| (name.to_owned(), format!("{value:?}")))
                    .collect(),
                ..LaunchRequest::default()
            };
            let launched = client.launch(request).await?;
            Ok(launched.into_inner().job.to_string())
        }
        ["status", number] => {
            let request = StatusRequest { job: job(number)? };
            let standing = client.status(request).await?;
            Ok(standing.into_inner().state().as_str_name().to_owned())
        }
        ["wait", number] => {
            let request = WaitRequest { job: job(number)? };
            let ended = client.wait(request).await?.into_inner();
            Ok(format!(
                "{} {}{}",
                ended.state().as_str_name(),
                ended.output_json,
                ended.failure
            ))
        }
        ["subscribe", count] => {
            let mut open = Vec::new();
            for _ in 0..job(count)? {
                match client.events(EventsRequest { job: None }).await {
                    Ok(events) => open.push(events),
                    Err(status) => return Ok(format!("{} open, {:?}", open.len(), status.code())),
                }
            }
            Ok(format!("{} open", open.len()))
        }
        _ => Err(Status::invalid_argument(
            "usage: api <socket> launch <program> <request-id> [name=value]... | status <job> | wait <job> | subscribe <count>",
        )),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let given: Vec<String> = env::args().skip(1).collect();
    let words: Vec<&str> = given.iter().map(String::as_str).collect();
    let (socket, words) = words.split_first().unwrap_or((&"", &[]));
    match call(socket, words).await {
        Ok(answer) => {
            println!("{answer}");
            ExitCode::SUCCESS
        }
        Err(status) => {
            println!("{:?}: {}", status.code(), status.message());
            ExitCode::FAILURE
        }
    }
}
