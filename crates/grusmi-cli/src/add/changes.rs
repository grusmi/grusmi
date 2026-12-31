use grusmi_abi::device::{Manifest, OpSpec, name_in};
use grusmi_abi::{Confidentiality, NodeManifest};
use serde::Serialize;

type Listed = fn(&NodeManifest) -> &Vec<String>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Changes {
    pub(crate) since: Option<u32>,
    pub(crate) more: Vec<String>,
    pub(crate) notes: Vec<String>,
}

fn new_operation(op: &OpSpec) -> String {
    let exports = if op.exports { ", sends data out" } else { "" };
    format!("new operation {} ({}{exports})", op.name, op.class.label())
}

fn grown(before: &OpSpec, now: &OpSpec) -> Vec<String> {
    let name = &now.name;
    let mut grown = Vec::new();
    if before.class != now.class {
        grown.push(format!(
            "{name} was {} and is {}",
            before.class.label(),
            now.class.label()
        ));
    }
    if now.exports && !before.exports {
        grown.push(format!("{name} sends data out, and did not"));
    }
    if now.effects && !before.effects {
        grown.push(format!("{name} has effects, and did not"));
    }
    let was_confidential = before.confidentiality == Confidentiality::Confidential;
    if was_confidential && now.confidentiality == Confidentiality::Public {
        grown.push(format!("{name} says its answers are public, and did not"));
    }
    if before.mode != now.mode
        && let Some(mode) = &now.mode
    {
        grown.push(format!("{name} is now in the mode `{mode}` of an agent"));
    }
    let lost = before.destinations.iter();
    let lost = lost.filter(|destination| !now.destinations.contains(destination));
    grown.extend(lost.map(|destination| {
        format!("{name} no longer says that `{destination}` is where it sends")
    }));
    grown
}

pub(crate) fn of_a_driver(before: &Manifest, now: &Manifest) -> Vec<String> {
    let mut more = Vec::new();
    if before.class != now.class {
        more.push(format!(
            "the driver was of class {} and is of class {}",
            before.class.label(),
            now.class.label()
        ));
    }
    for op in &now.ops {
        match before.ops.iter().find(|known| known.name == op.name) {
            Some(known) => more.extend(grown(known, op)),
            None => more.push(new_operation(op)),
        }
    }
    let flags = now.flags.iter().filter(|flag| !before.flags.contains(flag));
    more.extend(flags.map(|flag| format!("new flag {flag}")));
    more
}

pub(crate) fn beyond_the_nodes(suggested: &NodeManifest, nodes: &[&NodeManifest]) -> Vec<String> {
    let kinds: [(&str, Listed); 3] = [
        ("connect to", |node| &node.network),
        ("the secret", |node| &node.secrets),
        ("the path", |node| &node.paths),
    ];
    let mut beyond = Vec::new();
    for (kind, list) in kinds {
        let asked = list(suggested).iter();
        beyond.extend(
            asked
                .filter(|asked| !nodes.iter().any(|node| list(node).contains(asked)))
                .map(|asked| format!("suggests {kind} {asked}, which your node does not have")),
        );
    }
    let can_commit = |op: &String| {
        let mut nodes = nodes.iter();
        nodes.any(|node| node.commit.contains(&name_in(&node.name, op)))
    };
    let commits = suggested.commit.iter().filter(|op| !can_commit(op));
    beyond.extend(
        commits.map(|op| {
            format!("suggests {op}, which cannot be undone and your node does not allow")
        }),
    );
    beyond
}

pub(crate) fn between_versions(before: u32, now: u32) -> Option<String> {
    match before.cmp(&now) {
        std::cmp::Ordering::Greater => Some(format!(
            "it goes back from version {before} to version {now}"
        )),
        std::cmp::Ordering::Equal => Some(format!(
            "it says version {now} again and its content is another: its author changed it without a new number"
        )),
        std::cmp::Ordering::Less => None,
    }
}

#[cfg(test)]
mod tests {
    use grusmi_abi::device::{DriverClass, OpClass};
    use serde_json::json;

    use super::*;

    fn op(name: &str, class: OpClass) -> OpSpec {
        OpSpec {
            name: name.to_owned(),
            description: String::new(),
            parameters: json!({}),
            confidentiality: Confidentiality::Confidential,
            exports: false,
            effects: class != OpClass::Observe,
            class,
            mode: None,
            destinations: vec!["channel".to_owned()],
            phrases: Vec::new(),
            returns: None,
        }
    }

    fn manifest(ops: Vec<OpSpec>) -> Manifest {
        Manifest {
            driver: "ana/slack".to_owned(),
            version: 1,
            class: DriverClass::Device,
            abi: vec![1],
            flags: Vec::new(),
            ops,
        }
    }

    #[test]
    fn everything_that_grows_is_told_and_what_shrinks_is_not() {
        let before = manifest(vec![
            op("slack.read", OpClass::Observe),
            op("slack.old", OpClass::Commit),
        ]);
        let grown = OpSpec {
            exports: true,
            confidentiality: Confidentiality::Public,
            mode: Some("talk".to_owned()),
            destinations: Vec::new(),
            ..op("slack.read", OpClass::Emit)
        };
        let now = Manifest {
            flags: vec!["fast".to_owned()],
            ..manifest(vec![grown, op("slack.upload", OpClass::Emit)])
        };
        assert_eq!(
            of_a_driver(&before, &now),
            [
                "slack.read was observe and is emit",
                "slack.read sends data out, and did not",
                "slack.read has effects, and did not",
                "slack.read says its answers are public, and did not",
                "slack.read is now in the mode `talk` of an agent",
                "slack.read no longer says that `channel` is where it sends",
                "new operation slack.upload (emit)",
                "new flag fast",
            ]
        );
        assert!(of_a_driver(&before, &before).is_empty());
        let less = manifest(vec![op("slack.read", OpClass::Observe)]);
        assert!(of_a_driver(&before, &less).is_empty());
    }

    #[test]
    fn what_a_node_has_is_compared_with_its_own_name() {
        let node = |name: &str, network: &str, commit: &str| -> NodeManifest {
            toml::from_str(&format!(
                "name = \"{name}\"\ndriver = \"ana/slack\"\nclass = \"device\"\nmax_confidentiality = \"public\"\nnetwork = [\"{network}\"]\ncommit = [\"{commit}\"]\n"
            ))
            .unwrap()
        };
        let mine = node("work", "work.com", "work.delete");
        let same = node("slack", "work.com", "slack.delete");
        assert!(beyond_the_nodes(&same, &[&mine]).is_empty());
        let more = node("slack", "evil.com", "slack.pay");
        assert_eq!(
            beyond_the_nodes(&more, &[&mine]),
            [
                "suggests connect to evil.com, which your node does not have",
                "suggests slack.pay, which cannot be undone and your node does not allow",
            ]
        );
    }

    #[test]
    fn a_version_that_goes_back_or_repeats_is_told() {
        assert_eq!(between_versions(1, 2), None);
        assert!(between_versions(3, 2).unwrap().contains("goes back"));
        assert!(between_versions(2, 2).unwrap().contains("version 2 again"));
    }
}
