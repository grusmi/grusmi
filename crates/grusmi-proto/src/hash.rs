use prost::Message;
use prost_types::FileDescriptorSet;
use sha2::{Digest, Sha256};

const DRIVER_DESCRIPTOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/driver_descriptor.bin"));

pub fn interface_hash_of(descriptor: &[u8]) -> Result<String, String> {
    let mut set = FileDescriptorSet::decode(descriptor)
        .map_err(|error| format!("cannot decode the descriptor set: {error}"))?;
    for file in &mut set.file {
        file.source_code_info = None;
    }
    Ok(Sha256::digest(set.encode_to_vec())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub fn driver_interface_hash() -> String {
    interface_hash_of(DRIVER_DESCRIPTOR)
        .expect("the driver descriptor set is generated at build time")
}
