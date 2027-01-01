use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::command::{Command, RUN_NODE};
use grusmi_abi::control::{BoxTrial, CommandReport, CommandsReport};
use grusmi_abi::registry::NodeEntry;
use grusmi_devices::{BoxRoom, Runner};
use grusmi_runtime::{DaemonFile, node_commands};
use grusmi_sandbox::{Boxes, fingerprint};
use tokio::time::timeout;
use tracing::warn;

use crate::berths::Berths;

const CLEARING: Duration = Duration::from_secs(30);
const SETTLING: Duration = Duration::from_secs(7);
const PLACE: Duration = Duration::from_secs(3);
const TRIAL: Duration = Duration::from_secs(15);

pub(crate) struct Workshop {
    room: Arc<BoxRoom>,
    berths: Arc<Berths>,
    commands: BTreeMap<String, Command>,
}

impl Workshop {
    pub(crate) fn new(file: &DaemonFile, state_dir: &Path, private: &[PathBuf]) -> Workshop {
        let place = fs::canonicalize(state_dir).unwrap_or_else(|_| state_dir.to_path_buf());
        let boxes = Boxes::new(&file.boxes.podman, &fingerprint(&place));
        let node = file.nodes.iter().find(|node| node.name == RUN_NODE);
        let room = Arc::new(BoxRoom::new(boxes, file.boxes.at_once));
        Workshop {
            berths: Arc::new(Berths::new(file, &room, &place, private)),
            room,
            commands: node
                .and_then(|node| node_commands(node).ok())
                .unwrap_or_default(),
        }
    }

    pub(crate) fn runner(&self) -> Option<Arc<dyn Runner>> {
        Some(self.room.clone())
    }

    pub(crate) fn berths(&self) -> &Arc<Berths> {
        &self.berths
    }

    pub(crate) async fn clear_leftovers(&self, earlier: Vec<NodeEntry>) -> Option<String> {
        let had_commands = earlier.iter().any(|entry| entry.manifest.name == RUN_NODE);
        if self.commands.is_empty() && !had_commands && !self.berths.were_used() {
            return None;
        }
        let problem = match timeout(CLEARING, self.room.boxes().remove_leftovers()).await {
            Ok(Ok(())) => {
                self.berths.are_clear();
                return None;
            }
            Ok(Err(error)) => error.to_string(),
            Err(_) => "podman did not answer".to_owned(),
        };
        let reason = format!(
            "the boxes of an earlier run could not be removed, and no box starts until the daemon starts again: {problem}"
        );
        self.room.close(&reason);
        Some(reason)
    }

    pub(crate) fn has_cleared(&self) -> bool {
        self.room.closed().is_none()
    }

    pub(crate) async fn settle(&self) {
        if !self.room.boxes().settled(SETTLING).await {
            warn!("some boxes are still being removed; the next start removes what is left");
        }
    }

    pub(crate) async fn report(&self) -> CommandsReport {
        if let Some(reason) = self.room.closed() {
            return CommandsReport {
                commands: Vec::new(),
                boxes: Some(BoxTrial::Fails(reason.to_owned())),
            };
        }
        let mut report = CommandsReport::default();
        let mut ready = None;
        for (name, command) in &self.commands {
            let has_image = match self.room.has_image(&command.image).await {
                Ok(has_image) => has_image,
                Err(error) => {
                    return CommandsReport {
                        commands: Vec::new(),
                        boxes: Some(BoxTrial::Fails(error.to_string())),
                    };
                }
            };
            if has_image {
                ready.get_or_insert(command);
            }
            report.commands.push(CommandReport {
                name: name.clone(),
                image: command.short_image().to_owned(),
                has_image,
            });
        }
        if let Some(command) = ready {
            report.boxes = Some(self.trial(command).await);
        }
        report
    }

    async fn trial(&self, command: &Command) -> BoxTrial {
        match self.room.try_out(&command.image, PLACE, TRIAL).await {
            None => BoxTrial::Busy,
            Some(Ok(())) => BoxTrial::Works,
            Some(Err(error)) => BoxTrial::Fails(error.to_string()),
        }
    }
}
