use grusmi_abi::ImageRef;
use grusmi_hal::DeviceCall;

use crate::table::{Answer, JobDevices, refusal};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub image: ImageRef,
    pub content: Vec<u8>,
}

impl JobDevices<'_> {
    pub async fn look(&self, call: &DeviceCall) -> Result<Seen, Answer> {
        let entry = self.table().admit(call)?;
        if !entry.brings_images() {
            return Err(Answer::Failed(format!(
                "`{}` does not bring images",
                call.op
            )));
        }
        let content = self
            .driver_of(entry)
            .look(call)
            .await
            .map_err(|error| refusal(entry, error))?;
        match ImageRef::of(&content) {
            Ok(image) => Ok(Seen { image, content }),
            Err(problem) => {
                let resolved = call.resolved.as_deref();
                let target = entry.refused_target(&call.arguments, resolved);
                Err(Answer::Failed(format!("`{target}` {problem}")))
            }
        }
    }
}
