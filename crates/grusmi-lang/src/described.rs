use std::borrow::Cow;

use grusmi_abi::Schema;

use crate::CompileError;
use crate::types::{parse_type, simple, singular, without_article};

const LIST: &str = "a list of ";
const SEPARATORS: [&str; 5] = [";", "|", "/", " or ", " and "];
const PROSE_AFTER_ONE_OF: [&str; 36] = [
    "the", "this", "that", "these", "those", "them", "us", "my", "mine", "our", "ours", "your",
    "yours", "his", "her", "hers", "its", "their", "theirs", "all", "any", "some", "many", "most",
    "several", "few", "both", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    "ten",
];
const NUMERALS: [&str; 11] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

pub(crate) fn described_type(number: u32, description: &str) -> Result<Schema, CompileError> {
    if let Ok(schema) = parse_type(number, description) {
        return Ok(schema);
    }
    if !starts_as_a_closed_type(&plain(description)) {
        return Ok(Schema::Text);
    }
    let kind = one_of_them(description);
    let problem = simple(&kind).err().unwrap_or_else(|| {
        format!(
            "{description:?} starts as a type and is not one; write only the type, such as `one of a or b`, or put it at the end, such as `whether it is urgent, as yes or no`"
        )
    });
    Err(CompileError::new(number, problem))
}

fn one_of_them(text: &str) -> Cow<'_, str> {
    text.strip_prefix(LIST)
        .map_or(Cow::Borrowed(text), singular)
}

fn plain(description: &str) -> String {
    let words: Vec<&str> = description.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

fn starts_as_a_closed_type(text: &str) -> bool {
    let kind = &*one_of_them(text);
    if let Some(rest) = kind.strip_prefix("one of") {
        return rest.starts_with(':') || rest.strip_prefix(' ').is_some_and(lists_options);
    }
    if let Some(rest) = kind.strip_prefix("yes or no") {
        return ends_the_type(rest);
    }
    let bare = without_article(kind);
    if let Some(rest) = bare.strip_prefix("file name") {
        return ends_the_type(rest);
    }
    ["integer", "number"]
        .iter()
        .find_map(|name| bare.strip_prefix(name))
        .is_some_and(|rest| ends_the_type(rest) || gives_a_range(rest))
}

fn ends_the_type(rest: &str) -> bool {
    rest.is_empty()
        || rest.starts_with([',', ':', ';', '.', '?', '!'])
        || rest.starts_with(" (")
        || rest.starts_with(" - ")
        || rest.starts_with(" – ")
        || rest.starts_with(" — ")
}

fn lists_options(rest: &str) -> bool {
    let listed = SEPARATORS.iter().fold(rest.to_owned(), |text, separator| {
        text.replace(separator, ",")
    });
    let options: Vec<&str> = listed.split(',').map(str::trim).collect();
    let first = options[0].trim_end_matches('.');
    let is_one_word = !first.contains(' ');
    let is_a_list = options.len() > 1;
    if is_one_word == is_a_list {
        return is_a_list;
    }
    let opening = first.split(' ').next().unwrap_or(first);
    !PROSE_AFTER_ONE_OF.contains(&opening)
}

fn gives_a_range(rest: &str) -> bool {
    let words: Vec<&str> = rest.split_whitespace().collect();
    match words[..] {
        [bound, ..] if is_written_in_digits(bound) => true,
        ["from" | "between", bound, ..] if is_written_in_digits(bound) => true,
        ["from" | "between", bound, "to" | "and", ..] => NUMERALS.contains(&bound),
        _ => false,
    }
}

fn is_written_in_digits(word: &str) -> bool {
    word.trim_start_matches(['-', '.'])
        .starts_with(|c: char| c.is_ascii_digit())
}
