use std::fs;
use std::path::PathBuf;

use grusmi_abi::{
    DRIVER_MEMORY, FenceKind, FileFence, HostReport, Isolation, LAUNCH_PROTOCOL, LaunchFailure,
    LaunchReply, LaunchSpec, Layer, ProbeResult, lowest_fixed_address, needs_loader,
};
use serde_json::json;

const LOADABLE: u32 = 1;
const INTERPRETER: u32 = 3;

fn elf(segments: &[u32]) -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    bytes[32..40].copy_from_slice(&64u64.to_le_bytes());
    bytes[54..56].copy_from_slice(&56u16.to_le_bytes());
    bytes[56..58].copy_from_slice(&u16::try_from(segments.len()).unwrap().to_le_bytes());
    for kind in segments {
        let mut segment = vec![0u8; 56];
        segment[..4].copy_from_slice(&kind.to_le_bytes());
        bytes.extend(segment);
    }
    bytes
}

#[test]
fn a_dynamic_binary_needs_a_loader() {
    let own = fs::read("/proc/self/exe").unwrap();
    assert_eq!(needs_loader(&own), Ok(true));
    assert_eq!(needs_loader(&elf(&[LOADABLE, INTERPRETER])), Ok(true));
}

#[test]
fn a_static_header_does_not() {
    assert_eq!(needs_loader(&elf(&[LOADABLE, LOADABLE])), Ok(false));
}

#[test]
fn only_a_fixed_binary_chooses_its_addresses() {
    let mut fixed = elf(&[LOADABLE, INTERPRETER, LOADABLE]);
    for (index, address) in [0x40_0000u64, 0x1000, 0x20_0000].into_iter().enumerate() {
        let field = 64 + index * 56 + 16;
        fixed[field..field + 8].copy_from_slice(&address.to_le_bytes());
    }
    fixed[16] = 2;
    assert_eq!(lowest_fixed_address(&fixed), Ok(Some(0x20_0000)));
    fixed[16] = 3;
    assert_eq!(lowest_fixed_address(&fixed), Ok(None));
    assert!(lowest_fixed_address(b"#!/bin/sh").is_err());
}

#[test]
fn a_script_is_not_a_binary() {
    for bytes in [&b"#!/bin/sh\nexit 0\n"[..], b"", b"\x7fELF"] {
        let error = needs_loader(bytes).unwrap_err();
        assert!(error.contains("ELF"), "{error}");
    }
}

#[test]
fn a_header_that_points_outside_the_file_is_an_error() {
    let mut truncated = elf(&[LOADABLE, INTERPRETER]);
    truncated.truncate(64 + 56);
    assert!(needs_loader(&truncated).is_err());

    let mut far = elf(&[LOADABLE]);
    far[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(needs_loader(&far).is_err());

    let mut empty = elf(&[]);
    empty[54..56].copy_from_slice(&0u16.to_le_bytes());
    assert!(needs_loader(&empty).is_err());
}

#[test]
fn a_binary_of_another_word_size_is_an_error() {
    let mut narrow = elf(&[LOADABLE]);
    narrow[4] = 1;
    let error = needs_loader(&narrow).unwrap_err();
    assert!(error.contains("64-bit"), "{error}");
}

#[test]
fn full_isolation_is_the_default() {
    assert!(Isolation::default().is_full());
    assert!(!Isolation::WithoutFilesystem.is_full());
    assert_eq!(
        serde_json::to_value(Isolation::WithoutFilesystem).unwrap(),
        json!("without_filesystem")
    );
}

#[test]
fn a_launch_request_round_trips() {
    let spec = LaunchSpec {
        protocol: LAUNCH_PROTOCOL,
        name: "acme.thing".to_owned(),
        sha256: "a".repeat(64),
        parent: 7,
        paths: vec![PathBuf::from("/srv/data")],
        isolation: Isolation::WithoutFilesystem,
        only: Some(FenceKind::MountNamespace),
        memory_bytes: DRIVER_MEMORY,
    };
    let text = serde_json::to_string(&spec).unwrap();
    assert_eq!(serde_json::from_str::<LaunchSpec>(&text).unwrap(), spec);
}

#[test]
fn a_launch_reply_names_the_fence_or_the_layer() {
    let failure = LaunchFailure {
        layer: Layer::ExecutableMemory,
        reason: "permission denied".to_owned(),
    };
    assert_eq!(failure.to_string(), "executable memory: permission denied");
    assert_eq!(
        serde_json::to_value(LaunchReply::Failed(failure.clone())).unwrap(),
        json!({"failed": {"layer": "executable_memory", "reason": "permission denied"}})
    );
    let report = HostReport {
        landlock: ProbeResult::Works {
            fence: FileFence::Landlock { abi: 4 },
        },
        mount_namespace: ProbeResult::Fails(failure),
    };
    let text = serde_json::to_string(&report).unwrap();
    assert_eq!(serde_json::from_str::<HostReport>(&text).unwrap(), report);
}
