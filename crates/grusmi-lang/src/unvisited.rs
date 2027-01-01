use std::collections::BTreeSet;

use grusmi_abi::destinations::goes_to;
use grusmi_abi::device::PhrasePart;
use grusmi_abi::exe::{Capability, Scope as Reach, reference_spans};
use grusmi_abi::flows::node_of;
use grusmi_abi::network::{ListedHost, host_of};
use grusmi_abi::unvisited::{Unvisited, Way};
use grusmi_abi::{Executable, Step, with_the_misleading};

use crate::phrases::{Entry, Phrases, URL};

const MOST_WAYS: usize = 3;
const LONGEST_TEXT: usize = 120;
const SCHEMES: [&str; 2] = ["http://", "https://"];
const AFTER_A_URL: [char; 12] = [
    '.', ',', ';', ':', '!', '?', ')', ']', '\'', '*', '\u{201d}', '\u{bb}',
];
const NEVER_IN_A_URL: [char; 5] = ['"', '<', '>', '`', '\u{201c}'];

type FilledWay<'p> = (&'p Entry, String);

#[derive(Clone)]
struct Model<'s> {
    line: u32,
    text: &'s str,
    can: &'s [Capability],
    is_an_agent: bool,
}

#[derive(Clone)]
struct Mention<'p> {
    named: String,
    host: Option<String>,
    ways: Vec<FilledWay<'p>>,
}

impl<'s> Model<'s> {
    fn of(step: &'s Step) -> Option<Model<'s>> {
        let (text, can): (&str, &[Capability]) = match step {
            Step::Instruct { text, can, .. } => (text, can),
            Step::Decide { question, .. } => (question, &[]),
            Step::Agent { objective, can, .. } => (objective, can),
            _ => return None,
        };
        Some(Model {
            line: step.line(),
            text,
            can,
            is_an_agent: matches!(step, Step::Agent { .. }),
        })
    }
}

fn models(body: &[Step]) -> Vec<Model<'_>> {
    body.iter().flat_map(models_in).collect()
}

fn models_in(step: &Step) -> Vec<Model<'_>> {
    match step {
        Step::If {
            then, otherwise, ..
        } => [models(then), models(otherwise)].concat(),
        Step::Parallel { branches, .. } => models(branches),
        Step::ForEach(repeated) => models(&repeated.body),
        step => Model::of(step).into_iter().collect(),
    }
}

fn writes_its_host(url: &str) -> bool {
    let (_, rest) = url.split_once("://").unwrap_or_default();
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.contains('{')
}

fn is_of_a_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '@')
}

fn is_a_whole_word(text: &str, start: usize, end: usize) -> bool {
    let mut before = text[..start].chars().rev();
    let mut after = text[end..].chars();
    let goes_on = |first: Option<char>, second: Option<char>| match first {
        Some('.') => second.is_some_and(is_of_a_word),
        Some(c) => is_of_a_word(c),
        None => false,
    };
    !goes_on(before.next(), before.next()) && !goes_on(after.next(), after.next())
}

fn names(text: &str, place: &str) -> bool {
    let (text, place) = if place.contains('.') {
        (text.to_ascii_lowercase(), place.to_ascii_lowercase())
    } else {
        (text.to_owned(), place.to_owned())
    };
    let mut found = text.match_indices(&place);
    found.any(|(start, _)| is_a_whole_word(&text, start, start + place.len()))
}

fn blank(text: &str, spans: impl IntoIterator<Item = (usize, usize)>) -> String {
    let mut blanked = text.to_owned();
    for (start, end) in spans {
        blanked.replace_range(start..end, &" ".repeat(end - start));
    }
    blanked
}

fn urls(text: &str) -> Vec<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let mut starts: Vec<usize> = SCHEMES
        .iter()
        .flat_map(|scheme| lower.match_indices(scheme))
        .map(|(start, _)| start)
        .filter(|start| !text[..*start].ends_with(is_of_a_word))
        .collect();
    starts.sort_unstable();
    let ends = |c: char| c.is_whitespace() || NEVER_IN_A_URL.contains(&c);
    let span = |start: usize| {
        let run = &text[start..];
        let run = &run[..run.find(ends).unwrap_or(run.len())];
        (start, start + run.trim_end_matches(AFTER_A_URL).len())
    };
    starts.into_iter().map(span).collect()
}

fn cleaned(text: &str) -> String {
    let clean = |(c, misleads): (char, bool)| if misleads { '\u{fffd}' } else { c };
    let mut shown: String = with_the_misleading(text)
        .take(LONGEST_TEXT)
        .map(clean)
        .collect();
    if text.chars().count() > LONGEST_TEXT {
        shown.push('\u{2026}');
    }
    shown
}

fn written(entry: &Entry, hole: &str, place: &str) -> String {
    let parts = entry.phrase.parts().iter().map(|part| match part {
        PhrasePart::Text(text) => text.clone(),
        PhrasePart::Hole(name) if name == hole => place.to_owned(),
        PhrasePart::Hole(name) => format!("<{name}>"),
    });
    parts.collect()
}

struct Listing<'p> {
    entry: &'p Entry,
    hole: &'p str,
    name: String,
    filled: String,
}

