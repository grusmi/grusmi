use serde::{Serialize, Serializer};

use crate::live::printable;

const MARK: &str = "| ";
const REST: &str = "      … ";
const NARROW_REST: &str = "… ";
const ROOMY: usize = 24;
const LEAST_ROOM: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenLine {
    Own(String),
    Quoted { label: String, text: String },
}

impl ScreenLine {
    pub(crate) fn own(text: impl AsRef<str>) -> ScreenLine {
        ScreenLine::Own(printable(text.as_ref()))
    }

    pub(crate) fn quoted(label: &str, text: &str) -> ScreenLine {
        ScreenLine::Quoted {
            label: printable(label),
            text: printable(text),
        }
    }

    pub(crate) fn is_quoted(&self) -> bool {
        matches!(self, ScreenLine::Quoted { .. })
    }

    fn whole(&self) -> String {
        match self {
            ScreenLine::Own(text) => text.clone(),
            ScreenLine::Quoted { label, text } => format!("{MARK}{label}  {text}"),
        }
    }

    pub(crate) fn fitted(&self, width: Option<usize>) -> Vec<String> {
        let whole = self.whole();
        let Some(width) = width else {
            return vec![whole];
        };
        match self {
            ScreenLine::Own(text) => {
                let rest = if width < ROOMY { NARROW_REST } else { REST };
                trimmed(wrapped(text, "", rest, width), rest)
            }
            ScreenLine::Quoted { label, text } => {
                let hang = cells(label) + 2;
                if (cells(MARK) + hang) * 2 > width {
                    return wrapped(&format!("{label}  {text}"), MARK, MARK, width);
                }
                let first = format!("{MARK}{label}  ");
                let rest = format!("{MARK}{}", " ".repeat(hang));
                wrapped(text, &first, &rest, width)
            }
        }
    }
}

impl Serialize for ScreenLine {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.whole())
    }
}

pub(crate) fn fitted(lines: &[ScreenLine], width: Option<usize>) -> Vec<String> {
    lines.iter().flat_map(|line| line.fitted(width)).collect()
}

fn widest_of(c: char) -> usize {
    match c {
        '\u{0}'..='\u{10ff}'
        | '\u{2010}'..='\u{2027}'
        | '\u{2190}'..='\u{21ff}'
        | '\u{2500}'..='\u{257f}' => 1,
        _ => 2,
    }
}

fn cells(text: &str) -> usize {
    text.chars().map(widest_of).sum()
}

fn goes_with_the_one_before(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{200c}' | '\u{200d}' | '\u{20e3}' | '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}')
}

fn is_a_break(before: &str, after: &str) -> bool {
    let joins = before.ends_with(['\u{200c}', '\u{200d}']);
    !before.is_empty() && !joins && !after.starts_with(goes_with_the_one_before)
}

fn cut(text: &str, room: usize) -> usize {
    let mut taken = 0;
    let over = text.char_indices().find(|(_, c)| {
        taken += widest_of(*c);
        taken > room
    });
    let Some((over, _)) = over else {
        return text.len();
    };
    let start = text.len() - text.trim_start().len();
    let after_a_space = text[..over].rfind(' ').map(|at| at + 1);
    if let Some(at) = after_a_space.filter(|at| *at > start) {
        return at;
    }
    let mut ends = text[..over].char_indices().map(|(at, _)| at);
    let is_whole = |at: &usize| is_a_break(&text[..*at], &text[*at..]);
    if is_whole(&over) {
        return over;
    }
    ends.rfind(is_whole).unwrap_or(over)
}

fn trimmed(lines: Vec<String>, rest: &str) -> Vec<String> {
    let last = lines.len() - 1;
    let lines = lines.into_iter().enumerate();
    lines
        .map(|(index, line)| match (index, line.strip_prefix(rest)) {
            (0, _) if last == 0 => line,
            (0, _) => line.trim_end().to_owned(),
            (_, Some(piece)) if index < last => format!("{rest}{}", piece.trim()),
            (_, Some(piece)) => format!("{rest}{}", piece.trim_start()),
            (_, None) => line,
        })
        .filter(|line| line != rest)
        .collect()
}

fn wrapped(text: &str, first: &str, rest: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut left = text;
    loop {
        let start = if lines.is_empty() { first } else { rest };
        let room = width.saturating_sub(cells(start)).max(LEAST_ROOM);
        let (piece, more) = left.split_at(cut(left, room));
        lines.push(format!("{start}{piece}"));
        left = more;
        if left.is_empty() {
            return lines;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_cut_without_losing_anything() {
        for text in [
            "",
            "short",
            "a line with several words that do not fit in one row",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "a                                                 b",
            "漢字漢字漢字漢字漢字漢字漢字漢字",
            "e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}",
        ] {
            for width in 4..60 {
                let lines = wrapped(text, "> ", "> ", width);
                let pieces = lines.iter().map(|line| line.strip_prefix("> ").unwrap());
                assert_eq!(pieces.collect::<String>(), text);
                assert!(lines.iter().all(|line| cells(line) <= width), "{lines:?}");
            }
        }
    }

    #[test]
    fn what_is_drawn_as_one_stays_together() {
        let family = "👨\u{200d}👩\u{200d}👧";
        let lines = wrapped(&family.repeat(3), "", "", 12);
        assert_eq!(lines, [family; 3]);
    }

    #[test]
    fn every_piece_of_a_quoted_line_keeps_the_mark() {
        let line = ScreenLine::quoted("12", "one two three four five six");
        assert_eq!(
            line.fitted(Some(16)),
            [
                "| 12  one two ",
                "|     three ",
                "|     four five ",
                "|     six"
            ]
        );
        assert_eq!(line.fitted(None), ["| 12  one two three four five six"]);
        let far = ScreenLine::quoted("ana/a-very-long-name:12", "Think");
        assert!(
            far.fitted(Some(20))
                .iter()
                .all(|line| line.starts_with(MARK))
        );
    }

    #[test]
    fn the_rest_of_a_line_of_the_kernel_has_its_own_start() {
        let line = ScreenLine::own("  does: something that is long enough\nto break");
        assert_eq!(
            line.fitted(Some(26)),
            [
                "  does: something that is",
                "      … long enough to",
                "      … break"
            ]
        );
    }
}
