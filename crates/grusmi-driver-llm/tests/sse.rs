use grusmi_driver_llm::sse::Decoder;

const STREAM: &str = ": a comment\r\ndata: {\"text\":\"información ✓\"}\r\n\r\nevent: note\nid: 7\ndata:first\ndata: second\n\n\n\ndata: [DONE]\n\n";

fn events() -> Vec<String> {
    ["{\"text\":\"información ✓\"}", "first\nsecond", "[DONE]"]
        .map(str::to_owned)
        .to_vec()
}

#[test]
fn a_whole_stream_gives_its_events() {
    assert_eq!(Decoder::default().push(STREAM.as_bytes()), Ok(events()));
}

#[test]
fn every_split_of_a_stream_gives_the_same_events() {
    let bytes = STREAM.as_bytes();
    for cut in 0..=bytes.len() {
        let mut decoder = Decoder::default();
        let mut found = decoder.push(&bytes[..cut]).unwrap();
        found.extend(decoder.push(&bytes[cut..]).unwrap());
        assert_eq!(found, events(), "cut at {cut}");
    }
    let mut decoder = Decoder::default();
    let one_by_one = bytes.chunks(1).flat_map(|byte| decoder.push(byte).unwrap());
    assert_eq!(one_by_one.collect::<Vec<_>>(), events());
}

#[test]
fn a_character_split_between_chunks_survives() {
    let text = "data: ✓\n\n".as_bytes();
    let mut decoder = Decoder::default();
    assert_eq!(decoder.push(&text[..7]), Ok(Vec::new()));
    assert_eq!(decoder.push(&text[7..]), Ok(vec!["✓".to_owned()]));
}

#[test]
fn an_event_waits_for_its_end() {
    let mut decoder = Decoder::default();
    assert_eq!(decoder.push(b"data: a\n"), Ok(Vec::new()));
    assert_eq!(decoder.push(b"\r\n"), Ok(vec!["a".to_owned()]));
}

#[test]
fn an_endless_line_is_an_error() {
    let mut decoder = Decoder::default();
    let piece = [b'x'; 64 * 1024];
    let pushed = (0..32).map(|_| decoder.push(&piece)).find(Result::is_err);
    assert!(pushed.is_some());
}

#[test]
fn an_endless_event_is_an_error() {
    let mut decoder = Decoder::default();
    let piece = format!("data: {}\n", "x".repeat(64 * 1024));
    let mut pushed = (0..32).map(|_| decoder.push(piece.as_bytes()));
    assert!(pushed.any(|pushed| pushed.is_err()));
}

#[test]
fn many_events_can_be_larger_than_the_limit_of_one() {
    let mut decoder = Decoder::default();
    let event = format!("data: {}\n\n", "x".repeat(900 * 1024));
    for _ in 0..3 {
        assert_eq!(decoder.push(event.as_bytes()).unwrap().len(), 1);
    }
}

#[test]
fn a_mark_of_byte_order_is_not_part_of_the_first_line() {
    let marked = "\u{feff}data: a\n\ndata: \u{feff}b\n\n".as_bytes();
    let expected = vec!["a".to_owned(), "\u{feff}b".to_owned()];
    assert_eq!(Decoder::default().push(marked), Ok(expected.clone()));
    let mut decoder = Decoder::default();
    let one_by_one = marked
        .chunks(1)
        .flat_map(|byte| decoder.push(byte).unwrap());
    assert_eq!(one_by_one.collect::<Vec<_>>(), expected);
}

#[test]
fn what_is_left_at_the_end_can_be_read() {
    for (text, left) in [
        ("data: a\n\n", None),
        ("data: a\n", Some("a")),
        ("data: a", Some("a")),
        ("data: a\ndata: b\r", Some("a\nb")),
        (": comment", None),
    ] {
        let mut decoder = Decoder::default();
        decoder.push(text.as_bytes()).unwrap();
        assert_eq!(decoder.finish().as_deref(), left, "{text:?}");
    }
}
