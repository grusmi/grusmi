use grusmi_abi::{ImageRef, Message, MessageImage};
use grusmi_proto::driver;
use grusmi_testkit::images::png;

fn message() -> Message {
    let content = png(b"photo");
    Message {
        images: vec![MessageImage {
            name: "photo".to_owned(),
            at: "¿Qué? ".len(),
            image: ImageRef::of(&content).unwrap(),
            content,
        }],
        ..Message::user("¿Qué? Di qué ves")
    }
}

fn problem(wire: driver::Message) -> String {
    Message::try_from(wire).unwrap_err().to_string()
}

#[test]
fn an_image_survives_the_wire_with_its_place() {
    let wire = driver::Message::from(message());
    assert_eq!(wire.images[0].media_type, "image/png");
    assert_eq!(Message::try_from(wire), Ok(message()));
}

#[test]
fn a_message_without_images_travels_as_before() {
    assert!(driver::Message::from(Message::user("hi")).images.is_empty());
}

#[test]
fn an_image_that_is_not_whole_or_has_no_place_is_refused() {
    let mut empty = driver::Message::from(message());
    empty.images[0].content.clear();
    assert_eq!(problem(empty), "the image `photo` is empty");
    let mut lost = driver::Message::from(message());
    lost.images[0].text_offset = 3;
    lost.text = Some("ñé".to_owned());
    assert_eq!(
        problem(lost),
        "the image `photo` is not inside the text of its message"
    );
}
