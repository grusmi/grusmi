mod ask;
mod look;
mod page;

use std::collections::BTreeMap;
use std::path::PathBuf;

use grusmi_abi::session::{ASK_OP, LOOK_OP, TASK_SETTING};
use grusmi_egress::{Egress, https_client};
use serde::Serialize;
use serde::de::DeserializeOwned;

use self::page::Pages;

pub(crate) struct SignIn {
    task: String,
    secrets: BTreeMap<String, String>,
    pages: Pages,
}

fn written(answer: &impl Serialize) -> Result<String, String> {
    serde_json::to_string(answer).map_err(|error| error.to_string())
}

impl SignIn {
    pub(crate) fn read(
        settings: &BTreeMap<String, String>,
        secrets: &BTreeMap<String, Vec<u8>>,
        egress: Egress,
    ) -> Result<Option<SignIn>, String> {
        let Some(task) = settings.get(TASK_SETTING) else {
            return Ok(None);
        };
        let roots = settings.get("ca_file").map(PathBuf::from);
        let text = |secret: &Vec<u8>| {
            String::from_utf8(secret.trim_ascii().to_vec())
                .map_err(|_| "a secret of the session is not text".to_owned())
        };
        let secrets = secrets
            .iter()
            .map(|(name, secret)| Ok((name.clone(), text(secret)?)))
            .collect::<Result<_, String>>()?;
        Ok(Some(SignIn {
            task: task.clone(),
            secrets,
            pages: Pages::new(https_client(egress, roots.as_deref())?),
        }))
    }

    fn task<T: DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_str(&self.task)
            .map_err(|error| format!("the task of the session cannot be read: {error}"))
    }

    pub(crate) async fn perform(&self, op: &str) -> Result<String, String> {
        match op {
            LOOK_OP => written(&look::look(&self.pages, &self.task()?).await?),
            ASK_OP => written(&ask::ask(&self.pages, &self.task()?, &self.secrets).await?),
            _ => Err("this process only signs in".to_owned()),
        }
    }
}
