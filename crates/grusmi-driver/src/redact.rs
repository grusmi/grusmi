use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use grusmi_abi::{misleads_a_terminal, with_the_misleading};
use grusmi_hal::DriverError;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader};
use tokio::time::{Instant, sleep_until};

use crate::error::TRUNCATED;

const HIDDEN: &str = "[secret]";
const LINE_LIMIT: usize = 4 * 1024;
const LINES_PER_SECOND: u32 = 100;
const BYTES_PER_SECOND: usize = 1024 * 1024;
const SECOND: Duration = Duration::from_secs(1);
const SHORTEST_PIECE: usize = 6;
const SHORTEST_CUT: usize = 4;
const WIDEST_ESCAPE: usize = 12;
const MOST_LATE: usize = 8;
const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[derive(Clone)]
struct Letter {
    plain: char,
    escaped: Vec<String>,
}

impl From<char> for Letter {
    fn from(plain: char) -> Letter {
        Letter {
            plain,
            escaped: escapes(plain),
        }
    }
}

#[derive(Clone, Default)]
pub struct Late(Arc<RwLock<VecDeque<Redactor>>>);

impl Late {
    pub fn learn(&self, secrets: &BTreeMap<String, Vec<u8>>) {
        let fresh = Redactor::new(secrets);
        let mut learned = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if learned.iter().any(|known| known.needles == fresh.needles) {
            return;
        }
        while learned.len() >= MOST_LATE {
            learned.pop_front();
        }
        learned.push_back(fresh);
    }

    pub fn cover(&self, text: String) -> String {
        let learned = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let cover = |text: String, known: &Redactor| known.cover(&text, text.len());
        learned.iter().fold(text, cover)
    }
}

#[derive(Clone, Default)]
pub struct Redactor {
    secrets: Vec<Vec<Letter>>,
    needles: Vec<String>,
    longest: usize,
    late: Late,
}

fn base64(bytes: &[u8], alphabet: &[u8; 64]) -> String {
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let byte = |index: usize| u32::from(group.get(index).copied().unwrap_or(0));
        let joined = byte(0) << 16 | byte(1) << 8 | byte(2);
        for position in 0..=group.len() {
            let index = joined >> (18 - 6 * position) & 63;
            text.push(char::from(alphabet[index as usize]));
        }
    }
    text
}

fn base64_at_any_offset(secret: &[u8], alphabet: &[u8; 64]) -> impl Iterator<Item = String> {
    (0..3).map(move |offset| {
        let padded = [vec![0; offset], secret.to_vec()].concat();
        let text = base64(&padded, alphabet);
        let first = (offset * 8).div_ceil(6);
        let last = padded.len() * 8 / 6;
        text.get(first..last).unwrap_or_default().to_owned()
    })
}

fn percent_encoded(secret: &[u8], upper: bool) -> String {
    secret
        .iter()
        .map(|byte| match byte {
            byte if byte.is_ascii_alphanumeric() || b"-._~".contains(byte) => {
                char::from(*byte).to_string()
            }
            byte if upper => format!("%{byte:02X}"),
            byte => format!("%{byte:02x}"),
        })
        .collect()
}

fn printable(text: &str) -> String {
    with_the_misleading(text)
        .filter_map(|(letter, is_misleading)| match letter {
            '\t' => Some(' '),
            _ => (!is_misleading).then_some(letter),
        })
        .collect()
}

fn escapes(letter: char) -> Vec<String> {
    let mut forms: Vec<String> = match letter {
        '"' | '\\' | '/' => vec![format!("\\{letter}")],
        '\n' => vec!["\\n".to_owned()],
        '\r' => vec!["\\r".to_owned()],
        '\t' => vec!["\\t".to_owned(), " ".to_owned()],
        ' ' => vec!["+".to_owned()],
        _ => Vec::new(),
    };
    let mut units = [0; 2];
    let unicode = letter.encode_utf16(&mut units).iter();
    forms.push(unicode.map(|unit| format!("\\u{unit:04x}")).collect());
    let mut bytes = [0; 4];
    let percent = letter.encode_utf8(&mut bytes).bytes();
    forms.push(percent.map(|byte| format!("%{byte:02x}")).collect());
    forms
}

enum Step {
    Whole(usize),
    Cut,
    Different,
}

