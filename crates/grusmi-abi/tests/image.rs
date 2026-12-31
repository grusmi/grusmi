use grusmi_abi::{
    ImageFormat, ImageRef, LARGEST_IMAGE, Message, MessageImage, MessagePart, Schema,
};
use grusmi_testkit::images::{jpeg, png, png_chunk, png_head, png_of, webp, webp_chunk, webp_of};
use serde_json::{Value, json};

fn problem(bytes: &[u8]) -> String {
    ImageRef::of(bytes).unwrap_err()
}

fn shown(name: &str, at: usize) -> MessageImage {
    let content = png(name.as_bytes());
    MessageImage {
        name: name.to_owned(),
        at,
        image: ImageRef::of(&content).unwrap(),
        content,
    }
}

#[test]
fn the_first_bytes_say_the_format() {
    let cases = [
        (png(b"x"), ImageFormat::Png, "image/png"),
        (jpeg(b"x"), ImageFormat::Jpeg, "image/jpeg"),
        (webp(b"x"), ImageFormat::Webp, "image/webp"),
    ];
    for (bytes, format, media_type) in cases {
        let image = ImageRef::of(&bytes).unwrap();
        assert_eq!(image.format, format);
        assert_eq!(image.format.media_type(), media_type);
        assert_eq!(image.size, bytes.len() as u64);
        assert_eq!(image.hash.len(), 64);
    }
}

#[test]
fn what_is_not_an_image_is_refused() {
    let gif = b"GIF89a\x01\x00\x01\x00".as_slice();
    let wave = b"RIFF\x04\x00\x00\x00WAVE".as_slice();
    for bytes in [b"hello".as_slice(), gif, wave, b"\x89PNG", b"\xff"] {
        assert_eq!(problem(bytes), "is not a PNG, JPEG or WebP image");
    }
    assert_eq!(problem(b""), "is empty");
}

#[test]
fn an_image_cut_anywhere_is_refused() {
    let made = [
        (png(b"a note"), 8),
        (jpeg(b"a note"), 3),
        (webp(b"a note"), 12),
    ];
    let real = REAL.map(|(content, format)| {
        let start = match format {
            ImageFormat::Png => 8,
            ImageFormat::Jpeg => 3,
            ImageFormat::Webp => 12,
        };
        (content.to_vec(), start)
    });
    for (whole, start) in made.into_iter().chain(real) {
        for end in 1..start {
            assert_eq!(problem(&whole[..end]), "is not a PNG, JPEG or WebP image");
        }
        for end in start..whole.len() {
            assert_eq!(problem(&whole[..end]), "is an image that was cut", "{end}");
        }
    }
}

const REAL: [(&[u8], ImageFormat); 7] = [
    (include_bytes!("real/dot.png"), ImageFormat::Png),
    (include_bytes!("real/dot.jpg"), ImageFormat::Jpeg),
    (include_bytes!("real/progressive.jpg"), ImageFormat::Jpeg),
    (include_bytes!("real/lossy.webp"), ImageFormat::Webp),
    (include_bytes!("real/lossless.webp"), ImageFormat::Webp),
    (include_bytes!("real/alpha.webp"), ImageFormat::Webp),
    (include_bytes!("real/animated.webp"), ImageFormat::Webp),
];

#[test]
fn the_images_that_programs_write_are_taken() {
    for (content, format) in REAL {
        assert_eq!(ImageRef::of(content).unwrap().format, format);
    }
}

fn resized_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut content = jpeg(b"");
    let frame = content
        .windows(2)
        .position(|pair| pair == [0xff, 0xc0])
        .unwrap();
    let sides = [height.to_be_bytes(), width.to_be_bytes()].concat();
    content.splice(frame + 5..frame + 9, sides);
    content
}

fn sized_png(width: u32, height: u32) -> Vec<u8> {
    let end = png_chunk(b"IEND", &[]);
    png_of(&[png_head(width, height), png_chunk(b"IDAT", b"x"), end])
}

fn lossless(width: u32, height: u32) -> Vec<u8> {
    let sides = (width - 1) | ((height - 1) << 14);
    webp_chunk(b"VP8L", &[&[0x2f], &sides.to_le_bytes()[..], b"x"].concat())
}

fn lossy(width: u16, height: u16) -> Vec<u8> {
    let sides = [width.to_le_bytes(), height.to_le_bytes()].concat();
    let start = [0x70, 1, 0, 0x9d, 1, 0x2a];
    webp_chunk(b"VP8 ", &[&start[..], &sides, b"x"].concat())
}

fn canvas(width: u32, height: u32) -> Vec<u8> {
    let side = |side: u32| (side - 1).to_le_bytes()[..3].to_vec();
    let body = [vec![0; 4], side(width), side(height)].concat();
    webp_chunk(b"VP8X", &body)
}

