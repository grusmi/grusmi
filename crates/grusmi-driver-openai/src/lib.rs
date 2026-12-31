use grusmi_driver_llm::RemoteModel;
use grusmi_driver_llm::completions::{Completions, Dialect};
use grusmi_driver_llm::wire::LimitField;

const OPENAI_HOST: &str = "api.openai.com";

pub struct OpenAiDialect;

impl Dialect for OpenAiDialect {
    const NAME: &'static str = "openai";
    const LONGEST_NAME: Option<usize> = Some(64);
    const TOOLS_CAN_TURN_REASONING_OFF: bool = true;

    fn limit_field(base_url: &str) -> LimitField {
        let is_openai = base_url
            .parse::<http::Uri>()
            .ok()
            .and_then(|url| Some(url.host()?.eq_ignore_ascii_case(OPENAI_HOST)))
            .unwrap_or_default();
        if is_openai {
            LimitField::MaxCompletionTokens
        } else {
            LimitField::MaxTokens
        }
    }
}

pub type Provider = Completions<OpenAiDialect>;
pub type OpenAi = RemoteModel<Provider>;
