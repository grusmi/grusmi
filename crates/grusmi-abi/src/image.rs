use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Message;

pub const LARGEST_IMAGE: usize = 8 * 1024 * 1024;

const LONGEST_SIDE: u32 = 16_384;
const MOST_PIXELS: u64 = 50_000_000;
const HASH_LENGTH: usize = 64;
const PNG_START: &[u8] = b"\x89PNG\r\n\x1a\n";
const PNG_AROUND_A_CHUNK: usize = 12;
const JPEG_START: &[u8] = b"\xff\xd8\xff";
const JPEG_SCAN: u8 = 0xda;
const JPEG_END: u8 = 0xd9;
const WEBP_HEAD: usize = 12;
const WEBP_FRAME_HEAD: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
}

impl ImageFormat {
    const ALL: [ImageFormat; 3] = [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Webp];

    pub fn media_type(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Webp => "image/webp",
        }
    }

    fn of(bytes: &[u8]) -> Option<ImageFormat> {
        if bytes.starts_with(PNG_START) {
            Some(ImageFormat::Png)
        } else if bytes.starts_with(JPEG_START) {
            Some(ImageFormat::Jpeg)
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..WEBP_HEAD) == Some(b"WEBP") {
            Some(ImageFormat::Webp)
        } else {
            None
        }
    }

    fn outline(self, bytes: &[u8]) -> Option<Outline> {
        match self {
            ImageFormat::Png => png_outline(bytes),
            ImageFormat::Jpeg => jpeg_outline(bytes),
            ImageFormat::Webp => webp_outline(bytes),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Size {
    width: u32,
    height: u32,
}

impl Size {
    fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    fn is_too_large(self) -> bool {
        self.width.max(self.height) > LONGEST_SIDE
            || u64::from(self.width) * u64::from(self.height) > MOST_PIXELS
    }
}

#[derive(Default)]
struct Outline {
    sizes: Vec<Size>,
    has_pixels: bool,
}

impl Outline {
    fn sized(&mut self, size: Option<Size>) {
        self.sizes.push(size.unwrap_or_default());
    }

    fn check(&self) -> Result<(), String> {
        let is_missing = self.sizes.is_empty() || self.sizes.iter().any(|size| size.is_empty());
        if is_missing || !self.has_pixels {
            return Err("is an image without its size or its pixels".to_owned());
        }
        match self.sizes.iter().find(|size| size.is_too_large()) {
            Some(Size { width, height }) => Err(format!(
                "is {width}x{height} pixels; an image has {LONGEST_SIDE} a side and {} million in all at most",
                MOST_PIXELS / 1_000_000
            )),
            None => Ok(()),
        }
    }
}

fn png_outline(bytes: &[u8]) -> Option<Outline> {
    let mut outline = Outline::default();
    let mut rest = bytes.get(PNG_START.len()..)?;
    loop {
        let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let chunk = rest.get(..PNG_AROUND_A_CHUNK.checked_add(length)?)?;
        let body = &chunk[8..8 + length];
        match &chunk[4..8] {
            b"IHDR" => outline.sized(png_size(body)),
            b"IDAT" if !outline.sizes.is_empty() => outline.has_pixels |= !body.is_empty(),
            b"IEND" => return Some(outline),
            _ => {}
        }
        rest = &rest[chunk.len()..];
    }
}

fn png_size(header: &[u8]) -> Option<Size> {
    let side = |at: usize| Some(u32::from_be_bytes(header.get(at..at + 4)?.try_into().ok()?));
    Some(Size {
        width: side(0)?,
        height: side(4)?,
    })
}

fn is_a_frame(marker: u8) -> bool {
    matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc)
}

fn jpeg_outline(bytes: &[u8]) -> Option<Outline> {
    let mut outline = Outline::default();
    let mut at = 2;
    loop {
        while *bytes.get(at)? != 0xff {
            at += 1;
        }
        while *bytes.get(at)? == 0xff {
            at += 1;
        }
        let marker = *bytes.get(at)?;
        at += 1;
        match marker {
            JPEG_END => return Some(outline),
            0x00 | 0x01 | 0xd0..=0xd8 => {}
            _ => {
                let length =
                    usize::from(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
                let segment = bytes.get(at..at + length)?;
                if is_a_frame(marker) {
                    outline.sized(jpeg_size(segment));
                }
                at += length;
                if marker == JPEG_SCAN {
                    outline.has_pixels |= !outline.sizes.is_empty();
                } else if *bytes.get(at)? != 0xff {
                    return None;
                }
            }
        }
    }
}

fn jpeg_size(frame: &[u8]) -> Option<Size> {
    let side = |at: usize| Some(u16::from_be_bytes(frame.get(at..at + 2)?.try_into().ok()?));
    Some(Size {
        width: side(5)?.into(),
        height: side(3)?.into(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WebpLevel {
    File,
    Frame,
}

fn webp_outline(bytes: &[u8]) -> Option<Outline> {
    let length = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
    let whole = bytes.get(..8usize.checked_add(length as usize)?)?;
    let mut outline = Outline::default();
    let chunks = whole.get(WEBP_HEAD..).unwrap_or_default();
    outline.read_webp(chunks, WebpLevel::File);
    Some(outline)
}

fn webp_chunk(bytes: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let length = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    let end = 8usize.checked_add(length)?;
    let rest = bytes.get(end + length % 2..).unwrap_or_default();
    Some((&bytes[..4], bytes.get(8..end)?, rest))
}

impl Outline {
    fn read_webp(&mut self, mut rest: &[u8], level: WebpLevel) {
        while let Some((kind, body, after)) = webp_chunk(rest) {
            match kind {
                b"VP8X" => self.sized(webp_canvas(body, 4)),
                b"ANMF" if level == WebpLevel::File => {
                    self.sized(webp_canvas(body, 6));
                    let chunks = body.get(WEBP_FRAME_HEAD..).unwrap_or_default();
                    self.read_webp(chunks, WebpLevel::Frame);
                }
                b"VP8 " => {
                    self.sized(webp_lossy_size(body));
                    self.has_pixels = true;
                }
                b"VP8L" => {
                    self.sized(webp_lossless_size(body));
                    self.has_pixels = true;
                }
                _ => {}
            }
            rest = after;
        }
    }
}

fn webp_canvas(body: &[u8], start: usize) -> Option<Size> {
    let side = |at: usize| {
        let &[low, middle, high] = body.get(at..at + 3)? else {
            return None;
        };
        Some(u32::from_le_bytes([low, middle, high, 0]) + 1)
    };
    Some(Size {
        width: side(start)?,
        height: side(start + 3)?,
    })
}

fn webp_lossy_size(body: &[u8]) -> Option<Size> {
    let side = |at: usize| {
        let written = u16::from_le_bytes(body.get(at..at + 2)?.try_into().ok()?);
        Some(u32::from(written & 0x3fff))
    };
    Some(Size {
        width: side(6)?,
        height: side(8)?,
    })
}

fn webp_lossless_size(body: &[u8]) -> Option<Size> {
    let sides = u32::from_le_bytes(body.get(1..5)?.try_into().ok()?);
    Some(Size {
        width: (sides & 0x3fff) + 1,
        height: ((sides >> 14) & 0x3fff) + 1,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImageRef {
    pub format: ImageFormat,
    pub size: u64,
    pub hash: String,
}

fn hash_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl ImageRef {
    pub fn of(bytes: &[u8]) -> Result<ImageRef, String> {
        if bytes.is_empty() {
            return Err("is empty".to_owned());
        }
        if bytes.len() > LARGEST_IMAGE {
            return Err("is larger than 8 MiB".to_owned());
        }
        let format =
            ImageFormat::of(bytes).ok_or_else(|| "is not a PNG, JPEG or WebP image".to_owned())?;
        format
            .outline(bytes)
            .ok_or_else(|| "is an image that was cut".to_owned())?
            .check()?;
        Ok(ImageRef {
            format,
            size: bytes.len() as u64,
            hash: hash_of(bytes),
        })
    }
}

impl fmt::Display for ImageRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ImageRef { format, size, hash } = self;
        write!(
            formatter,
            "{}, {size} bytes, sha256 {hash}",
            format.media_type()
        )
    }
}

fn is_a_hash(text: &str) -> bool {
    text.len() == HASH_LENGTH && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl FromStr for ImageRef {
    type Err = String;

    fn from_str(text: &str) -> Result<ImageRef, String> {
        let read = || {
            let (media_type, rest) = text.split_once(", ")?;
            let (size, hash) = rest.split_once(" bytes, sha256 ")?;
            Some(ImageRef {
                format: ImageFormat::ALL
                    .into_iter()
                    .find(|format| format.media_type() == media_type)?,
                size: size.parse().ok()?,
                hash: is_a_hash(hash).then(|| hash.to_owned())?,
            })
        };
        read().ok_or_else(|| "it does not name an image".to_owned())
    }
}

impl TryFrom<String> for ImageRef {
    type Error = String;

    fn try_from(text: String) -> Result<ImageRef, String> {
        text.parse()
    }
}

impl From<ImageRef> for String {
    fn from(image: ImageRef) -> String {
        image.to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageImage {
    pub name: String,
    pub at: usize,
    pub image: ImageRef,
    #[serde(skip)]
    pub content: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessagePart<'m> {
    Text(&'m str),
    Image(&'m MessageImage),
}

impl Message {
    pub fn parts(&self) -> Result<Vec<MessagePart<'_>>, String> {
        let text = self.text.as_deref().unwrap_or_default();
        let mut parts = Vec::new();
        let mut read = 0;
        for image in &self.images {
            let before = text.get(read..image.at).ok_or_else(|| {
                format!(
                    "the image `{}` is not inside the text of its message",
                    image.name
                )
            })?;
            if !before.is_empty() {
                parts.push(MessagePart::Text(before));
            }
            parts.push(MessagePart::Image(image));
            read = image.at;
        }
        if read < text.len() {
            parts.push(MessagePart::Text(&text[read..]));
        }
        Ok(parts)
    }
}
