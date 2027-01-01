use grusmi_abi::destinations::{goes_to, setting_of};
use grusmi_abi::exe::Piece;
use grusmi_abi::join_with;
use grusmi_abi::network::split_authority;

use crate::phrases::{Entry, Phrases, URL};

const MOST_PLACES_TOLD: usize = 5;

pub(crate) struct Away<'p> {
    node: &'p str,
    setting: String,
    places: &'p [String],
    written: String,
}

fn whole_place(hole: &str, pieces: &[Piece]) -> Option<String> {
    match pieces {
        [Piece::Text(url), ..] if hole == URL => Some(url.clone()),
        [Piece::Text(place)] => Some(place.clone()),
        _ => None,
    }
}

fn authority(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    split_authority(authority).is_ok().then_some(authority)
}

impl<'p> Away<'p> {
    pub(crate) fn of<'a>(
        entry: &'p Entry,
        arguments: impl IntoIterator<Item = (&'a String, &'a Vec<Piece>)>,
        phrases: &'p Phrases,
    ) -> Option<Away<'p>> {
        arguments.into_iter().find_map(|(hole, pieces)| {
            let places = phrases.places(&entry.op, hole)?;
            let written = whole_place(hole, pieces)?;
            if goes_to(hole, places, &written) {
                return None;
            }
            let shown = authority(&written).filter(|_| hole == URL);
            Some(Away {
                node: entry.node(),
                setting: setting_of(hole).to_owned(),
                places,
                written: shown.map_or_else(|| written.clone(), str::to_owned),
            })
        })
    }

    fn goes(&self) -> String {
        match self.places {
            [] => format!("{} goes nowhere yet", self.node),
            places => format!("{} goes to {}", self.node, told(places)),
        }
    }

    fn alone(&self) -> String {
        let Away {
            node,
            setting,
            places,
            written,
        } = self;
        let remedy = format!("its operator can add {written} to its setting `{setting}`");
        match places {
            [] => format!("{}, so it does not go to {written}: {remedy}", self.goes()),
            [only] => format!(
                "{node} does not go to {written}, only to {only}: write that place, or {remedy}"
            ),
            several => format!(
                "{node} does not go to {written}, only to {}: write one of those places, or {remedy}",
                told(several)
            ),
        }
    }
}

fn told(places: &[String]) -> String {
    let (shown, rest) = places.split_at(places.len().min(MOST_PLACES_TOLD));
    if rest.is_empty() {
        return join_with(shown, "and");
    }
    format!("{} and {} more", shown.join(", "), rest.len())
}

pub(crate) fn nobody_goes(away: &[Away<'_>], others: &[String], using: Option<&str>) -> String {
    let [first, rest @ ..] = away else {
        return String::new();
    };
    let message = if rest.is_empty() {
        first.alone()
    } else {
        let goes: Vec<String> = away.iter().map(Away::goes).collect();
        format!(
            "none of these nodes goes to {}: {}. Write one of those places, or an operator can add {} to the setting `{}` of one of them",
            first.written,
            goes.join("; "),
            first.written,
            first.setting
        )
    };
    match using {
        Some(node) if !others.is_empty() => {
            let verb = if others.len() == 1 { "goes" } else { "go" };
            let others = join_with(others, "and");
            format!("{message}; {others} {verb} there: take out , using {node}")
        }
        _ => message,
    }
}
