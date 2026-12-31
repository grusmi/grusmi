use std::io::Read;
use std::process::ExitCode;
use std::sync::Arc;

use grusmi_abi::device::{DriverClass, Manifest};
use grusmi_driver::drive_device;
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};

struct Reader;

impl Driver for Reader {
    fn describe(&self) -> Manifest {
        Manifest {
            driver: "reader".to_owned(),
            version: 1,
            class: DriverClass::Device,
            abi: vec![1],
            flags: Vec::new(),
            ops: Vec::new(),
        }
    }
}

impl DeviceDriver for Reader {
    fn call<'a>(&'a self, _call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async {
            let mut text = String::new();
            let read = std::io::stdin().read_to_string(&mut text);
            Ok(format!("{read:?} {text:?}"))
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match drive_device(|_| Ok(Arc::new(Reader))).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("reader: {reason}");
            ExitCode::FAILURE
        }
    }
}
