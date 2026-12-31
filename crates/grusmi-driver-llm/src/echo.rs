use grusmi_abi::Message;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub driver: &'static str,
    pub model: String,
}

impl Origin {
    pub fn seal(&self, data: &Value) -> String {
        json!({ "driver": self.driver, "model": self.model, "data": data }).to_string()
    }

    pub fn open(&self, message: &Message) -> Option<Value> {
        let mut sealed: Value = serde_json::from_str(message.echo.as_deref()?).ok()?;
        let is_ours = sealed["driver"] == self.driver && sealed["model"] == self.model.as_str();
        is_ours.then(|| sealed["data"].take())
    }
}
