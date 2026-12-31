#![allow(dead_code)]

use grusmi_abi::Confidentiality;
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::{Executable, Schema};
use grusmi_lang::{CompileError, Phrases};
use serde_json::{Map, json};

pub fn compile(source: &str) -> Result<Executable, CompileError> {
    grusmi_lang::compile(source, &Phrases::builtin())
}

pub fn op(name: &str, phrase: &str, required: &[&str]) -> OpSpec {
    let properties: Map<String, serde_json::Value> = required
        .iter()
        .map(|name| ((*name).to_owned(), json!({ "type": "string" })))
        .collect();
    OpSpec {
        name: name.to_owned(),
        description: format!("the {name} operation"),
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
        }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: true,
        class: OpClass::Change,
        mode: None,
        destinations: required
            .iter()
            .filter(|name| ["path", "url"].contains(name))
            .map(|name| (*name).to_owned())
            .collect(),
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

pub fn observing(op: OpSpec) -> OpSpec {
    OpSpec {
        class: OpClass::Observe,
        effects: false,
        ..op
    }
}

pub fn with_mode(mode: &str, op: OpSpec) -> OpSpec {
    OpSpec {
        mode: Some(mode.to_owned()),
        ..op
    }
}

pub fn game() -> [OpSpec; 3] {
    [
        observing(op("game.look", "Look at the board", &[])),
        with_mode("play", op("game.place", "Place in {cell}", &["cell"])),
        op("game.start", "Start a new game", &[]),
    ]
}

pub fn file_ops(node: &str) -> [OpSpec; 3] {
    [
        observing(op(&format!("{node}.read"), "Read {path}", &["path"])),
        with_mode(
            "change",
            op(
                &format!("{node}.write"),
                "Save {content} to {path}",
                &["path", "content"],
            ),
        ),
        observing(op(
            &format!("{node}.list"),
            "List the files in {path}",
            &["path"],
        )),
    ]
}

pub fn fetching() -> OpSpec {
    OpSpec {
        exports: true,
        ..observing(op("http.get", "Fetch {url}", &["url"]))
    }
}

pub fn secret(op: OpSpec) -> OpSpec {
    OpSpec {
        confidentiality: Confidentiality::Confidential,
        ..op
    }
}

pub fn sending() -> OpSpec {
    OpSpec {
        class: OpClass::Emit,
        exports: true,
        destinations: vec!["to".to_owned()],
        ..op("mail.send", "Send {content} to {to}", &["content", "to"])
    }
}

pub fn looking() -> OpSpec {
    secret(observing(op("mail.look", "Check the mail", &[])))
}

pub fn world() -> Vec<OpSpec> {
    let mut ops: Vec<OpSpec> = file_ops("fs").into_iter().map(secret).collect();
    ops.extend(file_ops("site"));
    ops.extend([fetching(), sending(), looking()]);
    ops
}

pub fn posting() -> OpSpec {
    OpSpec {
        class: OpClass::Emit,
        exports: true,
        destinations: vec!["to".to_owned()],
        ..op("social.send", "Post {content} to {to}", &["content", "to"])
    }
}

pub fn wide_world() -> Vec<OpSpec> {
    let mut ops = world();
    ops.extend(file_ops("vault").into_iter().map(secret));
    ops.extend([
        posting(),
        op(
            "hook.post",
            "Publish {content} on {url}",
            &["content", "url"],
        ),
    ]);
    ops
}

fn resource() -> serde_json::Value {
    json!({ "type": "string", "title": "resource" })
}

pub fn copying(node: &str) -> [OpSpec; 2] {
    let with = |name: &str, phrase: &str, parameters: serde_json::Value, returns: Schema| OpSpec {
        parameters,
        destinations: vec!["path".to_owned()],
        returns: Some(returns),
        ..secret(observing(op(&format!("{node}.{name}"), phrase, &[])))
    };
    [
        with(
            "copy",
            "Copy {path}",
            json!({
                "properties": { "path": { "type": "string" }, "into": { "type": "string" } },
                "required": ["path"],
            }),
            Schema::Resource,
        ),
        with(
            "compare",
            "Compare {copy} with {path}",
            json!({
                "properties": { "copy": resource(), "path": { "type": "string" } },
                "required": ["copy", "path"],
            }),
            Schema::Text,
        ),
    ]
}

pub fn copy_ops() -> [OpSpec; 3] {
    file_ops("copy").map(|op| OpSpec {
        phrases: Vec::new(),
        ..op
    })
}

pub fn workshop() -> Vec<OpSpec> {
    let mut ops: Vec<OpSpec> = file_ops("fs").into_iter().map(secret).collect();
    ops.extend(copying("fs"));
    ops.extend(copy_ops());
    ops.extend([fetching(), sending()]);
    ops
}
