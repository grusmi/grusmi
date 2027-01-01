use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::NodeManifest;
use grusmi_abi::session::{KeyAnswer, KeyRequest, REFRESH, TOKEN};
use grusmi_driver::redact::Late;
use grusmi_egress::{BoxFuture, Line, LocalServer};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::time::timeout;

use super::Sessions;

const LONGEST_REQUEST: u64 = 1024;
const ROOM: usize = 64 * 1024;
const TIME_TO_ASK: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(crate) struct Drawer {
    sessions: Arc<Sessions>,
    node: NodeManifest,
    late: Late,
}

async fn request(reader: impl tokio::io::AsyncRead + Unpin) -> Option<KeyRequest> {
    let mut line = Vec::new();
    let mut reader = BufReader::new(reader.take(LONGEST_REQUEST));
    timeout(TIME_TO_ASK, reader.read_until(b'\n', &mut line))
        .await
        .ok()?
        .ok()?;
    serde_json::from_slice(&line).ok()
}

impl Drawer {
    pub(crate) fn new(sessions: &Arc<Sessions>, node: &NodeManifest, late: &Late) -> Arc<Drawer> {
        Arc::new(Drawer {
            sessions: Arc::clone(sessions),
            node: node.clone(),
            late: late.clone(),
        })
    }

    async fn answer(self, stream: DuplexStream) {
        let (reader, mut writer) = tokio::io::split(stream);
        let Some(request) = request(reader).await else {
            return;
        };
        let refused = request.refused.as_deref();
        let answer = match self.sessions.keys(&self.node, refused).await {
            Ok(tokens) => {
                let refresh = tokens.refresh.as_ref();
                let refresh = refresh.map(|refresh| (REFRESH.to_owned(), refresh.bytes()));
                let access = (TOKEN.to_owned(), tokens.access.bytes());
                self.late
                    .learn(&refresh.into_iter().chain([access]).collect());
                KeyAnswer::Key(tokens.access.text().to_owned())
            }
            Err(reason) => KeyAnswer::Unable(reason),
        };
        if let Ok(mut text) = serde_json::to_vec(&answer) {
            text.push(b'\n');
            let _ = writer.write_all(&text).await;
            let _ = writer.flush().await;
        }
    }
}

impl LocalServer for Drawer {
    fn open(&self) -> BoxFuture<'_, Option<Line>> {
        let (near, far) = tokio::io::duplex(ROOM);
        tokio::spawn(self.clone().answer(far));
        let (reader, writer) = tokio::io::split(near);
        Box::pin(async move {
            Some(Line {
                reader: Box::new(reader),
                writer: Box::new(writer),
                held: Box::new(()),
            })
        })
    }
}
