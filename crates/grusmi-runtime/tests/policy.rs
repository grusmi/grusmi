use std::collections::BTreeSet;

use grusmi_abi::NodeManifest;
use grusmi_runtime::{DaemonFile, node_ops};

fn profile(op: &str) -> String {
    format!(
        "[profiles.guarded]\n[[profiles.guarded.rules]]\nname = \"rule\"\nop = \"{op}\"\naction = \"ask\"\ntimeout = \"10m\"\n\n[users.cli]\ncapabilities = [\"tool:*\"]\nprofile = \"guarded\"\n"
    )
}

#[test]
fn policies_accept_device_operations() {
    for op in ["fs.read", "fs.write", "fs.list", "http.get"] {
        let file = DaemonFile::parse(&profile(op)).unwrap();
        let policy = file.user_policy("cli").unwrap();
        assert_eq!(policy.rules[0].op, op);
    }
}

#[test]
fn a_malformed_operation_name_is_an_error() {
    for op in ["teleport", "fs.", ".read", "fs.Read", "fs read", ""] {
        let error = DaemonFile::parse(&profile(op)).unwrap_err();
        assert!(
            error.contains(&format!("invalid operation `{op}`")),
            "{error}"
        );
    }
}

#[test]
fn a_user_policy_comes_from_its_profile() {
    let file = DaemonFile::parse(&profile("fs.write")).unwrap();
    let policy = file.user_policy("cli").unwrap();
    assert_eq!(policy.profile, "guarded");
    assert_eq!(policy.rules[0].op, "fs.write");
    assert_eq!(file.user_policy("other").unwrap().profile, "default");
}

const DOCS: &str = "[[nodes]]\nname = \"docs\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"confidential\"\n[nodes.settings]\nroot = \"/docs\"\n";

fn offered(nodes: &[NodeManifest]) -> BTreeSet<String> {
    nodes.iter().flat_map(node_ops).collect()
}

#[test]
fn a_profile_accepts_the_operations_of_a_named_file_node() {
    for op in ["docs.read", "docs.write", "docs.list"] {
        let file = DaemonFile::parse(&format!("{}{DOCS}", profile(op))).unwrap();
        assert!(file.rule_warnings(&offered(&file.nodes)).is_empty());
    }
}

#[test]
fn a_profile_rule_on_an_operation_no_node_offers_is_a_warning() {
    for op in ["fs.write", "dcos.write", "http.get", "docs.delete"] {
        let file = DaemonFile::parse(&format!("{}{DOCS}", profile(op))).unwrap();
        assert_eq!(
            file.rule_warnings(&offered(&file.nodes)),
            [format!(
                "profile `guarded`: rule `rule` names `{op}`, which no node offers"
            )]
        );
    }
}

#[test]
fn rules_on_syscalls_never_warn() {
    for op in ["clone", "acquire", "*"] {
        let text = profile(op).replace("\"ask\"\ntimeout = \"10m\"", "\"deny\"");
        let file = DaemonFile::parse(&text).unwrap();
        assert!(file.rule_warnings(&BTreeSet::new()).is_empty());
    }
}
