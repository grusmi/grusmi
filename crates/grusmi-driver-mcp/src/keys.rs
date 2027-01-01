use std::collections::BTreeMap;
use std::time::Duration;

use grusmi_abi::session::{KeyAnswer, KeyRequest, TOKEN};
use grusmi_driver::redact::Late;
use grusmi_egress::Egress;
use http::HeaderValue;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

use crate::wire::Trouble;

const LONGEST_ANSWER: u64 = 64 * 1024;
const PATIENCE: Duration = Duration::from_secs(90);

pub(crate) struct Keys {
    pub(crate) name: String,
    pub(crate) late: Late,
    egress: Egress,
}

pub(crate) struct Key {
    pub(crate) header: HeaderValue,
    pub(crate) mark: String,
}

fn mark_of(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Keys {
    pub(crate) fn new(name: String, egress: Egress) -> Keys {
        Keys {
            name,
            late: Late::default(),
            egress,
        }
    }

    async fn ask(&self, request: &KeyRequest) -> Result<KeyAnswer, String> {
        let broken = || "the daemon gave no answer about the session".to_owned();
        let mut line = self.egress.session().await.map_err(|_| broken())?;
        let mut text = serde_json::to_vec(request).map_err(|_| broken())?;
        text.push(b'\n');
        line.write_all(&text).await.map_err(|_| broken())?;
        line.flush().await.map_err(|_| broken())?;
        let mut answer = Vec::new();
        let mut reader = BufReader::new(line.take(LONGEST_ANSWER));
        reader
            .read_until(b'\n', &mut answer)
            .await
            .map_err(|_| broken())?;
        serde_json::from_slice(&answer).map_err(|_| broken())
    }

    pub(crate) async fn key(&self, refused: Option<String>) -> Result<Key, Trouble> {
        let request = KeyRequest { refused };
        let answer = timeout(PATIENCE, self.ask(&request))
            .await
            .unwrap_or_else(|_| Err("the session took too long to be ready".to_owned()));
        match answer.map_err(Trouble::Unsent)? {
            KeyAnswer::Unable(reason) => Err(Trouble::Unsent(reason)),
            KeyAnswer::Key(token) => {
                let secrets = BTreeMap::from([(TOKEN.to_owned(), token.clone().into_bytes())]);
                self.late.learn(&secrets);
                let mut header = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| Trouble::Unsent("the session cannot be used".to_owned()))?;
                header.set_sensitive(true);
                Ok(Key {
                    header,
                    mark: mark_of(&token),
                })
            }
        }
    }
}
