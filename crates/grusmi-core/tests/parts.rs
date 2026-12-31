use grusmi_core::parts;
use proptest::prelude::*;
use unicode_segmentation::UnicodeSegmentation;

const LIMIT: usize = 24_000;
const EARLIEST: usize = 16_000;

fn length(text: &str) -> usize {
    text.chars().count()
}

fn first_of(text: &str) -> &str {
    let cut = parts(text);
    assert_eq!(cut.concat(), text);
    assert!(cut.len() > 1, "the text was not cut");
    cut[0]
}

fn filler(characters: usize) -> String {
    "x".repeat(characters)
}

#[test]
fn an_empty_text_has_no_parts() {
    assert_eq!(parts(""), Vec::<&str>::new());
}

#[test]
fn a_text_that_fits_is_one_part() {
    let text = "é".repeat(LIMIT);
    assert_eq!(parts(&text), [text.as_str()]);
}

#[test]
fn a_text_without_a_single_break_is_cut_at_the_limit() {
    let text = "é".repeat(LIMIT * 2 + 1);
    let lengths: Vec<usize> = parts(&text).into_iter().map(length).collect();
    assert_eq!(lengths, [LIMIT, LIMIT, 1]);
}

#[test]
fn a_heading_wins_over_every_later_break() {
    let before = format!("{}\n", filler(17_000));
    let text = format!(
        "{before}## Costs\ntext\n\nmore\nA sentence. {}",
        filler(LIMIT)
    );
    assert_eq!(first_of(&text), before);
}

#[test]
fn the_last_heading_in_reach_starts_the_next_part() {
    let before = format!("{}\n# One\n{}\n###### Six\n", filler(17_000), filler(2_000));
    let text = format!("{before}# Two\n{}", filler(LIMIT));
    assert_eq!(first_of(&text), before);
}

#[test]
fn a_mark_that_is_not_a_heading_does_not_count() {
    let before = format!("{}\n\n", filler(17_000));
    let text = format!(
        "{before}#tag\n####### seven\n #indented\na # b\n{}",
        filler(LIMIT)
    );
    assert_eq!(first_of(&text), before);
}

#[test]
fn an_empty_line_wins_over_a_line_end() {
    let before = format!("{}\n \t\n\n", filler(17_000));
    let text = format!("{before}a line\nA sentence. {}", filler(LIMIT));
    assert_eq!(first_of(&text), before);
}

#[test]
fn an_empty_line_with_carriage_returns_counts() {
    let before = format!("{}\r\n\r\n", filler(17_000));
    let text = format!("{before}a line\r\n{}", filler(LIMIT));
    assert_eq!(first_of(&text), before);
}

#[test]
fn a_line_end_wins_over_a_sentence() {
    let before = format!("{}\r\n", filler(17_000));
    let text = format!("{before}A sentence. {}", filler(LIMIT));
    assert_eq!(first_of(&text), before);
}

#[test]
fn a_sentence_ends_after_its_quotes_and_spaces() {
    let before = format!("{} \u{201c}Done?\u{201d}  ", filler(17_000));
    let text = format!("{before}Pay 3.14 now {}", filler(LIMIT));
    assert_eq!(first_of(&text), before);
}

#[test]
fn a_sentence_without_spaces_ends_at_its_full_stop() {
    let before = format!("{}。", "字".repeat(17_000));
    let text = format!("{before}{}", "字".repeat(LIMIT));
    assert_eq!(first_of(&text), before);
}

#[test]
fn a_break_in_the_first_two_thirds_is_ignored() {
    let early = "\n# Early ";
    let text = format!("{}{early}{}", filler(EARLIEST - early.len()), filler(LIMIT));
    assert_eq!(length(first_of(&text)), LIMIT);
}

#[test]
fn a_break_exactly_at_the_limit_is_used() {
    let before = format!("{}\n\n{}\n", filler(17_000), filler(LIMIT - 17_003));
    assert_eq!(length(&before), LIMIT);
    let text = format!("{before}# Next\n{}", filler(LIMIT));
    assert_eq!(first_of(&text), before);
}

#[test]
fn a_carriage_return_is_never_parted_from_its_line_end() {
    let text = format!("{}\r\n{}", filler(LIMIT - 1), filler(LIMIT));
    assert_eq!(first_of(&text), filler(LIMIT - 1));
    let sentence = format!("{}.", filler(LIMIT - 2));
    let text = format!("{sentence}\r\n{}", filler(LIMIT));
    assert_eq!(first_of(&text), sentence);
}

