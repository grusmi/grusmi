const PNG_START: &[u8] = b"\x89PNG\r\n\x1a\n";
const PNG_DOT: &[u8] = b"\x78\x01\x01\x04\x00\xfb\xff\x00\xc8\x1e\x1e\x02\xb6\x01\x05";
const JPEG_TABLES: &[u8] = &[
    0xff, 0xdb, 0, 67, 0, 0x50, 0x37, 0x3c, 0x46, 0x3c, 0x32, 0x50, 0x46, 0x41, 0x46, 0x5a, 0x55,
    0x50, 0x5f, 0x78, 0xc8, 0x82, 0x78, 0x6e, 0x6e, 0x78, 0xf5, 0xaf, 0xb9, 0x91, 0xc8, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xc4, 0, 20, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    3, 0xff, 0xc4, 0, 20, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];
const JPEG_FRAME: &[u8] = &[0xff, 0xc0, 0, 11, 8, 0, 2, 0, 3, 1, 1, 17, 0];
const JPEG_SCAN: &[u8] = &[0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 0x27, 0xff, 0xd9];
const WEBP_DOT: &[u8] = b"\x2f\x02\x40\x00\x00\x07\x50\x8f\x22\xd7\xa3\xff\x81\x88\xe8\x7f\x00";

const CRC: [u32; 256] = crc_table();

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut value = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ (0xedb8_8320 * (value & 1));
            bit += 1;
        }
        table[byte] = value;
        byte += 1;
    }
    table
}

fn length_of(body: &[u8]) -> u32 {
    u32::try_from(body.len()).expect("a part of a test image is small")
}

pub fn png_chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = length_of(body).to_be_bytes().to_vec();
    bytes.extend_from_slice(kind);
    bytes.extend_from_slice(body);
    let crc = bytes[4..].iter().fold(u32::MAX, |crc, byte| {
        (crc >> 8) ^ CRC[usize::from(crc.to_le_bytes()[0] ^ byte)]
    });
    bytes.extend_from_slice(&(!crc).to_be_bytes());
    bytes
}

pub fn png_of(chunks: &[Vec<u8>]) -> Vec<u8> {
    [PNG_START, &chunks.concat()].concat()
}

pub fn png_head(width: u32, height: u32) -> Vec<u8> {
    let sides = [width.to_be_bytes(), height.to_be_bytes()].concat();
    png_chunk(b"IHDR", &[&sides[..], &[8, 2, 0, 0, 0]].concat())
}

pub fn png(note: &[u8]) -> Vec<u8> {
    png_of(&[
        png_head(1, 1),
        png_chunk(b"noTe", note),
        png_chunk(b"IDAT", PNG_DOT),
        png_chunk(b"IEND", &[]),
    ])
}

pub fn jpeg(note: &[u8]) -> Vec<u8> {
    let length = u16::try_from(note.len() + 2).expect("a note of a test image is small");
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xfe];
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(note);
    for part in [JPEG_TABLES, JPEG_FRAME, JPEG_SCAN] {
        bytes.extend_from_slice(part);
    }
    bytes
}

pub fn webp_chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = kind.to_vec();
    bytes.extend_from_slice(&length_of(body).to_le_bytes());
    bytes.extend_from_slice(body);
    bytes.resize(bytes.len().next_multiple_of(2), 0);
    bytes
}

pub fn webp_of(chunks: &[Vec<u8>]) -> Vec<u8> {
    let body = [b"WEBP", &chunks.concat()[..]].concat();
    webp_chunk(b"RIFF", &body)
}

pub fn webp(note: &[u8]) -> Vec<u8> {
    webp_of(&[webp_chunk(b"VP8L", WEBP_DOT), webp_chunk(b"noTe", note)])
}
