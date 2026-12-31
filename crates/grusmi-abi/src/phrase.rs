use serde_json::Value;

const KERNEL_WORDS: [&str; 13] = [
    "Program",
    "Goal",
    "Can",
    "Input",
    "Share",
    "Return",
    "Decide",
    "Agent",
    "If",
    "Otherwise",
    "In",
    "Tell",
    "Ask",
];

const PLACES: [&str; 2] = ["path", "url"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhrasePart {
    Text(String),
    Hole(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phrase {
    verb: String,
    parts: Vec<PhrasePart>,
}

fn is_verb(word: &str) -> bool {
    word.starts_with(char::is_alphabetic) && word.chars().all(char::is_alphanumeric)
}

fn is_plain(text: &str) -> bool {
    text.trim() == text
        && !text.contains("  ")
        && !text
            .chars()
            .any(|c| matches!(c, ',' | '"') || c.is_control())
}

fn split(text: &str) -> Option<Vec<PhrasePart>> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let close = open + rest[open..].find('}')?;
        let (before, hole) = (&rest[..open], &rest[open + 1..close]);
        if before.contains('}') || hole.is_empty() || hole.contains('{') {
            return None;
        }
        if !before.is_empty() {
            parts.push(PhrasePart::Text(before.to_owned()));
        }
        parts.push(PhrasePart::Hole(hole.to_owned()));
        rest = &rest[close + 1..];
    }
    if rest.contains('}') {
        return None;
    }
    if !rest.is_empty() {
        parts.push(PhrasePart::Text(rest.to_owned()));
    }
    Some(parts)
}

fn attached(parts: &[PhrasePart]) -> Option<&str> {
    parts.windows(2).find_map(|pair| match pair {
        [PhrasePart::Text(before), PhrasePart::Hole(name)] if !before.ends_with(' ') => {
            Some(name.as_str())
        }
        _ => None,
    })
}

fn touching(parts: &[PhrasePart]) -> Option<(&str, &str)> {
    let mut previous: Option<&str> = None;
    for part in parts {
        match part {
            PhrasePart::Hole(name) => {
                if let Some(previous) = previous {
                    return Some((previous, name));
                }
                previous = Some(name);
            }
            PhrasePart::Text(text) if text.trim().is_empty() => {}
            PhrasePart::Text(_) => previous = None,
        }
    }
    None
}

impl Phrase {
    pub fn read(text: &str, parameters: &Value) -> Result<Phrase, String> {
        let verb = text.split(' ').next().unwrap_or_default();
        if !is_verb(verb) {
            return Err("must start with a verb".to_owned());
        }
        if KERNEL_WORDS.contains(&verb) {
            return Err(format!("starts with {verb}, a word of the kernel"));
        }
        Phrase::with_parameters(verb, text, parameters)
    }

    pub fn of_the_kernel(text: &str, parameters: &Value) -> Result<Phrase, String> {
        let verb = text.split(' ').next().unwrap_or_default();
        Phrase::with_parameters(verb, text, parameters)
    }

    fn with_parameters(verb: &str, text: &str, parameters: &Value) -> Result<Phrase, String> {
        let parts = split(text)
            .filter(|_| is_plain(text))
            .ok_or_else(|| "can only have words and holes".to_owned())?;
        let phrase = Phrase {
            verb: verb.to_owned(),
            parts,
        };
        phrase.check(parameters)?;
        Ok(phrase)
    }

    fn check(&self, parameters: &Value) -> Result<(), String> {
        let holes: Vec<&str> = self.holes().collect();
        for (index, hole) in holes.iter().enumerate() {
            let parameter = parameters
                .get("properties")
                .and_then(|properties| properties.get(*hole))
                .ok_or_else(|| format!("has a hole {{{hole}}} that is not a parameter"))?;
            if parameter.get("type").is_some_and(|kind| kind != "string") {
                return Err(format!(
                    "has a hole {{{hole}}} for a parameter that is not text"
                ));
            }
            if holes[..index].contains(hole) {
                return Err(format!("repeats the hole {{{hole}}}"));
            }
        }
        if let Some((first, second)) = touching(&self.parts) {
            return Err(format!("needs text between {{{first}}} and {{{second}}}"));
        }
        if let Some(name) = attached(&self.parts) {
            return Err(format!("needs a space before {{{name}}}"));
        }
        if PLACES.iter().all(|place| holes.contains(place)) {
            let [path, url] = PLACES;
            return Err(format!(
                "has {{{path}}} and {{{url}}}: a line can only reach one of them"
            ));
        }
        let missing = parameters
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|name| !holes.contains(name));
        match missing {
            Some(name) => Err(format!("leaves out the required parameter {name}")),
            None => Ok(()),
        }
    }

    pub fn verb(&self) -> &str {
        &self.verb
    }

    fn opening(&self) -> &str {
        match self.parts.first() {
            Some(PhrasePart::Text(text)) => text,
            _ => &self.verb,
        }
    }

    pub fn start(&self) -> &str {
        self.opening().trim_end()
    }

    pub fn starts(&self, line: &str) -> bool {
        let has_holes = self.parts.len() > 1;
        line == self.start()
            || line.strip_prefix(self.opening()).is_some_and(|rest| {
                has_holes
                    || !rest.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-'))
            })
    }

    pub fn is_confused_with(&self, other: &Phrase) -> bool {
        self.starts(other.opening()) || other.starts(self.opening())
    }

    pub fn parts(&self) -> &[PhrasePart] {
        &self.parts
    }

    pub fn holes(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            PhrasePart::Hole(name) => Some(name.as_str()),
            PhrasePart::Text(_) => None,
        })
    }

    pub fn shown(&self) -> String {
        self.parts
            .iter()
            .map(|part| match part {
                PhrasePart::Text(text) => text.clone(),
                PhrasePart::Hole(name) => format!("<{name}>"),
            })
            .collect()
    }
}
