use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use grusmi_abi::command::{Command, CommandOn, CommandResult};
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::operations::{Offer, Worsening};
use grusmi_abi::{Confidentiality, EXE_FORMAT, Executable, NodeIdentity, Schema};
use serde_json::json;

fn spec() -> OpSpec {
    OpSpec {
        name: "docs.look".to_owned(),
        description: String::new(),
        parameters: json!({ "properties": { "to": {}, "cc": {} } }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: true,
        class: OpClass::Change,
        mode: None,
        destinations: vec!["to".to_owned()],
        phrases: Vec::new(),
        returns: None,
    }
}

fn program(can: &[&str]) -> Executable {
    Executable {
        format: EXE_FORMAT,
        name: "p".to_owned(),
        goal: None,
        can: can.iter().map(|text| text.parse().unwrap()).collect(),
        shares: Vec::new(),
        commands: BTreeMap::new(),
        operations: BTreeMap::new(),
        inputs: Vec::new(),
        body: Vec::new(),
        output: Schema::Text,
        line_table: grusmi_abi::LineTable::default(),
    }
}

fn offered(spec: &OpSpec) -> Offer<'_> {
    Offer { spec, node: None }
}

fn approved_with(spec: Option<&OpSpec>) -> Executable {
    let mut executable = program(&["docs.look", "sys_mem_read", "run.compare"]);
    executable.pin_operations(&|op| spec.filter(|spec| spec.name == op).map(offered));
    executable
}

fn since(approved: Option<&OpSpec>, now: Option<&OpSpec>) -> Option<String> {
    approved_with(approved)
        .worse_operation(&|op| now.filter(|spec| spec.name == op).map(offered))
        .map(|worse| worse.to_string())
}

#[test]
fn an_approval_keeps_what_its_operations_do_but_not_the_kernel_nor_the_commands() {
    let approved = approved_with(Some(&spec()));
    assert_eq!(
        approved.operations.keys().collect::<Vec<_>>(),
        ["docs.look"]
    );
    let text = serde_json::to_string(&approved).unwrap();
    assert_eq!(serde_json::from_str::<Executable>(&text).unwrap(), approved);
    let text = serde_json::to_string(&program(&["docs.look"])).unwrap();
    assert!(!text.contains("operations"), "{text}");
}

#[test]
fn only_what_gets_worse_needs_another_approval() {
    let with = |change: fn(&mut OpSpec)| {
        let mut changed = spec();
        change(&mut changed);
        changed
    };
    for (now, told) in [
        (
            with(|op| op.class = OpClass::Execute),
            "is of class execute",
        ),
        (with(|op| op.class = OpClass::Commit), "is of class commit"),
        (with(|op| op.exports = true), "sends data out"),
        (
            with(|op| op.confidentiality = Confidentiality::Confidential),
            "gives confidential data",
        ),
        (
            with(|op| op.destinations.push("cc".to_owned())),
            "has other destinations",
        ),
    ] {
        assert_eq!(
            since(Some(&spec()), Some(&now)).unwrap(),
            format!("`docs.look` {told} since the program was approved")
        );
        assert!(!approved_with(Some(&spec())).has_the_operations(&|_| Some(offered(&now))));
    }
    let worse = with(|op| {
        op.class = OpClass::Commit;
        op.exports = true;
        op.confidentiality = Confidentiality::Confidential;
    });
    assert_eq!(since(Some(&worse), Some(&spec())), None);
    let same = with(|op| op.description = "another text".to_owned());
    assert_eq!(since(Some(&spec()), Some(&same)), None);
}

#[test]
fn an_unknown_operation_that_appears_needs_another_approval_and_one_that_leaves_does_not() {
    let told = "no node offered `docs.look` when the program was approved";
    assert_eq!(since(None, Some(&spec())).as_deref(), Some(told));
    assert_eq!(since(Some(&spec()), None), None);
    assert_eq!(since(None, None), None);
    let unpinned = program(&["docs.look"]);
    let now = spec();
    assert_eq!(
        unpinned.worse_operation(&|_| Some(offered(&now))),
        Some(Worsening {
            told: told.to_owned(),
            values: None
        })
    );
}

#[test]
fn an_approval_keeps_the_node_behind_each_operation() {
    let spec = spec();
    let node = |from: &str| NodeIdentity {
        driver: "mail".to_owned(),
        settings: BTreeMap::from([("from".to_owned(), from.to_owned())]),
        secrets: BTreeSet::new(),
        server_box: None,
        signed_in: None,
        ops: Default::default(),
    };
    let (work, home) = (node("work"), node("home"));
    let through = |node| Offer { spec: &spec, node };
    let mut approved = program(&["docs.look"]);
    approved.pin_operations(&|_| Some(through(Some(&work))));
    let text = serde_json::to_string(&approved).unwrap();
    assert_eq!(serde_json::from_str::<Executable>(&text).unwrap(), approved);
    assert_eq!(
        approved.worse_operation(&|_| Some(through(Some(&work)))),
        None
    );
    assert_eq!(approved.worse_operation(&|_| None), None);

    let mut other = approved.clone();
    other.pin_operations(&|_| Some(through(Some(&home))));
    assert_ne!(other.digest(), approved.digest());
    let worse = approved
        .worse_operation(&|_| Some(through(Some(&home))))
        .unwrap();
    let told = "`docs.look` goes through a node that changed since the program was approved";
    assert_eq!(worse.told, told);
    assert_eq!(
        worse.to_string(),
        format!("{told}: from was work and is home")
    );
    let unknown = approved.worse_operation(&|_| Some(through(None))).unwrap();
    assert_eq!(unknown.to_string(), told);
}

fn command(free: bool) -> Command {
    Command {
        image: format!("sha256:{}", "a".repeat(64)),
        run: Vec::new(),
        phrase: String::new(),
        result: CommandResult::Check,
        confidential: true,
        memory_mb: NonZeroU64::MIN,
        seconds: NonZeroU64::MIN,
        on: CommandOn::Copy,
        protected: Vec::new(),
        free,
    }
}

#[test]
fn an_approval_keeps_its_commands_and_whether_they_are_free() {
    let with = |free: bool| {
        let known = BTreeMap::from([("shell".to_owned(), command(free))]);
        let mut executable = program(&["run.shell in work/"]);
        executable.pin_commands(&known);
        (executable, known)
    };
    let ((fixed, _), (free, now)) = (with(false), with(true));
    assert_ne!(fixed.digest(), free.digest());
    assert_eq!(free.outdated_command(&now), None);
    assert_eq!(
        fixed.outdated_command(&now).as_deref(),
        Some("the command `shell` changed after the program was approved")
    );
    assert!(fixed.with_current_commands(&now).is_none());
    let facts = free.approved_facts("run.shell").unwrap();
    assert_eq!(facts.class, OpClass::Execute);
    assert_eq!(facts.confidentiality, Confidentiality::Confidential);
}
