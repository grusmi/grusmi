use std::collections::BTreeMap;

use grusmi_abi::ToolSpec;

const LONGEST: usize = 128;

#[derive(Clone, Debug, Default)]
pub struct Names {
    theirs: BTreeMap<String, String>,
}

fn plain(name: &str) -> String {
    let allowed = |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '_' | '-');
    name.chars()
        .take(LONGEST)
        .map(|letter| if allowed(letter) { letter } else { '_' })
        .collect()
}

impl Names {
    pub fn of(tools: &[ToolSpec]) -> Names {
        let mut names = Names::default();
        for tool in tools {
            let base = plain(&tool.name);
            let mut chosen = base.clone();
            let mut copy = 2;
            while names.theirs.values().any(|taken| *taken == chosen) {
                let ending = format!("_{copy}");
                let kept: String = base.chars().take(LONGEST - ending.len()).collect();
                chosen = kept + &ending;
                copy += 1;
            }
            names.theirs.insert(tool.name.clone(), chosen);
        }
        names
    }

    pub fn theirs(&self, ours: &str) -> String {
        self.theirs
            .get(ours)
            .cloned()
            .unwrap_or_else(|| plain(ours))
    }

    pub fn ours(&self, theirs: &str) -> String {
        self.theirs
            .iter()
            .find(|(_, name)| *name == theirs)
            .map_or_else(|| theirs.to_owned(), |(ours, _)| ours.clone())
    }
}
