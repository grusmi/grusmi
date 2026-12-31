use grusmi_driver_llm::RemoteModel;
use grusmi_driver_llm::completions::{Completions, Dialect};
use serde_json::{Map, Value, json};

const EXTRA: &str = "extra_content";
const UNSIGNED: &str = "skip_thought_signature_validator";

pub struct GeminiDialect;

impl Dialect for GeminiDialect {
    const NAME: &'static str = "gemini";

    fn kept_from(call: &Value) -> Option<Value> {
        call.get(EXTRA).filter(|extra| extra.is_object()).cloned()
    }

    fn give_back(calls: &mut [Map<String, Value>], kept: &[Option<Value>]) {
        for (call, kept) in calls.iter_mut().zip(kept) {
            if let Some(kept) = kept {
                call.insert(EXTRA.to_owned(), kept.clone());
            }
        }
        if kept.iter().all(Option::is_none)
            && let Some(first) = calls.first_mut()
        {
            let unsigned = json!({ "google": { "thought_signature": UNSIGNED } });
            first.insert(EXTRA.to_owned(), unsigned);
        }
    }
}

pub type Provider = Completions<GeminiDialect>;
pub type Gemini = RemoteModel<Provider>;
