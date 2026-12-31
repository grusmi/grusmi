use grusmi_abi::Confidentiality;
use grusmi_abi::Step;
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_lang::{Phrases, compile};
use serde_json::json;

fn op(name: &str, phrase: &str, hole: &str) -> OpSpec {
    OpSpec {
        name: name.to_owned(),
        description: String::new(),
        parameters: json!({
            "type": "object",
            "properties": { hole: { "type": "string" } },
            "required": [hole]
        }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: false,
        class: OpClass::Observe,
        mode: None,
        destinations: Vec::new(),
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

fn phrases() -> Phrases {
    let ops = [
        op("stock.count", "Count what is left of {item}", "item"),
        op("stock.list", "List the shelf {shelf}", "shelf"),
    ];
    Phrases::new(&ops)
        .unwrap()
        .with_nodes(["stock", "gemma", "tracker"].map(str::to_owned))
}

fn first(line: &str) -> Result<Step, String> {
    let source = format!("Program p\nInput it: x\n\n{line}\nReturn it\n");
    let compiled = compile(&source, &phrases()).map_err(|error| {
        assert_eq!(error.line, 4, "{error:?}");
        error.message
    })?;
    Ok(compiled.body[0].clone())
}

#[test]
fn a_line_that_names_a_node_never_becomes_a_step_that_thinks() {
    for line in [
        "Count the stocks, using stock",
        "Count the stocks, using stock, into left",
        "Count the stocks of {it}, Using stock.",
        "Count the stocks,  using  stock:",
        "Count the stocks, using `stock`, and tell",
        "Count, into left, using stock",
        "Say \"a, using gemma\" of the stocks, using stock",
    ] {
        let told = first(line).expect_err(line);
        assert!(
            told.starts_with("stock is a node and this line is none of its actions: write it as Count what is left of <item> or List the shelf <shelf>."),
            "{line}: {told}"
        );
    }
}

#[test]
fn a_node_without_actions_is_told_as_such() {
    for node in ["gemma", "tracker"] {
        let told = first(&format!("List the open issues, using {node}")).unwrap_err();
        assert!(
            told.starts_with(&format!("{node} is a node and offers no action now")),
            "{told}"
        );
    }
}

#[test]
fn an_action_of_the_node_and_other_uses_of_the_word_go_on() {
    let acts = first("Count what is left of {it}, using stock").unwrap();
    assert!(matches!(acts, Step::Act { .. }));
    for line in [
        "Describe {it}, using short words",
        "Describe {it} using stock",
        "Describe {it}, using stock photos",
        "Describe {it}, using \"stock\"",
        "Say \"{it}, using stock\" in a kind way",
        "Describe {it}, using pencils",
        "Describe {it}, misusing stock",
    ] {
        let step = first(line).unwrap_or_else(|told| panic!("{line}: {told}"));
        assert!(matches!(step, Step::Instruct { .. }), "{line}");
    }
}

#[test]
fn the_rule_holds_inside_blocks() {
    for block in [
        "In parallel:\n  Count the stocks, using stock, into a\n  Say hello, into b\nReturn it",
        "For each part of {it}:\n  Count the stocks, using stock\nReturn it",
    ] {
        let source = format!("Program p\nInput it: x\n\n{block}\n");
        let told = compile(&source, &phrases()).unwrap_err();
        assert!(told.message.contains("none of its actions"), "{told:?}");
        assert_eq!(told.line, 5);
    }
}