const FAMILY: &str = "👨\u{200d}👩\u{200d}👧\u{200d}👦";

#[test]
fn a_character_of_several_marks_is_never_cut() {
    for whole in ["e\u{301}", FAMILY, "🇪🇸", "\u{1112}\u{1161}\u{11ab}", "\r\n"] {
        let text = format!("{}{whole}tail", filler(LIMIT - 1));
        assert_eq!(first_of(&text), filler(LIMIT - 1), "{whole:?}");
    }
    let space = format!("{} \u{301}{}", filler(17_000), filler(LIMIT));
    assert_eq!(first_of(&space), &space[..LIMIT + 1]);
}

#[test]
fn a_character_longer_than_a_part_is_cut_at_the_limit() {
    let text = format!("e{}", "\u{301}".repeat(LIMIT));
    assert_eq!(length(first_of(&text)), LIMIT);
}

#[test]
fn a_closing_mark_without_spaces_stays_with_its_sentence() {
    for closed in ["。」", "！』", "？）", "。》", "。】", "。”", "。」』"] {
        let before = format!("{}{closed}", "漢".repeat(20_000));
        let text = format!("{before}{}", "字".repeat(LIMIT));
        assert_eq!(first_of(&text), before);
    }
    let at_the_limit = format!("{}。」", "漢".repeat(LIMIT - 1));
    let text = format!("{at_the_limit}{}", "字".repeat(LIMIT));
    assert!(!parts(&text)[1].starts_with('」'));
}

#[test]
fn without_a_line_end_or_a_sentence_the_last_space_wins() {
    let codes: Vec<String> = (0..3_000).map(|code| format!("DEC-{code:04}")).collect();
    let text = codes.join(" ");
    let cut = parts(&text);
    assert_eq!(cut.concat(), text);
    assert!(cut.len() > 1);
    let kept: Vec<&str> = cut
        .iter()
        .flat_map(|part| part.split_whitespace())
        .collect();
    assert_eq!(kept, codes);
}

#[test]
fn a_space_that_joins_its_words_is_no_place_to_cut() {
    let text = format!("{} 10\u{a0}000{}", filler(20_000), filler(LIMIT));
    assert_eq!(first_of(&text), format!("{} ", filler(20_000)));
}

fn piece() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => (1..12_000_usize).prop_map(filler),
        2 => (1..9_000_usize).prop_map(|count| "ñ字🦀".repeat(count / 3 + 1)),
        1 => (1..9_000_usize).prop_map(|count| "\r\n".repeat(count)),
        1 => (1..9_000_usize).prop_map(|count| " ".repeat(count)),
        2 => Just("\n# Title\n".to_owned()),
        2 => Just("\r\n\r\n".to_owned()),
        2 => Just("\n".to_owned()),
        2 => Just("\r".to_owned()),
        2 => Just("One. Two! ".to_owned()),
        2 => (1..5_000_usize).prop_map(|count| "e\u{301}".repeat(count)),
        2 => (1..1_000_usize).prop_map(|count| FAMILY.repeat(count)),
        2 => (1..2_000_usize).prop_map(|count| "終わる。」".repeat(count)),
        2 => (1..2_000_usize).prop_map(|count| "DEC-0001 ".repeat(count)),
        2 => ".{0,40}",
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn parts_are_the_whole_text_in_order_and_within_the_limit(
        pieces in prop::collection::vec(piece(), 0..24),
    ) {
        let text = pieces.concat();
        let cut = parts(&text);
        prop_assert_eq!(cut.concat(), text.as_str());
        let clusters: usize = cut.iter().map(|part| part.graphemes(true).count()).sum();
        prop_assert_eq!(clusters, text.graphemes(true).count());
        for (index, part) in cut.iter().enumerate() {
            prop_assert!(!part.is_empty());
            prop_assert!(length(part) <= LIMIT);
            prop_assert!(index + 1 == cut.len() || length(part) > EARLIEST);
            let next = cut.get(index + 1).copied().unwrap_or_default();
            prop_assert!(!(part.ends_with('。') && next.starts_with('」')));
        }
        prop_assert_eq!(parts(&text), cut);
    }
}