fn step(rest: &str, form: &str) -> Step {
    let common = rest.len().min(form.len());
    if !rest.as_bytes()[..common].eq_ignore_ascii_case(&form.as_bytes()[..common]) {
        return Step::Different;
    }
    if common == form.len() {
        Step::Whole(common)
    } else {
        Step::Cut
    }
}

fn extent(rest: &str, secret: &[Letter]) -> Option<usize> {
    let mut ends = vec![0];
    for (matched, letter) in secret.iter().enumerate() {
        let mut next = Vec::new();
        for end in ends {
            let rest = &rest[end..];
            let cut = rest.is_empty();
            if cut && matched >= SHORTEST_CUT {
                return Some(end);
            }
            if rest.starts_with(letter.plain) {
                next.push(end + letter.plain.len_utf8());
            }
            if misleads_a_terminal(letter.plain) {
                next.push(end);
            }
            if cut {
                continue;
            }
            for form in &letter.escaped {
                match step(rest, form) {
                    Step::Whole(size) => next.push(end + size),
                    Step::Cut if matched >= SHORTEST_CUT => return Some(end + rest.len()),
                    Step::Cut | Step::Different => {}
                }
            }
        }
        next.sort_unstable();
        next.dedup();
        if next.is_empty() {
            return None;
        }
        ends = next;
    }
    ends.last().copied()
}

fn cut_needle(rest: &str, needle: &str) -> bool {
    rest.len() >= SHORTEST_PIECE && needle.starts_with(rest)
}

impl Redactor {
    pub fn new(secrets: &BTreeMap<String, Vec<u8>>) -> Redactor {
        let mut needles = Vec::new();
        let mut whole = Vec::new();
        for secret in secrets.values() {
            let trimmed = secret.trim_ascii();
            let text = String::from_utf8_lossy(trimmed);
            whole.push(text.chars().collect::<Vec<char>>());
            let lines = text.lines().map(str::trim).filter(|_| text.contains('\n'));
            whole.extend(
                lines
                    .filter(|line| line.len() >= SHORTEST_PIECE)
                    .map(|line| line.chars().collect()),
            );
            for secret in [secret.as_slice(), trimmed] {
                for alphabet in [STANDARD, URL_SAFE] {
                    needles.push(base64(secret, alphabet));
                    needles.extend(
                        base64_at_any_offset(secret, alphabet)
                            .enumerate()
                            .filter(|(offset, piece)| {
                                let shortest = if *offset == 0 {
                                    SHORTEST_CUT
                                } else {
                                    SHORTEST_PIECE
                                };
                                piece.len() >= shortest
                            })
                            .map(|(_, piece)| piece),
                    );
                }
                needles.push(percent_encoded(secret, true));
                needles.push(percent_encoded(secret, false));
            }
        }
        whole.retain(|secret| !secret.is_empty());
        whole.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        whole.dedup();
        needles.retain(|needle| !needle.is_empty());
        needles.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        needles.dedup();
        let widest = whole.first().map_or(0, Vec::len) * WIDEST_ESCAPE;
        let letters = |secret: Vec<char>| secret.into_iter().map(Letter::from).collect();
        Redactor {
            longest: needles.first().map_or(0, String::len).max(widest),
            secrets: whole.into_iter().map(letters).collect(),
            needles,
            late: Late::default(),
        }
    }

    pub fn with_late(self, late: Late) -> Redactor {
        Redactor { late, ..self }
    }

    fn hidden(&self, rest: &str) -> Option<usize> {
        let whole = self
            .secrets
            .iter()
            .filter_map(|secret| extent(rest, secret));
        let encoded = self.needles.iter().filter_map(|needle| {
            if rest.starts_with(needle.as_str()) {
                Some(needle.len())
            } else {
                cut_needle(rest, needle).then_some(rest.len())
            }
        });
        whole.chain(encoded).filter(|size| *size > 0).max()
    }

    fn cover(&self, text: &str, end: usize) -> String {
        let mut clean = String::new();
        let mut position = 0;
        while position < end.min(text.len()) {
            let rest = &text[position..];
            if let Some(size) = self.hidden(rest) {
                clean.push_str(HIDDEN);
                position += size;
            } else {
                let letter = rest.chars().next().unwrap_or_default();
                clean.push(letter);
                position += letter.len_utf8();
            }
        }
        clean
    }

    fn cover_all(&self, text: &str) -> String {
        let whole = |text: &str| self.late.cover(self.cover(text, text.len()));
        match text.strip_suffix(TRUNCATED) {
            Some(body) => whole(body) + TRUNCATED,
            None => whole(text),
        }
    }