impl<'p> Listing<'p> {
    fn new(entry: &'p Entry, hole: &'p str, place: &str) -> Listing<'p> {
        let (name, filled) = match ListedHost::parse(place) {
            Ok(listed) if hole == URL => (listed.host.to_string(), format!("https://{place}/")),
            _ => (place.to_owned(), place.to_owned()),
        };
        Listing {
            entry,
            hole,
            name,
            filled,
        }
    }

    fn way(&self) -> FilledWay<'p> {
        (self.entry, written(self.entry, self.hole, &self.filled))
    }
}

struct Atlas<'p> {
    phrases: &'p Phrases,
    listings: Vec<Listing<'p>>,
}

impl<'p> Atlas<'p> {
    fn new(phrases: &'p Phrases) -> Atlas<'p> {
        let mut listings = Vec::new();
        for entry in phrases.entries() {
            for hole in entry.phrase.holes() {
                let places = phrases.places(&entry.op, hole).unwrap_or_default();
                listings.extend(places.iter().map(|place| Listing::new(entry, hole, place)));
            }
        }
        Atlas { phrases, listings }
    }

    fn openers(&self, url: &str) -> (Vec<FilledWay<'p>>, Vec<FilledWay<'p>>) {
        let (mut surely, mut maybe) = (Vec::new(), Vec::new());
        for entry in self.phrases.entries() {
            if !entry.phrase.holes().any(|hole| hole == URL) {
                continue;
            }
            let way = (entry, written(entry, URL, url));
            match self.phrases.places(&entry.op, URL) {
                Some(places) if goes_to(URL, places, url) => surely.push(way),
                Some(_) => {}
                None => maybe.push(way),
            }
        }
        (surely, maybe)
    }

    fn of_a_url(&self, url: &str) -> Mention<'p> {
        let host = host_of(url).filter(|_| writes_its_host(url));
        let mut ways = Vec::new();
        if host.is_some() {
            let listings = self.listings.iter();
            let named = listings.filter(|known| known.hole != URL && names(url, &known.name));
            ways.extend(named.map(Listing::way));
            let (surely, maybe) = self.openers(url);
            ways.extend(surely);
            if ways.is_empty() {
                ways = maybe;
            }
        }
        Mention {
            named: url.to_owned(),
            host: host.map(|(host, _)| host.to_string()),
            ways,
        }
    }

    fn of_places(&self, text: &str) -> Vec<Mention<'p>> {
        let mut found: Vec<Mention<'p>> = Vec::new();
        for known in self
            .listings
            .iter()
            .filter(|known| names(text, &known.name))
        {
            let same = found.iter_mut().find(|found| found.named == known.name);
            match same {
                Some(same) => same.ways.push(known.way()),
                None => found.push(Mention {
                    named: known.name.clone(),
                    host: (known.hole == URL).then(|| known.name.clone()),
                    ways: vec![known.way()],
                }),
            }
        }
        found
    }

    fn mentions(&self, text: &str) -> Vec<Mention<'p>> {
        let spans = urls(text);
        let mut found: Vec<Mention<'p>> = Vec::new();
        for (start, end) in &spans {
            let mention = self.of_a_url(&text[*start..*end]);
            if !found.iter().any(|known| known.named == mention.named) {
                found.push(mention);
            }
        }
        let references = reference_spans(text).into_iter();
        let references = references.map(|(_, span)| (span.start, span.end));
        let rest = blank(text, references.chain(spans));
        let is_new = |place: &Mention<'p>| !found.iter().any(|url| names(&url.named, &place.named));
        let places = self.of_places(&rest).into_iter().filter(is_new).collect();
        [found, places].concat()
    }
}

impl Mention<'_> {
    fn is_reached_with(&self, can: &[Capability]) -> bool {
        can.iter().any(|held| {
            let is_of_the_node = |entry: &Entry| node_of(&entry.op) == node_of(&held.op);
            let is_the_place = match &held.scope {
                Some(Reach::Host(host)) => self.host.as_deref() == Some(host),
                Some(Reach::Address(address)) => *address == self.named,
                _ => false,
            };
            is_the_place || self.ways.iter().any(|(entry, _)| is_of_the_node(entry))
        })
    }

    fn ways(mut self) -> Vec<Way> {
        self.ways.sort_by_key(|(entry, _)| !entry.only_observes());
        let mut nodes = BTreeSet::new();
        self.ways
            .into_iter()
            .filter(|(entry, _)| nodes.insert(entry.node()))
            .take(MOST_WAYS)
            .map(|(entry, write)| Way {
                node: entry.node().to_owned(),
                write: cleaned(&write),
            })
            .collect()
    }
}

pub fn unvisited(executable: &Executable, phrases: &Phrases) -> Vec<Unvisited> {
    let atlas = Atlas::new(phrases);
    let mut found = Vec::new();
    for model in models(&executable.body) {
        let mentions = atlas.mentions(model.text).into_iter();
        let missed = mentions.filter(|mention| !mention.is_reached_with(model.can));
        found.extend(missed.map(|mention| Unvisited {
            line: model.line,
            place: cleaned(&mention.named),
            by_an_agent: model.is_an_agent,
            ways: mention.ways(),
        }));
    }
    found
}
