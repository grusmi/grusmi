use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::control::{Client, JobEvent};
use crate::registry::RequestKind;
use crate::review::Review;
use crate::schedule::Pausing;
use crate::{Item, JobId, Permission, Pid};

const SUFFIX_BYTES: usize = 3;
const PUBLIC_ONLY: &str =
    "no core takes confidential data: the job fails unless the answer is public";

fn suffix(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize()
        .iter()
        .take(SUFFIX_BYTES)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn question_id(job: JobId, pid: Pid, question: &str) -> String {
    format!(
        "question-{}-{}",
        job.0,
        suffix(&[&pid.0.to_string(), question])
    )
}

pub fn approval_id(job: JobId, pid: Pid, request: &str, call: &str) -> String {
    format!(
        "approval-{}-{}",
        job.0,
        suffix(&[&pid.0.to_string(), request, call])
    )
}

pub fn question_text(question: &str, public_only: bool) -> String {
    if public_only {
        format!("{question} ({PUBLIC_ONLY})")
    } else {
        question.to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InboxItem {
    Install {
        id: String,
        request: RequestKind,
        name: String,
        digest: String,
        #[serde(default)]
        can: Vec<String>,
        #[serde(default)]
        permissions: Vec<Permission>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review: Option<Box<Review>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_can: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_review: Option<Box<Review>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pauses: Vec<Pausing>,
        requested_by: Client,
        created_ms: u64,
    },
    Question {
        id: String,
        job: JobId,
        pid: Pid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
        title: String,
        question: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        public_only: bool,
    },
    Approval {
        id: String,
        job: JobId,
        pid: Pid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Item>,
        title: String,
        request: String,
        call: String,
    },
    Session {
        id: String,
        name: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        nodes: Vec<String>,
        since_ms: u64,
    },
}

impl InboxItem {
    pub fn of_event(event: &JobEvent, title: &str) -> Option<InboxItem> {
        let title = title.to_owned();
        match event {
            JobEvent::Question {
                job,
                pid,
                item,
                question,
                public_only,
            } => Some(InboxItem::Question {
                id: question_id(*job, *pid, question),
                job: *job,
                pid: *pid,
                item: *item,
                title,
                question: question.clone(),
                public_only: *public_only,
            }),
            JobEvent::Approval {
                job,
                pid,
                item,
                request,
                call,
                ..
            } => Some(InboxItem::Approval {
                id: approval_id(*job, *pid, request, call),
                job: *job,
                pid: *pid,
                item: *item,
                title,
                request: request.clone(),
                call: call.clone(),
            }),
            _ => None,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            InboxItem::Install { id, .. }
            | InboxItem::Question { id, .. }
            | InboxItem::Approval { id, .. }
            | InboxItem::Session { id, .. } => id,
        }
    }
}