    pub fn text(&self, text: &str) -> String {
        self.cover_all(&printable(text))
    }

    pub fn snippet(&self, text: &str, limit: usize) -> String {
        self.late.cover(self.cover(text, limit))
    }

    fn each_text(error: DriverError, clean: impl Fn(&str) -> String) -> DriverError {
        match error {
            DriverError::Permanent { reason } => DriverError::Permanent {
                reason: clean(&reason),
            },
            DriverError::PromptTooLong { reason } => DriverError::PromptTooLong {
                reason: clean(&reason),
            },
            DriverError::UnknownOperation { op } => {
                DriverError::UnknownOperation { op: clean(&op) }
            }
            DriverError::OutOfScope { op, target } => DriverError::OutOfScope {
                op: clean(&op),
                target: clean(&target),
            },
            DriverError::InterfaceMismatch { ours, theirs } => DriverError::InterfaceMismatch {
                ours,
                theirs: clean(&theirs),
            },
            error @ (DriverError::Transient { .. }
            | DriverError::Unavailable
            | DriverError::AbiMismatch { .. }) => error,
        }
    }

    pub fn error(&self, error: DriverError) -> DriverError {
        Redactor::each_text(error, |text| self.text(text))
    }

    pub(crate) fn outgoing(&self, error: DriverError) -> DriverError {
        Redactor::each_text(error, |text| self.cover_all(text))
    }

    fn line(&self, bytes: &[u8], cut: bool) -> String {
        let text = printable(&String::from_utf8_lossy(bytes));
        let complete = if cut {
            text.len().saturating_sub(self.longest)
        } else {
            text.len()
        };
        self.late.cover(self.cover(&text, complete.min(LINE_LIMIT)))
    }
}

struct Pace {
    since: Instant,
    bytes: usize,
}

impl Pace {
    fn new() -> Pace {
        Pace {
            since: Instant::now(),
            bytes: 0,
        }
    }

    async fn wait(&mut self) {
        if self.bytes >= BYTES_PER_SECOND {
            sleep_until(self.since + SECOND).await;
        }
        if self.since.elapsed() >= SECOND {
            *self = Pace::new();
        }
    }
}

async fn next_line(
    log: &mut (impl AsyncBufRead + Unpin),
    pace: &mut Pace,
    line: &mut Vec<u8>,
    kept: usize,
) -> io::Result<Option<bool>> {
    line.clear();
    let mut cut = false;
    let mut started = false;
    loop {
        pace.wait().await;
        let bytes = log.fill_buf().await?;
        if bytes.is_empty() {
            return Ok(started.then_some(cut));
        }
        started = true;
        let end = bytes.iter().position(|byte| *byte == b'\n');
        let piece = &bytes[..end.unwrap_or(bytes.len())];
        let room = kept - line.len();
        cut |= piece.len() > room;
        line.extend_from_slice(&piece[..piece.len().min(room)]);
        let read = piece.len() + usize::from(end.is_some());
        log.consume(read);
        pace.bytes += read;
        if end.is_some() {
            return Ok(Some(cut));
        }
    }
}

struct Rate {
    since: Instant,
    given: u32,
    left_out: u64,
}

impl Rate {
    fn new() -> Rate {
        Rate {
            since: Instant::now(),
            given: 0,
            left_out: 0,
        }
    }

    fn admit(&mut self) -> bool {
        let admitted = self.given < LINES_PER_SECOND;
        if admitted {
            self.given += 1;
        } else {
            self.left_out += 1;
        }
        admitted
    }

    fn renew(&mut self) -> Option<String> {
        let left_out = self.left_out;
        *self = Rate::new();
        (left_out > 0).then(|| format!("[{left_out} lines left out]"))
    }
}

pub async fn lines(log: impl AsyncRead + Unpin, redactor: &Redactor, mut sink: impl FnMut(String)) {
    let kept = LINE_LIMIT + redactor.longest;
    let mut log = BufReader::new(log);
    let mut rate = Rate::new();
    let mut pace = Pace::new();
    let mut line = Vec::new();
    while let Ok(Some(cut)) = next_line(&mut log, &mut pace, &mut line, kept).await {
        if rate.since.elapsed() >= SECOND {
            rate.renew().into_iter().for_each(&mut sink);
        }
        if rate.admit() {
            sink(redactor.line(&line, cut));
        }
    }
    rate.renew().into_iter().for_each(&mut sink);
}
