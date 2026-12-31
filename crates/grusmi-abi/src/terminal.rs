use crate::joined::{are_letters_that_join, has_an_emoji_style, is_an_emoji};

const EMOJI_STYLE: char = '\u{fe0f}';
const JOINER: char = '\u{200d}';
const NON_JOINER: char = '\u{200c}';
const KEYCAP: char = '\u{20e3}';

pub fn misleads_a_terminal(c: char) -> bool {
    c.is_control() || breaks_a_line(c) || changes_the_direction(c) || is_invisible(c)
}

struct Around {
    earlier: Option<char>,
    before: Option<char>,
    after: Option<char>,
}

impl Around {
    fn follows_an_emoji(&self) -> bool {
        let is_styled = self.before == Some(EMOJI_STYLE) || self.before.is_some_and(is_a_tone);
        let emoji = if is_styled { self.earlier } else { self.before };
        emoji.is_some_and(is_an_emoji)
    }

    fn joins_two_emoji(&self) -> bool {
        self.follows_an_emoji() && self.after.is_some_and(is_an_emoji)
    }

    fn is_inside_a_word(&self) -> bool {
        let letters = self.before.zip(self.after);
        letters.is_some_and(|(before, after)| are_letters_that_join(before, after))
    }

    fn is_a_keycap(&self) -> bool {
        self.before.is_some_and(|c| "0123456789#*".contains(c)) && self.after == Some(KEYCAP)
    }

    fn needs(&self, c: char) -> bool {
        match c {
            EMOJI_STYLE => self.before.is_some_and(has_an_emoji_style) || self.is_a_keycap(),
            JOINER => self.joins_two_emoji() || self.is_inside_a_word(),
            NON_JOINER => self.is_inside_a_word(),
            _ => false,
        }
    }
}

pub fn with_the_misleading(text: &str) -> impl Iterator<Item = (char, bool)> {
    let mut chars = text.chars().peekable();
    let (mut earlier, mut before) = (None, None);
    std::iter::from_fn(move || {
        let c = chars.next()?;
        let around = Around {
            earlier,
            before,
            after: chars.peek().copied(),
        };
        (earlier, before) = (before, Some(c));
        Some((c, misleads_a_terminal(c) && !around.needs(c)))
    })
}

fn is_a_tone(c: char) -> bool {
    matches!(c, '\u{1f3fb}'..='\u{1f3ff}')
}

fn breaks_a_line(c: char) -> bool {
    matches!(c, '\u{2028}' | '\u{2029}')
}

fn changes_the_direction(c: char) -> bool {
    matches!(
        c,
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200d}'
            | '\u{2060}'..='\u{2065}'
            | '\u{206a}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}
