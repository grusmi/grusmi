use grusmi_abi::control::{
    DIGEST_MISMATCH, INVALID_INPUT, NO_NODE, NO_SUCH_JOB, NO_SUCH_NOTE, NOT_FOUND, NOT_OPERATOR,
    NOT_WAITING,
};
use serde_json::{Map, Value, json};

use crate::client::ClientError;
use crate::output::{SCHEMA, clean};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    Scope,
    Blocked,
    NoNode,
    PendingApproval,
    NoDaemon,
    SocketDenied,
    Usage,
    NotFound,
    Package,
    Daemon,
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 10] = [
        ErrorCode::Scope,
        ErrorCode::Blocked,
        ErrorCode::NoNode,
        ErrorCode::PendingApproval,
        ErrorCode::NoDaemon,
        ErrorCode::SocketDenied,
        ErrorCode::Usage,
        ErrorCode::NotFound,
        ErrorCode::Package,
        ErrorCode::Daemon,
    ];

    pub fn meaning(self) -> &'static str {
        match self {
            ErrorCode::Scope => "the program was blocked outside its declared scopes",
            ErrorCode::Blocked => "confidentiality, the policy or a grant blocked the program",
            ErrorCode::NoNode => "no node offers an operation the program needs",
            ErrorCode::PendingApproval => "it waits for a person; the hint says how to answer",
            ErrorCode::NoDaemon => "grusmid is not running",
            ErrorCode::SocketDenied => "this user may not reach the socket of grusmid",
            ErrorCode::Usage => "wrong arguments, digest or input; the hint says what to change",
            ErrorCode::NotFound => {
                "there is no job, program, schedule, node, note or inbox entry with that name"
            }
            ErrorCode::Package => "a package cannot be downloaded or is not valid",
            ErrorCode::Daemon => "the program or the daemon failed",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Scope => "E_SCOPE",
            ErrorCode::Blocked => "E_BLOCKED",
            ErrorCode::NoNode => "E_NO_NODE",
            ErrorCode::PendingApproval => "E_PENDING_APPROVAL",
            ErrorCode::NoDaemon => "E_NO_DAEMON",
            ErrorCode::SocketDenied => "E_SOCKET_DENIED",
            ErrorCode::Usage => "E_USAGE",
            ErrorCode::NotFound => "E_NOT_FOUND",
            ErrorCode::Package => "E_PACKAGE",
            ErrorCode::Daemon => "E_DAEMON",
        }
    }

    pub fn exit(self) -> u8 {
        match self {
            ErrorCode::Daemon | ErrorCode::NotFound | ErrorCode::NoNode | ErrorCode::Package => 1,
            ErrorCode::Usage => 2,
            ErrorCode::Scope
            | ErrorCode::Blocked
            | ErrorCode::PendingApproval
            | ErrorCode::SocketDenied => 3,
            ErrorCode::NoDaemon => 4,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub code: ErrorCode,
    pub message: String,
    pub hint: Option<String>,
    pub data: Map<String, Value>,
}

impl Failure {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Failure {
        Failure {
            code,
            message: message.into(),
            hint: None,
            data: Map::new(),
        }
    }

    pub fn usage(message: impl Into<String>) -> Failure {
        Failure::new(ErrorCode::Usage, message)
    }

    pub fn daemon(message: impl Into<String>) -> Failure {
        Failure::new(ErrorCode::Daemon, message)
    }

    pub fn package(message: impl Into<String>) -> Failure {
        Failure::new(ErrorCode::Package, message)
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Failure {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_data(mut self, key: &str, value: Value) -> Failure {
        self.data.insert(key.to_owned(), value);
        self
    }

    pub fn to_json(&self) -> Map<String, Value> {
        let mut error = self.data.clone();
        error.insert("code".to_owned(), json!(self.code.as_str()));
        error.insert("message".to_owned(), json!(self.message));
        error.insert("hint".to_owned(), json!(self.hint));
        let mut object = Map::new();
        object.insert("schema".to_owned(), json!(SCHEMA));
        object.insert("error".to_owned(), Value::Object(error));
        object
    }

    pub fn to_text(&self) -> String {
        let mut text = format!("error[{}]: {}", self.code.as_str(), self.message);
        if let Some(hint) = &self.hint {
            text.push_str(&format!("\nhint: {hint}"));
        }
        clean(&text)
    }
}

impl From<ClientError> for Failure {
    fn from(error: ClientError) -> Failure {
        let code = match &error {
            ClientError::Unreachable(_) => ErrorCode::NoDaemon,
            ClientError::Denied(_) => ErrorCode::SocketDenied,
            ClientError::Transport(_) => ErrorCode::Daemon,
            ClientError::Rpc(rpc) => match rpc.code {
                NO_SUCH_JOB | NO_SUCH_NOTE | NOT_FOUND | NOT_WAITING => ErrorCode::NotFound,
                NO_NODE => ErrorCode::NoNode,
                NOT_OPERATOR => ErrorCode::SocketDenied,
                DIGEST_MISMATCH | INVALID_INPUT => ErrorCode::Usage,
                _ => ErrorCode::Daemon,
            },
        };
        let failure = Failure::new(code, error.to_string());
        match code {
            ErrorCode::NoDaemon => failure.with_hint("start it with: grusmi daemon start"),
            ErrorCode::SocketDenied => failure.with_hint(
                "ask an operator to run it, or launch the programs you were allowed through the API",
            ),
            _ => failure,
        }
    }
}
