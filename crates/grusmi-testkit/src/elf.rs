const HEADER: usize = 64;
const PROGRAM_HEADER: usize = 56;
const STACK: [u8; 4] = [0x51, 0xe5, 0x74, 0x64];
const INTERPRETER: [u8; 4] = [3, 0, 0, 0];

fn elf_with(segment: [u8; 4], machine: u8, tag: &str) -> Vec<u8> {
    let mut image = vec![0; HEADER + PROGRAM_HEADER];
    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    image[16] = 3;
    image[18] = machine;
    image[32] = HEADER as u8;
    image[52] = HEADER as u8;
    image[54] = PROGRAM_HEADER as u8;
    image[56] = 1;
    image[HEADER..HEADER + 4].copy_from_slice(&segment);
    image.extend(tag.as_bytes());
    image
}

pub fn static_elf(machine: &str, tag: &str) -> Vec<u8> {
    elf_with(STACK, if machine == "aarch64" { 183 } else { 62 }, tag)
}

pub fn dynamic_elf(tag: &str) -> Vec<u8> {
    elf_with(INTERPRETER, 62, tag)
}