fn animated(width: u32, height: u32, frame: &[u8]) -> Vec<u8> {
    let side = |side: u32| (side - 1).to_le_bytes()[..3].to_vec();
    let sides = [vec![0; 6], side(width), side(height), vec![0; 4]].concat();
    webp_chunk(b"ANMF", &[&sides[..], frame].concat())
}

#[test]
fn an_image_has_sixteen_thousand_pixels_a_side_and_fifty_million_in_all() {
    for fits in [
        sized_png(16_384, 3_051),
        sized_png(1, 16_384),
        resized_jpeg(3_051, 16_384),
        webp_of(&[lossless(16_384, 3_051)]),
        webp_of(&[canvas(10_000, 5_000), lossy(1, 1)]),
    ] {
        assert!(ImageRef::of(&fits).is_ok());
    }
    let too_large = [
        (sized_png(65_535, 65_535), "65535x65535"),
        (sized_png(16_385, 1), "16385x1"),
        (sized_png(16_384, 3_052), "16384x3052"),
        (sized_png(u32::MAX, u32::MAX), "4294967295x4294967295"),
        (resized_jpeg(1, 16_385), "1x16385"),
        (resized_jpeg(65_535, 65_535), "65535x65535"),
        (webp_of(&[lossless(16_384, 16_384)]), "16384x16384"),
        (webp_of(&[lossy(16_383, 16_383)]), "16383x16383"),
        (
            webp_of(&[canvas(1 << 24, 1 << 24), lossy(1, 1)]),
            "16777216x16777216",
        ),
        (
            webp_of(&[canvas(1, 1), lossy(16_383, 16_383)]),
            "16383x16383",
        ),
        (
            webp_of(&[canvas(1, 1), animated(1, 1, &lossless(16_384, 16_384))]),
            "16384x16384",
        ),
        (
            webp_of(&[canvas(1, 1), animated(1 << 24, 1, &lossless(1, 1))]),
            "16777216x1",
        ),
    ];
    for (content, size) in too_large {
        assert_eq!(
            problem(&content),
            format!("is {size} pixels; an image has 16384 a side and 50 million in all at most")
        );
    }
}

#[test]
fn a_frame_inside_a_frame_is_not_read() {
    let frames = 200_000;
    let head = |inside: usize| {
        let length = u32::try_from(16 + inside * 24).unwrap();
        [b"ANMF", &length.to_le_bytes()[..], &[0; 16]].concat()
    };
    let nested: Vec<u8> = (0..frames).rev().flat_map(head).collect();
    assert_eq!(
        problem(&webp_of(&[canvas(1, 1), nested])),
        "is an image without its size or its pixels"
    );
}

#[test]
fn an_image_without_its_size_or_its_pixels_is_refused() {
    let end = || png_chunk(b"IEND", &[]);
    let pixels = || png_chunk(b"IDAT", b"x");
    let mut no_scan = jpeg(b"");
    let scan = no_scan.len() - 13;
    no_scan.drain(scan..scan + 11);
    let mut no_frame = jpeg(b"");
    no_frame.drain(scan - 13..scan);
    for content in [
        png_of(&[end()]),
        png_of(&[pixels(), end()]),
        png_of(&[png_head(1, 1), end()]),
        png_of(&[png_head(1, 1), png_chunk(b"IDAT", b""), end()]),
        png_of(&[pixels(), png_head(1, 1), end()]),
        png_of(&[png_chunk(b"IHDR", b"short"), pixels(), end()]),
        sized_png(0, 1),
        sized_png(1, 0),
        b"\xff\xd8\xff\xd9".to_vec(),
        no_scan,
        no_frame,
        resized_jpeg(0, 1),
        resized_jpeg(1, 0),
        b"RIFF\x00\x00\x00\x00WEBP".to_vec(),
        b"RIFF\x05\x00\x00\x00WEBPx".to_vec(),
        webp_of(&[]),
        webp_of(&[canvas(1, 1)]),
        webp_of(&[canvas(1, 1), webp_chunk(b"ALPH", b"x")]),
        webp_of(&[webp_chunk(b"noTe", b"x")]),
        webp_of(&[webp_chunk(b"VP8L", b"")]),
        webp_of(&[webp_chunk(b"VP8 ", b"short")]),
        webp_of(&[canvas(1, 1), animated(1, 1, b"")]),
        webp_of(&[canvas(1, 1), animated(1, 1, &canvas(1, 1))]),
    ] {
        assert_eq!(
            problem(&content),
            "is an image without its size or its pixels",
            "{content:x?}"
        );
    }
}

