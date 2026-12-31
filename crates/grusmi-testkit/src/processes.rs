use std::ops::{Deref, DerefMut};
use std::process::Child;

pub fn waits_for(folder: &str, file: &str) -> String {
    format!(
        "until [ -e \"{folder}/{file}\" ] || [ ! -d \"{folder}\" ] || ! kill -0 \"${{TESTER:-$PPID}}\" 2>/dev/null; do sleep 0.02; done"
    )
}

pub fn waits(folder: &str) -> String {
    waits_for(folder, "nothing makes this file")
}

pub struct Reaped(pub Child);

impl Deref for Reaped {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for Reaped {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
