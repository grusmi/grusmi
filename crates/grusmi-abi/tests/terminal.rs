use grusmi_abi::{misleads_a_terminal, with_the_misleading};

#[test]
fn what_moves_hides_or_breaks_text_misleads_a_terminal() {
    for c in [
        '\u{0}',
        '\n',
        '\t',
        '\u{1b}',
        '\u{7f}',
        '\u{9b}',
        '\u{ad}',
        '\u{61c}',
        '\u{180e}',
        '\u{200b}',
        '\u{200d}',
        '\u{200e}',
        '\u{200f}',
        '\u{2028}',
        '\u{2029}',
        '\u{202a}',
        '\u{202e}',
        '\u{2060}',
        '\u{2066}',
        '\u{2069}',
        '\u{206f}',
        '\u{3164}',
        '\u{fe00}',
        '\u{fe0f}',
        '\u{feff}',
        '\u{ffa0}',
        '\u{fffb}',
        '\u{e0001}',
        '\u{e0041}',
        '\u{e0100}',
        '\u{e01ef}',
        '\u{2800}',
        '\u{13430}',
        '\u{1343f}',
    ] {
        assert!(misleads_a_terminal(c), "{c:?}");
    }
}

#[test]
fn visible_text_of_any_language_does_not_mislead_a_terminal() {
    let text =
        "Año: ¿qué? 日本語 العربية עברית हिन्दी 한국어 ✓ → “ok” ⚠\u{fe0f} 👍🏽 e\u{301} \u{a0}~";
    for (c, is_misleading) in with_the_misleading(text) {
        assert!(!is_misleading, "{c:?}");
    }
}

fn hidden(text: &str) -> usize {
    let told = with_the_misleading(text);
    told.filter(|(_, hides)| *hides).count()
}

#[test]
fn the_style_of_an_emoji_is_only_visible_right_after_one() {
    for text in [
        "⚠\u{fe0f} 🌧\u{fe0f}",
        "©\u{fe0f}®\u{fe0f}™\u{fe0f}ℹ\u{fe0f}‼\u{fe0f}⁉\u{fe0f}",
        "〰\u{fe0f}〽\u{fe0f}㊗\u{fe0f}㊙\u{fe0f}",
        "1\u{fe0f}\u{20e3} #\u{fe0f}\u{20e3} *\u{fe0f}\u{20e3}",
    ] {
        assert_eq!(hidden(text), 0, "{text:?}");
    }
    for text in [
        "a\u{fe0f}",
        "\u{fe0f}",
        "1\u{fe0f}",
        "1\u{fe0f}2",
        "a\u{fe0f}\u{20e3}",
        "─\u{fe0f}",
        "⚠\u{fe0f}\u{fe0f}",
        "⚠\u{fe0e}",
        "⚠ \u{fe0f}",
        "é\u{fe01}",
    ] {
        assert_eq!(hidden(text), 1, "{text:?}");
    }
    assert_eq!(hidden("\u{2800}\u{fe0f}"), 2);
}

#[test]
fn a_joiner_is_only_visible_between_two_emoji() {
    for text in [
        "👨\u{200d}👩\u{200d}👧\u{200d}👦",
        "👩🏽\u{200d}🚀",
        "🏳\u{fe0f}\u{200d}🌈",
        "👩\u{200d}❤\u{fe0f}\u{200d}👨",
        "🤷🏽\u{200d}♀\u{fe0f}",
        "👨\u{200d}🦰",
    ] {
        assert_eq!(hidden(text), 0, "{text:?}");
    }
    for (text, count) in [
        ("👨\u{200d}", 1),
        ("\u{200d}👨", 1),
        ("👨\u{200d} 👩", 1),
        ("👨\u{200d}\u{200d}👩", 2),
        ("👨\u{200c}👩", 1),
        ("👨\u{200d}a", 1),
        ("a\u{200d}👨", 1),
        ("1\u{200d}2", 1),
        ("🏽\u{200d}👨", 1),
        ("👨\u{200d}🏽", 1),
        ("a\u{fe0f}\u{200d}👨", 2),
        ("👨\u{200d}\u{fe0f}👩", 2),
        ("🇪\u{200d}🇸", 1),
    ] {
        assert_eq!(hidden(text), count, "{text:?}");
    }
}

#[test]
fn a_joiner_is_only_visible_inside_a_word_of_a_script_that_needs_it() {
    for text in [
        "می\u{200c}خواهم کتاب\u{200c}ها را بخوانم",
        "نامه\u{200c}ای",
        "क्\u{200d}ष और क्\u{200c}ष",
        "র\u{200d}্যাম",
        "ශ්\u{200d}රී ලංකා",
        "ܐ\u{200c}ܒ",
        "ᠠ\u{200d}ᠨ",
        "ക്\u{200c}ഷ",
        "ខ្មែ\u{200c}រ",
    ] {
        assert_eq!(hidden(text), 0, "{text:?}");
    }
    for (text, count) in [
        ("a\u{200c}b", 1),
        ("a\u{200d}b", 1),
        ("ñ\u{200d}é", 1),
        ("я\u{200c}я", 1),
        ("日\u{200c}本", 1),
        ("می\u{200c} خواهم", 1),
        ("\u{200c}می", 1),
        ("می\u{200c}", 1),
        ("می\u{200c}\u{200c}خ", 2),
        ("می\u{200c}\u{200d}خ", 2),
        ("م\u{200c}a", 1),
        ("a\u{200c}م", 1),
        ("م\u{200c}क", 1),
        ("م\u{200c}،", 1),
        ("१\u{200d}२", 1),
        ("।\u{200d}क", 1),
        ("क\u{200b}ष", 1),
        ("क\u{fe0f}ष", 1),
        ("ᠠ\u{180b}", 1),
    ] {
        assert_eq!(hidden(text), count, "{text:?}");
    }
}
