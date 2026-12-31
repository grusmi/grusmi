use std::io::{Read, Write};

use flate2::bufread::GzDecoder;
use flate2::{Compression, GzBuilder};

const UNKNOWN_SYSTEM: u8 = 255;

pub fn compress(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .operating_system(UNKNOWN_SYSTEM)
        .write(Vec::new(), Compression::best());
    encoder
        .write_all(bytes)
        .and_then(|()| encoder.finish())
        .map_err(|error| format!("cannot compress: {error}"))
}

pub fn expand(compressed: &[u8], size: u64) -> Result<Vec<u8>, String> {
    let mut decoder = GzDecoder::new(compressed);
    let mut bytes = Vec::new();
    decoder
        .by_ref()
        .take(size.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("it cannot be decompressed: {error}"))?;
    if bytes.len() as u64 != size {
        return Err(format!("it does not have the {size} bytes it declares"));
    }
    if !decoder.into_inner().is_empty() {
        return Err("it has something after its end".to_owned());
    }
    Ok(bytes)
}
