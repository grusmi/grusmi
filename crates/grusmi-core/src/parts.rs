use unicode_segmentation::UnicodeSegmentation;

const PART_LIMIT: usize = 24_000;
const EARLIEST_CUT: usize = PART_LIMIT / 3 * 2;
const DEEPEST_HEADING: usize = 6;
const SENTENCE_ENDS: [char; 4] = ['.', '!', '?', '…'];
const UNSPACED_SENTENCE_ENDS: [char; 3] = ['。', '！', '？'];
const CLOSERS: [char; 9] = ['"', '\'', ')', ']', '*', '_', '»', '”', '’'];
const UNSPACED_CLOSERS: [char; 14] = [
    '」', '』', '）', '》', '〉', '】', '〕', '〗', '］', '｝', '｣', '»', '”', '’',
];
const JOINING_SPACES: [char; 3] = ['\u{a0}', '\u{2007}', '\u{202f}'];

pub fn parts(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(reach) = limit_of(rest) {
        let (part, after) = rest.split_at(cut_of(rest, reach));
        parts.push(part);
        rest = after;
    }
    if !rest.is_empty() {
        parts.push(rest);
    }
    parts
}

fn limit_of(text: &str) -> Option<usize> {
    text.char_indices().nth(PART_LIMIT).map(|(index, _)| index)
}

#[derive(Default)]
struct Breaks {
    heading: Option<usize>,
    empty_line: Option<usize>,
    line: Option<usize>,
    sentence: Option<usize>,
    space: Option<usize>,
    whole: Option<usize>,
}

impl Breaks {
    fn best(&self) -> Option<usize> {
        self.heading
            .or(self.empty_line)
            .or(self.line)
            .or(self.sentence)
            .or(self.space)
            .or(self.whole)
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Sentence {
    #[default]
    Open,
    Ended,
    EndedWithoutSpace,
}

impl Sentence {
    fn after(self, character: char) -> Sentence {
        if UNSPACED_SENTENCE_ENDS.contains(&character) {
            return Sentence::EndedWithoutSpace;
        }
        if SENTENCE_ENDS.contains(&character) {
            return Sentence::Ended;
        }
        match self {
            Sentence::EndedWithoutSpace if UNSPACED_CLOSERS.contains(&character) => self,
            Sentence::Ended | Sentence::EndedWithoutSpace
                if character.is_whitespace() || CLOSERS.contains(&character) =>
            {
                Sentence::Ended
            }
            _ => Sentence::Open,
        }
    }

    fn closes_with(self, rest: &str) -> bool {
        self == Sentence::EndedWithoutSpace && rest.starts_with(UNSPACED_CLOSERS)
    }

    fn can_end_after(self, last: char) -> bool {
        self == Sentence::EndedWithoutSpace || self == Sentence::Ended && last.is_whitespace()
    }
}

fn cut_of(text: &str, reach: usize) -> usize {
    let mut breaks = Breaks::default();
    let mut blank_line = true;
    let mut sentence = Sentence::default();
    let mut count = 0;
    for (index, cluster) in text.grapheme_indices(true) {
        let after = index + cluster.len();
        if after > reach {
            break;
        }
        count += cluster.chars().count();
        sentence = cluster.chars().fold(sentence, Sentence::after);
        let is_blank = cluster.chars().all(char::is_whitespace);
        blank_line &= is_blank;
        let ends_line = cluster.ends_with('\n');
        let in_reach = count > EARLIEST_CUT && !sentence.closes_with(&text[after..]);
        if in_reach {
            breaks.whole = Some(after);
            if is_blank && !cluster.contains(JOINING_SPACES) {
                breaks.space = Some(after);
            }
            if cluster.ends_with(|last| sentence.can_end_after(last)) {
                breaks.sentence = Some(after);
            }
        }
        if in_reach && ends_line {
            breaks.line = Some(after);
            if blank_line {
                breaks.empty_line = Some(after);
            }
            if starts_with_heading(&text[after..]) {
                breaks.heading = Some(after);
            }
        }
        blank_line |= ends_line;
    }
    breaks.best().unwrap_or(reach)
}

fn starts_with_heading(text: &str) -> bool {
    let marks = text.bytes().take_while(|byte| *byte == b'#').count();
    (1..=DEEPEST_HEADING).contains(&marks) && text[marks..].starts_with([' ', '\t'])
}
