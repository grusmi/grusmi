use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR")?);
    let protoc = protoc_bin_vendored::protoc_bin_path()?;

    let mut kernel = tonic_prost_build::Config::new();
    kernel.protoc_executable(&protoc);
    tonic_prost_build::configure().compile_with_config(
        kernel,
        &["proto/grusmi/v1/kernel.proto"],
        &["proto"],
    )?;

    let mut driver = tonic_prost_build::Config::new();
    driver.protoc_executable(&protoc);
    driver.file_descriptor_set_path(out_dir.join("driver_descriptor.bin"));
    tonic_prost_build::configure().compile_with_config(
        driver,
        &["proto/grusmi/driver/v1/driver.proto"],
        &["proto"],
    )?;
    Ok(())
}
