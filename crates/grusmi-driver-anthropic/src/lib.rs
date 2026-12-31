mod answer;
mod wire;

use grusmi_abi::{CpuError, CpuRequest};
use grusmi_driver::redact::Redactor;
use grusmi_driver_llm::echo::Origin;
use grusmi_driver_llm::{Outgoing, RemoteModel, Settings};
use http::{HeaderName, HeaderValue};

const LONGEST_NAME: usize = 128;

pub use answer::Reply;
pub use grusmi_driver_llm::names::Names;
pub use wire::request_body;

const API_KEY: HeaderName = HeaderName::from_static("x-api-key");
const VERSION: HeaderName = HeaderName::from_static("anthropic-version");
const BETA: HeaderName = HeaderName::from_static("anthropic-beta");
const CURRENT_VERSION: HeaderValue = HeaderValue::from_static("2026-10-21");
const BINDING_CONTROLS: HeaderValue =
    HeaderValue::from_static("thinking-binding-controls-2026-08-01");

pub struct Messages {
    origin: Origin,
}

impl grusmi_driver_llm::Provider for Messages {
    const NAME: &'static str = "anthropic";
    const ROUTE: &'static str = "messages";
    type Answer = Reply;

    fn configure(_base_url: &str, model: &str, _settings: &Settings) -> Result<Self, String> {
        Ok(Messages {
            origin: Origin {
                driver: Self::NAME,
                model: model.to_owned(),
            },
        })
    }

    fn credential(secret: &[u8]) -> Result<(HeaderName, HeaderValue), http::Error> {
        Ok((API_KEY, HeaderValue::from_bytes(secret)?))
    }

    fn headers(&self) -> Vec<(HeaderName, HeaderValue)> {
        vec![(VERSION, CURRENT_VERSION)]
    }

    fn request(&self, request: &CpuRequest) -> Result<Outgoing, CpuError> {
        let body = request_body(&self.origin, request)?;
        let headers = if body.get("thinking").is_some() {
            vec![(BETA, BINDING_CONTROLS)]
        } else {
            Vec::new()
        };
        Ok(Outgoing { body, headers })
    }

    fn answer(&self, request: &CpuRequest, redactor: &Redactor) -> Reply {
        Reply::new(
            self.origin.clone(),
            Names::of(&request.tools, LONGEST_NAME),
            redactor.clone(),
        )
    }
}

pub type Provider = Messages;
pub type Anthropic = RemoteModel<Messages>;
