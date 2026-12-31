use grusmi_runtime::DaemonFile;

#[test]
fn processes_are_limited_with_max_processes() {
    let daemon = DaemonFile::parse("[kernel]\nmax_processes = 4\n").unwrap();
    assert_eq!(daemon.kernel.max_processes, 4);
}

#[test]
fn a_core_file_lists_features() {
    let cores = DaemonFile::parse(
        "[[nodes]]\nname = \"c\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nbase_url = \"http://localhost\"\nmodel = \"m\"\n[nodes.core]\nfeatures = [\"completion\", \"tools\"]\n",
    )
    .unwrap();
    assert_eq!(cores.nodes[0].core.as_ref().unwrap().features.len(), 2);
}

#[test]
fn the_operator_has_a_timeout() {
    assert!(DaemonFile::parse("[kernel]\noperator_timeout = \"5m\"\n").is_ok());
}

#[test]
fn users_declare_their_ceiling() {
    let daemon = DaemonFile::parse("[users.cli]\ncapabilities = [\"tool:*\"]\n").unwrap();
    assert!(daemon.users.contains_key("cli"));
}