#[test]
fn bytes_after_the_end_of_an_image_are_not_a_problem() {
    for mut bytes in [png(b"x"), jpeg(b"x"), webp(b"x")] {
        bytes.extend_from_slice(b"trailer");
        assert!(ImageRef::of(&bytes).is_ok());
    }
}

#[test]
fn an_image_takes_eight_mebibytes_at_most() {
    let empty = png(b"").len();
    let largest = png(&vec![7; LARGEST_IMAGE - empty]);
    assert_eq!(largest.len(), LARGEST_IMAGE);
    assert!(ImageRef::of(&largest).is_ok());
    let larger = png(&vec![7; LARGEST_IMAGE - empty + 1]);
    assert_eq!(problem(&larger), "is larger than 8 MiB");
}

#[test]
fn the_reference_is_a_text_that_reads_back() {
    let image = ImageRef::of(&png(b"x")).unwrap();
    let text = image.to_string();
    assert_eq!(
        text,
        format!("image/png, {} bytes, sha256 {}", image.size, image.hash)
    );
    assert_eq!(text.parse(), Ok(image.clone()));
    assert_eq!(serde_json::to_value(&image).unwrap(), json!(text));
    assert_eq!(
        serde_json::from_value::<ImageRef>(json!(text)).unwrap(),
        image
    );
}

#[test]
fn a_reference_cannot_name_another_place() {
    let hash = "0".repeat(64);
    for text in [
        String::new(),
        format!("image/gif, 5 bytes, sha256 {hash}"),
        format!("image/png, many bytes, sha256 {hash}"),
        "image/png, 5 bytes, sha256 ../../owner.json".to_owned(),
        format!("image/png, 5 bytes, sha256 {}", "A".repeat(64)),
        format!("image/png, 5 bytes, sha256 {hash} "),
    ] {
        assert!(text.parse::<ImageRef>().is_err(), "{text}");
    }
}

#[test]
fn the_type_of_an_image_only_takes_a_reference() {
    let text = Value::from(ImageRef::of(&png(b"x")).unwrap().to_string());
    assert_eq!(Schema::Image.describe(), "an image");
    assert_eq!(Schema::Image.accept(&text), Ok(text.clone()));
    assert_eq!(Schema::Image.check(&text), Ok(text));
    assert_eq!(
        Schema::Image.accept(&json!("a red box")),
        Err("the result must be an image".to_owned())
    );
}

#[test]
fn the_type_of_an_image_reads_back_from_its_schema() {
    let written = serde_json::to_value(Schema::Image).unwrap();
    assert_eq!(written, json!({ "type": "string", "title": "image" }));
    assert_eq!(
        serde_json::from_value::<Schema>(written).unwrap(),
        Schema::Image
    );
}

#[test]
fn a_message_is_read_in_order_with_its_images_in_place() {
    let mut message = Message::user("before áafter");
    message.images = vec![shown("one", 7), shown("two", 9)];
    let parts = message.parts().unwrap();
    assert_eq!(
        parts,
        [
            MessagePart::Text("before "),
            MessagePart::Image(&message.images[0]),
            MessagePart::Text("á"),
            MessagePart::Image(&message.images[1]),
            MessagePart::Text("after"),
        ]
    );
}

#[test]
fn an_image_outside_the_text_is_refused() {
    let text = "áb";
    for places in [vec![1], vec![4], vec![3, 2]] {
        let mut message = Message::user(text);
        message.images = places.iter().map(|at| shown("one", *at)).collect();
        assert_eq!(
            message.parts(),
            Err("the image `one` is not inside the text of its message".to_owned())
        );
    }
}

#[test]
fn the_log_keeps_the_reference_and_never_the_content() {
    let mut message = Message::user("look");
    message.images = vec![shown("photo", 4)];
    let written = serde_json::to_value(&message).unwrap();
    assert_eq!(
        written["images"],
        json!([{ "name": "photo", "at": 4, "image": message.images[0].image.to_string() }])
    );
    let plain = serde_json::to_value(Message::user("look")).unwrap();
    assert!(plain.get("images").is_none());
}

#[test]
fn a_schema_cannot_hide_an_image_inside_another() {
    let image = json!({ "type": "string", "title": "image" });
    let list = json!({ "type": "array", "items": image });
    assert_eq!(
        serde_json::from_value::<Schema>(list)
            .unwrap_err()
            .to_string(),
        "a list of a schema can only hold simple values"
    );
    let record = json!({
        "type": "object",
        "title": "note",
        "properties": { "photo": image },
        "required": ["photo"],
        "additionalProperties": false
    });
    assert_eq!(
        serde_json::from_value::<Schema>(record)
            .unwrap_err()
            .to_string(),
        "a field of a schema cannot be an image"
    );
}
