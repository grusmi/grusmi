use grusmi_hal::{DeviceCall, DriverError};
use lettre::message::Mailbox;
use lettre::message::header::ContentType;
use lettre::{Address, Message};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::settings::address;
use crate::{SEND, permanent};

const TEXT_LIMIT: usize = 1024 * 1024;
pub(crate) const SUBJECT_LIMIT: usize = 900;
const DEFAULT_SUBJECT: &str = "A message from a program";

pub(crate) struct Letter {
    pub(crate) to: Address,
    pub(crate) content: Vec<u8>,
    pub(crate) size: usize,
}

fn argument<'c>(arguments: &'c Value, name: &str) -> Result<&'c str, DriverError> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| permanent(format!("missing argument `{name}`")))
}

fn recipient(arguments: &Value, allowed: &[Address]) -> Result<Address, DriverError> {
    let written = argument(arguments, "to")?;
    let to = address(written).ok_or_else(|| permanent("`to` is not an email address"))?;
    if !allowed.contains(&to) {
        return Err(DriverError::OutOfScope {
            op: SEND.to_owned(),
            target: written.to_owned(),
        });
    }
    Ok(to)
}

fn breaks_a_header(letter: char) -> bool {
    letter.is_control() || matches!(letter, '\u{2028}' | '\u{2029}')
}

fn subject(arguments: &Value) -> Result<&str, DriverError> {
    let subject = match arguments.get("subject") {
        None => return Ok(DEFAULT_SUBJECT),
        Some(subject) => subject
            .as_str()
            .ok_or_else(|| permanent("the argument `subject` is not text"))?,
    };
    if subject.contains(breaks_a_header) {
        return Err(permanent(
            "the subject has a line break or a control character",
        ));
    }
    if subject.len() > SUBJECT_LIMIT {
        return Err(permanent(format!(
            "the subject is longer than {SUBJECT_LIMIT} bytes"
        )));
    }
    Ok(subject)
}

fn text(arguments: &Value) -> Result<&str, DriverError> {
    let text = argument(arguments, "text")?;
    if text.len() > TEXT_LIMIT {
        return Err(permanent("the text is larger than 1 MiB"));
    }
    Ok(text)
}

fn identifier(call: &DeviceCall, from: &Address) -> Result<String, DriverError> {
    let key = call
        .idempotency_key
        .as_ref()
        .ok_or_else(|| permanent("a message needs an idempotency key"))?;
    let digest: String = Sha256::digest(key)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("<{digest}@{}>", from.domain()))
}

impl Letter {
    pub(crate) fn read(
        call: &DeviceCall,
        from: &Address,
        allowed: &[Address],
    ) -> Result<Letter, DriverError> {
        let arguments = &call.arguments;
        if arguments.get("_raw").is_some() {
            return Err(permanent("the arguments are malformed JSON"));
        }
        let text = text(arguments)?;
        let to = recipient(arguments, allowed)?;
        let content = Message::builder()
            .message_id(Some(identifier(call, from)?))
            .from(Mailbox::new(None, from.clone()))
            .to(Mailbox::new(None, to.clone()))
            .subject(subject(arguments)?)
            .header(ContentType::TEXT_PLAIN)
            .body(text.to_owned())
            .map_err(|_| permanent("the message cannot be written"))?
            .formatted();
        Ok(Letter {
            to,
            content,
            size: text.len(),
        })
    }
}
