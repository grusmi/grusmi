use std::collections::BTreeMap;

use grusmi_abi::ToolSpec;

#[derive(Clone, Debug, Default)]
pub struct Names {
    theirs: BTreeMap<String, String>,
    longest: Option<usize>,
}

impl Names {
    pub fn verbatim() -> Names {
        Names::default()
    }

    pub fn of(tools: &[ToolSpec], longest: usize) -> Names {
        let mut names = Names {
            theirs: BTreeMap::new(),
            longest: Some(longest),
        };
        for tool in tools {
            let base = plain(&tool.name, longest);
            let mut chosen = base.clone();
            let mut copy = 2;
            while names.theirs.values().any(|taken| *taken == chosen) {
                let ending = format!("_{copy}");
                let kept: String = base.chars().take(longest - ending.len()).collect();
                chosen = kept + &ending;
                copy += 1;
            }
            names.theirs.insert(tool.name.clone(), chosen);
        }
        names
    }

    pub fn theirs(&self, ours: &str) -> String {
        let unlisted = || match self.longest {
            Some(longest) => plain(ours, longest),
            None => ours.to_owned(),
        };
        self.theirs.get(ours).cloned().unwrap_or_else(unlisted)
    }

    pub fn ours(&self, theirs: &str) -> String {
        self.theirs
            .iter()
            .find(|(_, name)| *name == theirs)
            .map_or_else(|| theirs.to_owned(), |(ours, _)| ours.clone())
    }
}

fn plain(name: &str, longest: usize) -> String {
    let allowed = |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '_' | '-');
    name.chars()
        .take(longest)
        .map(|letter| if allowed(letter) { letter } else { '_' })
        .collect()
}
