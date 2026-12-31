use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use crate::workplace::WORK;

const MOST_LINKS_FOLLOWED: usize = 40;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Leads {
    Inside,
    To(PathBuf),
    Outside,
}

pub(crate) struct Protected<'p> {
    places: Vec<&'p Path>,
    links: BTreeMap<PathBuf, PathBuf>,
}

impl<'p> Protected<'p> {
    pub(crate) fn new(places: &'p [String]) -> Protected<'p> {
        Protected {
            places: places.iter().map(Path::new).collect(),
            links: BTreeMap::new(),
        }
    }

    pub(crate) fn add(&mut self, link: PathBuf, target: OsString) {
        self.links.insert(link, target.into());
    }

    pub(crate) fn first_link_out(&self) -> Option<(&Path, &Path, Leads)> {
        self.links.iter().find_map(|(link, target)| {
            let leads = self.leads(link);
            (leads != Leads::Inside).then_some((link.as_path(), target.as_path(), leads))
        })
    }

    fn holds(&self, path: &Path) -> bool {
        self.places.iter().any(|place| path.starts_with(place))
    }

    fn is_above(&self, path: &Path) -> bool {
        self.places.iter().any(|place| place.starts_with(path))
    }

    fn leads(&self, link: &Path) -> Leads {
        let mut at = PathBuf::new();
        let mut pending = steps(link);
        let mut followed = 0;
        while let Some(step) = pending.pop() {
            if step == ".." {
                if !at.pop() {
                    return Leads::Outside;
                }
                continue;
            }
            at.push(&step);
            if let Some(target) = self.links.get(&at) {
                followed += 1;
                if followed > MOST_LINKS_FOLLOWED {
                    return Leads::Inside;
                }
                let target = match target.strip_prefix(WORK) {
                    Ok(inside) => {
                        at.clear();
                        inside
                    }
                    Err(_) if target.is_absolute() => return Leads::Outside,
                    Err(_) => {
                        at.pop();
                        target
                    }
                };
                pending.extend(steps(target));
            } else if !self.holds(&at) && !self.is_above(&at) {
                return match arrive(at.clone(), pending) {
                    Leads::To(place) if self.holds(&place) => Leads::To(at),
                    leads => leads,
                };
            }
        }
        if self.holds(&at) {
            Leads::Inside
        } else {
            arrive(at, pending)
        }
    }
}

fn steps(path: &Path) -> Vec<OsString> {
    let steps = path.components().rev();
    steps
        .filter(|step| *step != Component::CurDir)
        .map(|step| step.as_os_str().to_owned())
        .collect()
}

fn arrive(mut at: PathBuf, mut pending: Vec<OsString>) -> Leads {
    while let Some(step) = pending.pop() {
        if step != ".." {
            at.push(step);
        } else if !at.pop() {
            return Leads::Outside;
        }
    }
    if at.as_os_str().is_empty() {
        Leads::Outside
    } else {
        Leads::To(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_followed_as_the_box_would_follow_it() {
        let places = ["tests/".to_owned(), "lib/data/".to_owned()];
        let mut protected = Protected::new(&places);
        for (link, target) in [
            ("tests/inner", "deep/er"),
            ("tests/through", "inner/../../one"),
            ("tests/beyond", "inner/../../../src/a"),
            ("tests/away", "../src"),
            ("tests/by-another", "away/a"),
            ("tests/across", "../lib/data/x"),
            ("tests/beside", "../lib/code/../data/x"),
            ("tests/back", "../src/../tests/one"),
            ("tests/above", "../lib"),
            ("tests/whole", "/work/tests/one"),
            ("tests/host", "/workshop"),
            ("tests/up", "../../.."),
            ("tests/loop", "loop"),
        ] {
            protected.add(link.into(), target.into());
        }
        let to = |path: &str| Leads::To(path.into());
        for (link, expected) in [
            ("tests/inner", Leads::Inside),
            ("tests/through", Leads::Inside),
            ("tests/beyond", to("src/a")),
            ("tests/away", to("src")),
            ("tests/by-another", to("src/a")),
            ("tests/across", Leads::Inside),
            ("tests/beside", to("lib/code")),
            ("tests/back", to("src")),
            ("tests/above", to("lib")),
            ("tests/whole", Leads::Inside),
            ("tests/host", Leads::Outside),
            ("tests/up", Leads::Outside),
            ("tests/loop", Leads::Inside),
        ] {
            assert_eq!(protected.leads(Path::new(link)), expected, "{link}");
        }
    }
}
