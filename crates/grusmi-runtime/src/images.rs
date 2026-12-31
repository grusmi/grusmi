use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use grusmi_abi::device::Manifest;
use grusmi_abi::{CoreId, CpuRequest, ImageRef, JobId, NodeManifest};
use grusmi_devices::{Answer, JobDevices, Seen};
use grusmi_hal::{CoreDriver, DeviceCall, IMAGES_FLAG};

use crate::durable::{private_folder, write_durably};
use crate::recovery::{job_dir, jobs_root};

const IMAGES_DIR: &str = "images";

fn takes_images(driver: &Manifest) -> bool {
    driver.flags.iter().any(|flag| flag == IMAGES_FLAG)
}

pub fn check_images(node: &NodeManifest, driver: &Manifest) -> Result<(), String> {
    let sees = node.core.as_ref().is_some_and(|core| core.images);
    if sees && !takes_images(driver) {
        return Err(format!(
            "the node has images = true and driver \"{}\" does not take images",
            driver.driver
        ));
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct ImageStore {
    state_dir: Option<PathBuf>,
    ended: Mutex<BTreeSet<JobId>>,
}

fn remove(folder: &Path) -> Result<(), String> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(format!("cannot remove `{}`: {error}", folder.display()))
        }
        _ => Ok(()),
    }
}

pub fn sweep_images(state_dir: &Path, is_open: impl Fn(JobId) -> bool) -> Vec<String> {
    fs::read_dir(jobs_root(state_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok().map(JobId))
        .filter(|job| !is_open(*job))
        .filter_map(|job| remove(&job_dir(state_dir, job).join(IMAGES_DIR)).err())
        .collect()
}

impl ImageStore {
    pub fn new(state_dir: &Path) -> ImageStore {
        ImageStore {
            state_dir: Some(state_dir.to_path_buf()),
            ended: Mutex::default(),
        }
    }

    fn folder(&self, job: JobId) -> Result<PathBuf, String> {
        self.state_dir
            .as_ref()
            .map(|state_dir| job_dir(state_dir, job).join(IMAGES_DIR))
            .ok_or_else(|| "this kernel has no folder to keep images".to_owned())
    }

    pub async fn take(&self, devices: JobDevices<'_>, job: JobId, call: &DeviceCall) -> Answer {
        let seen = match devices.look(call).await {
            Ok(seen) => seen,
            Err(answer) => return answer,
        };
        match self.keep(job, &seen) {
            Ok(()) => Answer::Text(seen.image.to_string()),
            Err(reason) => Answer::Failed(reason),
        }
    }

    pub fn fill(
        &self,
        job: JobId,
        core: &CoreId,
        driver: &dyn CoreDriver,
        mut request: CpuRequest,
    ) -> Result<CpuRequest, String> {
        let messages = request.messages.iter_mut();
        let mut shown = messages.flat_map(|message| &mut message.images).peekable();
        if shown.peek().is_some() && !takes_images(&driver.describe()) {
            return Err(format!(
                "the driver of the core `{}` does not take images",
                core.0
            ));
        }
        for shown in shown {
            shown.content = self
                .load(job, &shown.image)
                .map_err(|problem| format!("the image {{{}}} {problem}", shown.name))?;
        }
        Ok(request)
    }

    pub fn keep(&self, job: JobId, seen: &Seen) -> Result<(), String> {
        let folder = self.folder(job)?;
        let ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        if ended.contains(&job) {
            return Err("the job of the image ended".to_owned());
        }
        if self.load(job, &seen.image).is_ok() {
            return Ok(());
        }
        private_folder(&folder)?;
        write_durably(&folder.join(&seen.image.hash), &seen.content)
    }

    pub fn forget(&self, job: JobId) -> Result<(), String> {
        let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        ended.insert(job);
        self.folder(job).map_or(Ok(()), |folder| remove(&folder))
    }

    pub fn load(&self, job: JobId, image: &ImageRef) -> Result<Vec<u8>, String> {
        let content = fs::read(self.folder(job)?.join(&image.hash))
            .map_err(|_| "is missing from the folder of the job".to_owned())?;
        if ImageRef::of(&content).as_ref() == Ok(image) {
            Ok(content)
        } else {
            Err("changed since it was read".to_owned())
        }
    }
}
