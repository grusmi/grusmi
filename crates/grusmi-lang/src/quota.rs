use std::num::NonZeroU32;

use grusmi_abi::device::OpClass;
use grusmi_abi::{Loop, Quota, messages_of};

use crate::phrases::Phrases;

pub(crate) fn quota_of(
    repeated: &Loop,
    most: Option<NonZeroU32>,
    phrases: &Phrases,
) -> Result<Option<Quota>, String> {
    let emits = |op: &str| {
        phrases
            .facts(op)
            .is_some_and(|facts| facts.class == OpClass::Emit)
    };
    let messages = messages_of(&repeated.body, &emits);
    let each = u32::try_from(messages)
        .map(NonZeroU32::new)
        .map_err(|_| "the items of this loop send too many messages".to_owned())?;
    match (each, most) {
        (None, None) => Ok(None),
        (Some(each), Some(most)) => Ok(Some(Quota { most, each })),
        (Some(_), None) => Err(format!(
            "this loop sends: write how many messages at most, as in {repeated}, up to 20 messages:"
        )),
        (None, Some(_)) => {
            Err("nothing inside this loop sends: remove the limit of messages".to_owned())
        }
    }
}
