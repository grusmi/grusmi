use std::io::{PipeReader, PipeWriter, Write, pipe};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use grusmi_cli::{Answers, TerminalAnswers, Typed};

fn keyboard() -> (TerminalAnswers<PipeReader>, PipeWriter) {
    let (reader, writer) = pipe().unwrap();
    (TerminalAnswers::new(reader), writer)
}

fn polled(mut answers: TerminalAnswers<PipeReader>) -> (TerminalAnswers<PipeReader>, Typed) {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let typed = answers.poll().unwrap();
        let _ = sender.send((answers, typed));
    });
    receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("reading the answer blocked")
}

#[test]
fn a_fragment_without_its_newline_never_blocks() {
    let (answers, mut typing) = keyboard();
    typing.write_all(b"ye").unwrap();
    let (answers, typed) = polled(answers);
    assert_eq!(typed, Typed::Nothing);
    let (answers, typed) = polled(answers);
    assert_eq!(typed, Typed::Nothing);
    typing.write_all(b"s\nno\n").unwrap();
    let (answers, typed) = polled(answers);
    assert_eq!(typed, Typed::Line("yes\n".to_owned()));
    let (_, typed) = polled(answers);
    assert_eq!(typed, Typed::Line("no\n".to_owned()));
}

#[test]
fn a_character_split_between_two_reads_is_whole() {
    let (answers, mut typing) = keyboard();
    typing.write_all(&"ñ".as_bytes()[..1]).unwrap();
    let (answers, _) = polled(answers);
    typing.write_all(&"ñ\n".as_bytes()[1..]).unwrap();
    assert_eq!(polled(answers).1, Typed::Line("ñ\n".to_owned()));
}

#[test]
fn a_closed_input_gives_what_was_typed_and_then_ends() {
    let (answers, mut typing) = keyboard();
    typing.write_all(b"y").unwrap();
    drop(typing);
    let (answers, first) = polled(answers);
    let (answers, second) = polled(answers);
    assert_eq!(first, Typed::Nothing);
    assert_eq!(second, Typed::Line("y".to_owned()));
    assert_eq!(polled(answers).1, Typed::Closed);
}

#[test]
fn a_fragment_typed_before_the_question_is_discarded() {
    let (answers, mut typing) = keyboard();
    typing.write_all(b"y").unwrap();
    let (mut answers, _) = polled(answers);
    answers.discard();
    typing.write_all(b"n\n").unwrap();
    assert_eq!(polled(answers).1, Typed::Line("n\n".to_owned()));
}
