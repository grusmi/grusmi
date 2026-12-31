use std::error::Error;
use std::fmt::Write;

use grusmi_abi::CpuError;
use grusmi_hal::DriverError;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::{Code, Status};

pub(crate) const ERROR_KEY: &str = "grusmi-error";
pub(crate) const TRUNCATED: &str = "... [truncated]";
const CARRIED_BUDGET: usize = 1024;
const MESSAGE_BUDGET: usize = 256;

fn bounded(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_owned();
    }
    let mut end = budget.saturating_sub(TRUNCATED.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNCATED}", &text[..end])
}

fn carried(error: &DriverError) -> DriverError {
    match error {
        DriverError::Permanent { reason } => DriverError::Permanent {
            reason: bounded(reason, CARRIED_BUDGET),
        },
        DriverError::PromptTooLong { reason } => DriverError::PromptTooLong {
            reason: bounded(reason, CARRIED_BUDGET),
        },
        DriverError::InterfaceMismatch { ours, theirs } => DriverError::InterfaceMismatch {
            ours: bounded(ours, CARRIED_BUDGET),
            theirs: bounded(theirs, CARRIED_BUDGET),
        },
        DriverError::UnknownOperation { op } => DriverError::UnknownOperation {
            op: bounded(op, CARRIED_BUDGET),
        },
        DriverError::OutOfScope { op, target } => DriverError::OutOfScope {
            op: bounded(op, CARRIED_BUDGET),
            target: bounded(target, CARRIED_BUDGET),
        },
        other => other.clone(),
    }
}

fn ascii_json(error: &DriverError) -> String {
    let text = serde_json::to_string(&carried(error)).expect("a driver error always serializes");
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if (' '..='~').contains(&character) {
            escaped.push(character);
        } else {
            let mut units = [0u16; 2];
            for unit in character.encode_utf16(&mut units) {
                let _ = write!(escaped, "\\u{unit:04x}");
            }
        }
    }
    escaped
}

fn message_of(error: &DriverError) -> String {
    match error {
        DriverError::Transient { .. } => "the driver failed temporarily".to_owned(),
        DriverError::Unavailable => "the driver is unavailable".to_owned(),
        other => match CpuError::from(other.clone()) {
            CpuError::Permanent { reason } | CpuError::PromptTooLong { reason } => {
                bounded(&reason, MESSAGE_BUDGET)
            }
            _ => "the driver failed".to_owned(),
        },
    }
}

pub(crate) fn status_of(error: &DriverError) -> Status {
    let code = match error {
        DriverError::Transient { .. } | DriverError::Unavailable => Code::Unavailable,
        DriverError::AbiMismatch { .. } | DriverError::InterfaceMismatch { .. } => {
            Code::FailedPrecondition
        }
        DriverError::UnknownOperation { .. } => Code::NotFound,
        DriverError::OutOfScope { .. } => Code::PermissionDenied,
        DriverError::PromptTooLong { .. } => Code::InvalidArgument,
        DriverError::Permanent { .. } => Code::Internal,
    };
    let mut status = Status::new(code, message_of(error));
    if let Ok(value) = ascii_json(error).parse::<MetadataValue<Ascii>>() {
        status.metadata_mut().insert(ERROR_KEY, value);
    }
    status
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Failure {
    Broken,
    Answered(DriverError),
}

impl From<DriverError> for Failure {
    fn from(error: DriverError) -> Failure {
        Failure::Answered(error)
    }
}

impl From<Failure> for DriverError {
    fn from(failure: Failure) -> DriverError {
        match failure {
            Failure::Broken => DriverError::Unavailable,
            Failure::Answered(error) => error,
        }
    }
}

pub(crate) fn failure_of(status: &Status) -> Failure {
    let carried = status
        .metadata()
        .get(ERROR_KEY)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| serde_json::from_str::<DriverError>(text).ok());
    if let Some(error) = carried {
        return Failure::Answered(error);
    }
    if status.source().is_some() {
        return Failure::Broken;
    }
    match status.code() {
        Code::Unavailable
        | Code::Cancelled
        | Code::Aborted
        | Code::Unknown
        | Code::Internal
        | Code::DataLoss => Failure::Broken,
        Code::OutOfRange => DriverError::Permanent {
            reason: format!(
                "EMSGSIZE: a message of the driver does not fit: {}",
                status.message()
            ),
        }
        .into(),
        Code::DeadlineExceeded => DriverError::Transient { retry_after: None }.into(),
        _ => DriverError::Permanent {
            reason: status.message().to_owned(),
        }
        .into(),
    }
}

pub(crate) fn error_of(status: &Status) -> DriverError {
    failure_of(status).into()
}

pub(crate) fn invalid(message: impl Into<String>) -> Status {
    Status::invalid_argument(message.into())
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_broken_channel_is_never_an_answer_whatever_its_code_says() {
        for code in [Code::Internal, Code::Unknown, Code::DataLoss] {
            assert_eq!(failure_of(&Status::new(code, "cut")), Failure::Broken);
        }
        for code in [Code::PermissionDenied, Code::ResourceExhausted] {
            let mut status = Status::new(code, "cut");
            let answered = Failure::Answered(DriverError::Permanent {
                reason: "cut".to_owned(),
            });
            assert_eq!(failure_of(&status), answered);
            status.set_source(Arc::new(io::Error::other("reset")));
            assert_eq!(failure_of(&status), Failure::Broken);
        }
        let error = DriverError::Permanent {
            reason: "the model does not exist".to_owned(),
        };
        assert_eq!(failure_of(&status_of(&error)), Failure::Answered(error));
    }
}
