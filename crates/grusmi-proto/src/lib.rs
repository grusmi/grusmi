mod convert;
mod hash;

pub mod v1 {
    tonic::include_proto!("grusmi.v1");
}

pub mod driver {
    tonic::include_proto!("grusmi.driver.v1");
}

pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

pub use convert::{ConvertError, confidentiality_from_wire};
pub use hash::{driver_interface_hash, interface_hash_of};
pub use prost::Message;
