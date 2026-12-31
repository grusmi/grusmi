use std::process::ExitCode;

use grusmi_driver_gemini::Provider;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    grusmi_driver_llm::run::<Provider>().await
}
