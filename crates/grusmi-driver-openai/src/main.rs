use std::process::ExitCode;

use grusmi_driver_openai::Provider;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    grusmi_driver_llm::run::<Provider>().await
}
