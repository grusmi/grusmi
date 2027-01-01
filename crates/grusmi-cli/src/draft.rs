use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;

use grusmi_abi::bridge::{
    Hint, NodeOp, ParameterKind, Standing, Survey, SurveyedParameter, SurveyedTool, hints_told,
    is_a_hole_name, is_a_tool_name,
};
use grusmi_abi::control::{Call, DIGEST_MISMATCH};
use grusmi_abi::device::OpClass;
use grusmi_abi::network::{MCP_DRIVER, NetworkRule, network_rules};
use grusmi_abi::registry::RegistryView;
use grusmi_abi::server_box::ServerBox;
use grusmi_abi::{Confidentiality, DriverClass, Isolation, NodeManifest, join_with};
use serde_json::{Value, json};
use toml::Value as Written;

use crate::cli::NewNode;
use crate::client::{Client, ClientError};
use crate::context::Context;
use crate::error::{ErrorCode, Failure};
use crate::install::quoted as shell_quoted;
use crate::live::printable;
use crate::local::LocalServer;
use crate::output::{escaped, print_text, print_value};
use crate::registry::confirms;

const SITE: &str = "site";
const PLACE: &str = "place";
const MOST_WORDS: usize = 5;
const MOST_NAMED: usize = 12;
const LONGEST_NAME: usize = 60;
const CLASS: &str = "class";
const PHRASE: &str = "phrase";
const ARGUMENTS: &str = "arguments";
const VERBS: [&str; 24] = [
    "add", "check", "close", "comment", "count", "create", "delete", "find", "get", "list", "look",
    "merge", "move", "open", "post", "publish", "query", "remove", "reply", "search", "send",
    "show", "update", "write",
];

pub(crate) struct Draft {
    pub(crate) name: String,
    pub(crate) mcp: Option<String>,
    pub(crate) local: Option<LocalServer>,
    pub(crate) tools: Vec<String>,
    pub(crate) secret: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) headers: Vec<String>,
    pub(crate) network: Vec<String>,
    pub(crate) ca_file: Option<PathBuf>,
    pub(crate) compare: bool,
    pub(crate) cases: bool,
    pub(crate) digest: Option<String>,
}

impl From<NewNode> for Draft {
    fn from(wanted: NewNode) -> Draft {
        let NewNode {
            name,
            mcp,
            mcp_box,
            run,
            folders,
            memory_mb,
            tools,
            secret,
            session,
            headers,
            network,
            ca_file,
            compare,
            cases,
            digest,
        } = wanted;
        let local = mcp_box.map(|image| LocalServer {
            image,
            run,
            folders,
            memory_mb,
        });
        Draft {
            name,
            mcp,
            local,
            tools,
            secret,
            session,
            headers,
            network,
            ca_file,
            compare,
            cases,
            digest,
        }
    }
}

pub struct Drafted {
    pub node: NodeManifest,
    pub notes: Vec<String>,
}

pub(crate) fn readable(file: &PathBuf) -> Result<String, Failure> {
    let path = std::path::absolute(file).and_then(|path| path.metadata().map(|_| path));
    path.map(|path| path.display().to_string())
        .map_err(|error| Failure::usage(format!("{}: {error}", file.display())))
}

fn bare_node(draft: &Draft) -> Result<NodeManifest, Failure> {
    let server_box = draft
        .local
        .as_ref()
        .map(LocalServer::declared)
        .transpose()?;
    if draft.mcp.is_none() && server_box.is_none() {
        return Err(Failure::usage(
            "say which server: grusmi node draft <name> with --mcp <url> or --mcp-box <image>, or with --compare or --cases for a node you already have",
        ));
    }
    let url = draft.mcp.iter().map(|url| ("url".to_owned(), url.clone()));
    let mut settings: BTreeMap<String, String> = url.collect();
    if !draft.headers.is_empty() {
        settings.insert("headers".to_owned(), draft.headers.join("; "));
    }
    let ca_file = draft.ca_file.as_ref().map(readable).transpose()?;
    settings.extend(ca_file.clone().map(|path| ("ca_file".to_owned(), path)));
    Ok(NodeManifest {
        name: draft.name.clone(),
        driver: MCP_DRIVER.to_owned(),
        class: DriverClass::Device,
        max_confidentiality: if server_box.is_some() {
            Confidentiality::Confidential
        } else {
            Confidentiality::Public
        },
        settings,
        secrets: draft.secret.clone().into_iter().collect(),
        network: draft.network.clone(),
        paths: ca_file.into_iter().collect(),
        commit: Vec::new(),
        isolation: Isolation::Full,
        core: None,
        server_box,
        session: draft.session.clone(),
        signed_in: None,
        ops: Vec::new(),
    })
}

fn host_of(node: &NodeManifest) -> Result<String, Failure> {
    let network = network_rules(node).map_err(Failure::usage)?;
    let host = network.rules.first().map(|rule| rule.host.to_string());
    host.ok_or_else(|| Failure::usage("the address names no host"))
}

pub fn suggested_class(hints: &[Hint], is_local: bool) -> OpClass {
    let says = |hint| hints.contains(&hint);
    if says(Hint::Destructive) {
        OpClass::Commit
    } else if says(Hint::ReadOnly) {
        OpClass::Observe
    } else if says(Hint::Additive) && is_local {
        OpClass::Change
    } else if says(Hint::Additive) {
        OpClass::Emit
    } else {
        OpClass::Commit
    }
}

fn words_of(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut is_after_lower = false;
    for c in name.chars() {
        let starts = c.is_ascii_uppercase() && is_after_lower;
        if !c.is_ascii_alphanumeric() || starts || words.is_empty() {
            words.push(String::new());
        }
        if let Some(word) = words.last_mut().filter(|_| c.is_ascii_alphanumeric()) {
            word.push(c.to_ascii_lowercase());
        }
        is_after_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
    }
    words.retain(|word| !word.is_empty());
    words
}

fn joined(words: &[String], other: &str) -> String {
    let word = words.join("_");
    if is_a_hole_name(&word) && ![SITE, PLACE].contains(&word.as_str()) {
        word
    } else {
        other.to_owned()
    }
}

fn operation_name(tool: &str, taken: &BTreeSet<String>) -> String {
    let name = joined(&words_of(tool), "use");
    let free = (2_u32..).map(|number| format!("{name}_{number}"));
    std::iter::once(name.clone())
        .chain(free)
        .find(|name| !taken.contains(name))
        .unwrap_or(name)
}

fn capitalized(word: &str) -> String {
    let mut letters = word.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

fn suggested_mode(tool: &str, class: OpClass) -> Option<String> {
    let words = words_of(tool);
    let verb = words
        .into_iter()
        .find(|word| VERBS.contains(&word.as_str()));
    verb.or_else(|| (class == OpClass::Observe).then(|| "read".to_owned()))
}

fn suggested_phrase(tool: &str, holes: &[String], to: &str) -> String {
    let words = words_of(tool);
    let start = match words.as_slice() {
        words if words.is_empty() || words.len() > MOST_WORDS => "Use a tool".to_owned(),
        [verb, rest @ ..] if VERBS.contains(&verb.as_str()) => {
            let mut start = vec![capitalized(verb)];
            start.extend(rest.iter().cloned());
            start.join(" ")
        }
        words => format!("Use {}", words.join(" ")),
    };
    let holes: Vec<String> = holes.iter().map(|hole| format!("{{{hole}}}")).collect();
    let with = if holes.is_empty() {
        String::new()
    } else {
        format!(" with {}", holes.join(" and "))
    };
    if to.is_empty() {
        format!("{start}{with}")
    } else {
        format!("{start}{with} in {{{to}}}")
    }
}

fn named(name: &str) -> String {
    if is_a_tool_name(name) {
        return format!("`{name}`");
    }
    let start: String = name.chars().take(LONGEST_NAME).collect();
    let more = if start.len() < name.len() { "…" } else { "" };
    format!("{}{more}", escaped(&Value::String(start).to_string()))
}

fn some_of(mut items: Vec<String>) -> Vec<String> {
    let more = items.len().saturating_sub(MOST_NAMED);
    if more > 0 {
        items.truncate(MOST_NAMED);
        items.push(format!("{more} more"));
    }
    items
}

fn optional_told(tool: &SurveyedTool, optional: &[&SurveyedParameter]) -> Option<String> {
    let names = optional
        .iter()
        .map(|parameter| format!("{} ({})", named(&parameter.name), parameter.kind.label()));
    let names = some_of(names.collect());
    (!names.is_empty()).then(|| {
        format!(
            "`{}` also takes {}; nothing of it is sent unless you write it in arguments",
            tool.name,
            join_with(&names, "and")
        )
    })
}

fn drafted_op(
    tool: &SurveyedTool,
    taken: &BTreeSet<String>,
    is_local: bool,
) -> (NodeOp, Vec<String>) {
    let class = suggested_class(&tool.hints, is_local);
    let to = match (is_local, class) {
        (false, _) => SITE,
        (true, OpClass::Commit) => PLACE,
        (true, _) => "",
    };
    let mut holes: Vec<String> = Vec::new();
    let mut arguments = BTreeMap::new();
    let mut suggested = vec![CLASS.to_owned(), PHRASE.to_owned()];
    let mut notes = Vec::new();
    let has_required = tool.parameters.iter().any(|parameter| parameter.required);
    let mut is_missing_one = !has_required;
    let mut optional = Vec::new();
    for parameter in &tool.parameters {
        let (name, kind) = (&parameter.name, parameter.kind);
        let is_the_only_one = is_missing_one && kind == ParameterKind::Text;
        is_missing_one &= !is_the_only_one;
        if !parameter.required && !is_the_only_one {
            optional.push(parameter);
            continue;
        }
        if !kind.can_be_filled() {
            arguments.insert(name.clone(), String::new());
            if !suggested.iter().any(|field| field == ARGUMENTS) {
                suggested.push(ARGUMENTS.to_owned());
            }
            notes.push(format!(
                "`{}` requires {}, a {}: a line cannot fill it, so write a fixed value",
                tool.name,
                named(name),
                kind.label()
            ));
            continue;
        }
        let base = joined(&words_of(name), "value");
        let numbered = (2_u32..).map(|number| format!("{base}_{number}"));
        let hole = std::iter::once(base.clone())
            .chain(numbered)
            .find(|hole| !holes.contains(hole))
            .unwrap_or(base);
        arguments.insert(name.clone(), format!("{{{hole}}}"));
        holes.push(hole);
    }
    notes.extend(optional_told(tool, &optional));
    let op = NodeOp {
        name: operation_name(&tool.name, taken),
        tool: tool.name.clone(),
        suggested,
        class,
        mode: suggested_mode(&tool.name, class),
        phrase: suggested_phrase(&tool.name, &holes, to),
        to: to.to_owned(),
        hints: tool.hints.clone(),
        fingerprint: tool.fingerprint.clone(),
        text_fingerprint: Some(tool.text_fingerprint.clone()),
        split: BTreeMap::new(),
        arguments,
    };
    (op, notes)
}

pub fn drafted(bare: NodeManifest, survey: &Survey, wanted: &[String]) -> Result<Drafted, Failure> {
    let is_local = bare.server_box.is_some();
    let mut node = bare;
    if !is_local {
        node.settings.insert(SITE.to_owned(), host_of(&node)?);
    }
    let mut notes = Vec::new();
    let mut taken = BTreeSet::new();
    node.settings
        .insert("confidential".to_owned(), "true".to_owned());
    for name in wanted {
        let tool = survey.tool(name).ok_or_else(|| {
            Failure::new(
                ErrorCode::NotFound,
                format!("the server has no tool `{name}`"),
            )
            .with_hint(format!(
                "see its tools with: grusmi node draft {}",
                node.name
            ))
        })?;
        if let Some(problem) = &tool.problem {
            return Err(Failure::usage(format!(
                "`{name}` cannot be used: {problem}"
            )));
        }
        let (op, told) = drafted_op(tool, &taken, is_local);
        taken.insert(op.name.clone());
        if !tool.description.is_empty() {
            notes.push(format!("the server describes `{name}`:"));
            notes.push(format!("| {}", printable(&tool.description)));
        }
        notes.push(format!(
            "`{name}` {}: its class is suggested as {}",
            hints_told(&tool.hints),
            op.class.label()
        ));
        notes.extend(told);
        if op.class == OpClass::Commit {
            notes.push(format!(
                "a program can only use a commit if the node also has commit = [\"{}.{}\"]",
                node.name, op.name
            ));
        }
        if op.to == PLACE {
            node.settings.insert(PLACE.to_owned(), node.name.clone());
        }
        node.ops.push(op);
    }
    if is_local {
        notes.push(
            "each job has its own box: what the server keeps in memory ends with the job"
                .to_owned(),
        );
    }
    notes.push(
        "nothing is installed; the class and the phrase are only a suggestion: correct them and remove each line `suggested`"
            .to_owned(),
    );
    Ok(Drafted { node, notes })
}

fn told_change(op: &NodeOp, tool: &SurveyedTool) -> Vec<String> {
    let mut told = vec![format!("{}: CHANGED, it is blocked", op.name)];
    if let Some(problem) = &tool.problem {
        told.push(format!("  it cannot be used: {problem}"));
    }
    if tool.hints != op.hints {
        told.push(format!(
            "  before, the server {}; now it {}",
            hints_told(&op.hints),
            hints_told(&tool.hints)
        ));
    }
    let known: BTreeSet<&str> = tool
        .parameters
        .iter()
        .map(|parameter| parameter.name.as_str())
        .collect();
    for name in op
        .arguments
        .keys()
        .filter(|name| !known.contains(name.as_str()))
    {
        told.push(format!("  it no longer takes {}", named(name)));
    }
    told.push(format!("| {}", signature(tool)));
    told
}

pub(crate) fn missing_told(missing: &[&SurveyedParameter]) -> String {
    let names = missing
        .iter()
        .map(|parameter| format!("{} ({})", named(&parameter.name), parameter.kind.label()));
    join_with(&some_of(names.collect()), "and")
}

fn completed(op: NodeOp, missing: &[&SurveyedParameter]) -> NodeOp {
    if missing.is_empty() {
        return op;
    }
    let mut op = op;
    let names = missing.iter().map(|parameter| parameter.name.clone());
    op.arguments.extend(names.map(|name| (name, String::new())));
    if !op.suggested.iter().any(|field| field == ARGUMENTS) {
        op.suggested.push(ARGUMENTS.to_owned());
    }
    op
}

pub fn compared(node: &NodeManifest, survey: &Survey) -> Drafted {
    let mut notes = Vec::new();
    let mut now = node.clone();
    now.ops.clear();
    for op in &node.ops {
        let renewed = |tool: &SurveyedTool| NodeOp {
            hints: tool.hints.clone(),
            fingerprint: tool.fingerprint.clone(),
            text_fingerprint: Some(tool.text_fingerprint.clone()),
            ..op.clone()
        };
        let missing = survey.missing_in(op);
        match survey.standing_of(op) {
            Standing::Same => {
                notes.push(format!("{}: the same", op.name));
                now.ops.push(completed(op.clone(), &missing));
            }
            Standing::OtherText(tool) => {
                notes.push(format!(
                    "{}: only its text changed, and it goes on working",
                    op.name
                ));
                notes.push(format!("| {}", printable(&tool.description)));
                now.ops.push(completed(renewed(tool), &missing));
            }
            Standing::Changed(tool) => {
                notes.extend(told_change(op, tool));
                let renewed = NodeOp {
                    suggested: [CLASS, PHRASE, ARGUMENTS].map(str::to_owned).into(),
                    ..renewed(tool)
                };
                now.ops.push(completed(renewed, &missing));
            }
            Standing::Gone => {
                notes.push(format!(
                    "{}: GONE, the server no longer has `{}`",
                    op.name, op.tool
                ));
            }
        }
        if !missing.is_empty() {
            notes.push(format!(
                "  the server requires {} and {} does not send it: every call fails until you write it in arguments",
                missing_told(&missing),
                op.name
            ));
        }
    }
    Drafted { node: now, notes }
}

fn signature(tool: &SurveyedTool) -> String {
    let (required, optional): (Vec<_>, Vec<_>) = tool
        .parameters
        .iter()
        .partition(|parameter| parameter.required);
    let names: Vec<String> = required
        .into_iter()
        .chain(optional)
        .map(|parameter| {
            let mark = if parameter.required { "" } else { "?" };
            let name = if is_a_tool_name(&parameter.name) {
                parameter.name.clone()
            } else {
                named(&parameter.name)
            };
            format!("{name}{mark}")
        })
        .collect();
    printable(&format!("{} ({})", tool.name, some_of(names).join(", ")))
}

pub fn tools_text(node: &NodeManifest, survey: &Survey) -> String {
    let server = match &node.server_box {
        Some(server_box) => format!(
            "`{}`, in a box of {},",
            server_box.run_told(),
            server_box.short_image()
        ),
        None => node.settings.get("url").cloned().unwrap_or_default(),
    };
    let plural = if survey.tools.len() == 1 { "" } else { "s" };
    let mut lines = vec![
        format!(
            "{}: {} speaks MCP {} and has {} tool{plural}",
            node.name,
            printable(&server),
            printable(&survey.revision),
            survey.tools.len()
        ),
        "what the server says about them is a hint, not a proof".to_owned(),
    ];
    let signatures: Vec<String> = survey.tools.iter().map(signature).collect();
    let width = signatures.iter().map(|text| text.chars().count()).max();
    let width = width.unwrap_or_default().min(60);
    for (tool, signature) in survey.tools.iter().zip(signatures) {
        let said = match &tool.problem {
            Some(problem) => format!("cannot be used: {problem}"),
            None => hints_told(&tool.hints),
        };
        lines.push(format!("| {signature:<width$}  {said}"));
    }
    lines.join("\n")
}

fn quoted(text: &str) -> String {
    Written::String(text.to_owned()).to_string()
}

fn key(text: &str) -> String {
    let is_bare = !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte));
    if is_bare {
        text.to_owned()
    } else {
        escaped(&Value::String(text.to_owned()).to_string())
    }
}

fn list(items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|item| quoted(item)).collect();
    format!("[{}]", items.join(", "))
}

fn inline(entries: &BTreeMap<String, String>) -> String {
    let entries: Vec<String> = entries
        .iter()
        .map(|(name, value)| format!("{} = {}", key(name), quoted(value)))
        .collect();
    format!("{{ {} }}", entries.join(", "))
}

fn box_section(server_box: &ServerBox) -> Vec<String> {
    let mut lines = vec![
        String::new(),
        "[box]".to_owned(),
        format!("image = {}", quoted(&server_box.image)),
        format!("run = {}", list(&server_box.run)),
        format!("memory_mb = {}", server_box.memory_mb),
    ];
    for folder in &server_box.folders {
        lines.push(String::new());
        lines.push("[[box.folders]]".to_owned());
        lines.push(format!("path = {}", quoted(&folder.path)));
        lines.push(format!("at = {}", quoted(&folder.at)));
        lines.extend(folder.change.then(|| "change = true".to_owned()));
    }
    lines
}

fn op_lines(op: &NodeOp) -> Vec<String> {
    let mut lines = vec![
        String::new(),
        "[[ops]]".to_owned(),
        format!("name = {}", quoted(&op.name)),
        format!("tool = {}", quoted(&op.tool)),
    ];
    if !op.suggested.is_empty() {
        lines.push(format!("suggested = {}", list(&op.suggested)));
    }
    lines.push(format!("class = {}", quoted(op.class.label())));
    lines.extend(
        op.mode
            .iter()
            .map(|mode| format!("mode = {}", quoted(mode))),
    );
    lines.push(format!("phrase = {}", quoted(&op.phrase)));
    if !op.to.is_empty() {
        lines.push(format!("to = {}", quoted(&op.to)));
    }
    if !op.split.is_empty() {
        lines.push(format!("split = {}", inline(&op.split)));
    }
    if !op.arguments.is_empty() {
        lines.push(format!("arguments = {}", inline(&op.arguments)));
    }
    if !op.hints.is_empty() {
        let hints = op.hints.iter().map(|hint| json!(hint));
        let hints: Vec<String> = hints.map(|hint| hint.to_string()).collect();
        lines.push(format!("hints = [{}]", hints.join(", ")));
    }
    lines.push(format!("fingerprint = {}", quoted(&op.fingerprint)));
    lines.extend(
        op.text_fingerprint
            .iter()
            .map(|text| format!("text_fingerprint = {}", quoted(text))),
    );
    lines
}

pub fn node_file(node: &NodeManifest) -> String {
    let level = match node.max_confidentiality {
        Confidentiality::Public => "public",
        Confidentiality::Confidential => "confidential",
    };
    let mut lines = vec![
        format!("name = {}", quoted(&node.name)),
        format!("driver = {}", quoted(&node.driver)),
        format!("class = {}", quoted(node.class.label())),
        format!("max_confidentiality = {}", quoted(level)),
    ];
    let session = node.session.iter();
    lines.extend(session.map(|name| format!("session = {}", quoted(name))));
    for (name, items) in [
        ("secrets", &node.secrets),
        ("network", &node.network),
        ("paths", &node.paths),
        ("commit", &node.commit),
    ] {
        if !items.is_empty() {
            lines.push(format!("{name} = {}", list(items)));
        }
    }
    if !node.isolation.is_full() {
        lines.push(format!("isolation = {}", json!(node.isolation)));
    }
    lines.push(String::new());
    lines.push("[settings]".to_owned());
    for (name, value) in &node.settings {
        lines.push(format!("{} = {}", key(name), quoted(value)));
    }
    lines.extend(node.server_box.iter().flat_map(box_section));
    lines.extend(node.ops.iter().flat_map(op_lines));
    lines.push(String::new());
    lines.join("\n")
}

pub fn case_section(node: &NodeManifest) -> String {
    let node_name = key(&node.name);
    let specs = node.specs_of_ops();
    let is_confidential = specs
        .iter()
        .any(|spec| spec.confidentiality == Confidentiality::Confidential);
    let mut lines = vec![
        format!("[nodes.{node_name}]"),
        format!("confidential = {is_confidential}"),
    ];
    let goes_to = specs.iter().flat_map(|spec| &spec.destinations);
    let goes_to: BTreeSet<&String> = goes_to.collect();
    let places: Vec<String> = node
        .settings
        .iter()
        .filter(|(name, _)| goes_to.contains(name))
        .map(|(name, places)| format!("{} = {}", key(name), quoted(places)))
        .collect();
    lines.extend((!places.is_empty()).then(|| format!("settings = {{ {} }}", places.join(", "))));
    for (op, spec) in node.ops.iter().zip(&specs) {
        lines.push(String::new());
        lines.push(format!("[[nodes.{node_name}.ops]]"));
        lines.push(format!("name = {}", quoted(&op.name)));
        lines.push(format!("class = {}", quoted(spec.class.label())));
        let mode = spec.mode.iter();
        lines.extend(mode.map(|mode| format!("mode = {}", quoted(mode))));
        lines.extend(spec.exports.then(|| "exports = true".to_owned()));
        if !spec.destinations.is_empty() {
            lines.push(format!("destinations = {}", list(&spec.destinations)));
        }
        lines.push(format!("phrases = {}", list(&spec.phrases)));
    }
    lines.push(String::new());
    lines.join("\n")
}

fn first_to_try(survey: &Survey) -> Option<&SurveyedTool> {
    let usable = || survey.tools.iter().filter(|tool| tool.problem.is_none());
    usable()
        .find(|tool| tool.hints.contains(&Hint::ReadOnly))
        .or_else(|| usable().next())
}

fn next_step(draft: &Draft, tool: &str) -> String {
    let box_flags = draft.local.as_ref().map(LocalServer::flags);
    let box_flags = box_flags.unwrap_or_default();
    let mut words: Vec<&str> = box_flags.iter().map(String::as_str).collect();
    words.extend(draft.mcp.iter().flat_map(|url| ["--mcp", url]));
    words.extend(draft.secret.iter().flat_map(|name| ["--secret", name]));
    words.extend(draft.session.iter().flat_map(|name| ["--session", name]));
    words.extend(draft.headers.iter().flat_map(|header| ["--header", header]));
    words.extend(draft.network.iter().flat_map(|rule| ["--network", rule]));
    let ca_file = draft
        .ca_file
        .as_ref()
        .map(|path| path.display().to_string());
    words.extend(ca_file.iter().flat_map(|path| ["--ca-file", path]));
    words.extend(["--tool", tool]);
    let words: Vec<String> = words.into_iter().map(shell_quoted).collect();
    let name = &draft.name;
    format!(
        "next: grusmi node draft {name} {} > {name}.toml",
        words.join(" ")
    )
}

fn what_it_runs(server_box: &ServerBox) -> String {
    let folders = server_box.folders_told();
    format!(
        "run `{}` of the image {} in a box without network{}",
        server_box.run_told(),
        server_box.short_image(),
        folders
            .map(|told| format!(" that {told}"))
            .unwrap_or_default()
    )
}

fn what_it_gives(node: &NodeManifest) -> Result<String, Failure> {
    if let Some(server_box) = &node.server_box {
        return Ok(what_it_runs(server_box));
    }
    let network = network_rules(node).map_err(Failure::usage)?;
    let rules: Vec<String> = network.rules.iter().map(NetworkRule::to_string).collect();
    let address = join_with(&rules, "and");
    Ok(match node.secrets.first() {
        Some(secret) => format!("send the secret `{secret}` to {address}"),
        None => format!("reach {address}, an address of your own network"),
    })
}

fn accepts(
    context: &mut Context<'_>,
    node: &NodeManifest,
    out: &mut impl Write,
) -> Result<bool, Failure> {
    let asked = format!("To list its tools, {}? [y/N] ", what_it_gives(node)?);
    write!(out, "{}", printable(&asked))
        .and_then(|()| out.flush())
        .map_err(|error| Failure::daemon(format!("cannot write the output: {error}")))?;
    let mut answer = String::new();
    context
        .input
        .read_line(&mut answer)
        .map_err(|error| Failure::daemon(format!("cannot read the answer: {error}")))?;
    Ok(confirms(&answer))
}

pub(crate) async fn survey(
    client: &mut Client,
    node: &NodeManifest,
    approve: Option<String>,
) -> Result<Survey, ClientError> {
    let call = Call::NodeSurvey {
        manifest: Box::new(node.clone()),
        approve,
    };
    let answer = client.call(call).await?;
    serde_json::from_value(answer)
        .map_err(|error| ClientError::Transport(format!("unexpected survey: {error}")))
}

fn needs_a_person(error: &ClientError) -> bool {
    matches!(error, ClientError::Rpc(error) if error.code == DIGEST_MISMATCH)
}

async fn asked(
    client: &mut Client,
    context: &mut Context<'_>,
    node: &NodeManifest,
    digest: Option<String>,
    err: &mut impl Write,
) -> Result<Survey, Failure> {
    let refused = match survey(client, node, digest).await {
        Err(error) if needs_a_person(&error) => error,
        answered => return Ok(answered?),
    };
    let can_ask = context.interactive() || context.answers.is_some();
    if can_ask && accepts(context, node, err)? {
        return Ok(survey(client, node, Some(node.digest())).await?);
    }
    Err(
        Failure::new(ErrorCode::PendingApproval, refused.to_string()).with_hint(format!(
            "a person can accept it with the same command and --digest {}",
            node.digest()
        )),
    )
}

async fn node_with_ops(client: &mut Client, name: &str) -> Result<NodeManifest, Failure> {
    let view: RegistryView = crate::decode(client.call(Call::Registry).await?)?;
    let entry = view
        .nodes
        .into_iter()
        .find(|entry| entry.manifest.name == name)
        .ok_or_else(|| Failure::new(ErrorCode::NotFound, format!("there is no node `{name}`")))?;
    let node = entry.approved.unwrap_or(entry.manifest);
    if node.ops.is_empty() {
        return Err(Failure::usage(format!(
            "node `{name}` declares no operations: its driver brings them"
        )));
    }
    Ok(node)
}

fn print_draft(
    drafted: &Drafted,
    survey: &Survey,
    context: &Context<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Failure> {
    let file = node_file(&drafted.node);
    if context.json {
        let value =
            json!({ "file": file, "node": drafted.node, "notes": drafted.notes, "survey": survey });
        print_value(out, value)?;
        return Ok(0);
    }
    print_text(err, &drafted.notes.join("\n"))?;
    print_text(out, file.trim_end())?;
    Ok(0)
}

pub(crate) async fn run(
    draft: Draft,
    mut context: Context<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Failure> {
    let mut client = Client::connect(&context.socket).await?;
    if draft.cases {
        let node = node_with_ops(&mut client, &draft.name).await?;
        let section = case_section(&node);
        if context.json {
            print_value(out, json!({ "cases": section }))?;
        } else {
            print_text(out, section.trim_end())?;
        }
        return Ok(0);
    }
    if draft.compare {
        let node = node_with_ops(&mut client, &draft.name).await?;
        let survey = asked(&mut client, &mut context, &node, draft.digest, err).await?;
        return print_draft(&compared(&node, &survey), &survey, &context, out, err);
    }
    let node = bare_node(&draft)?;
    let digest = draft.digest.clone();
    let survey = asked(&mut client, &mut context, &node, digest, err).await?;
    if !draft.tools.is_empty() {
        let drafted = drafted(node, &survey, &draft.tools)?;
        return print_draft(&drafted, &survey, &context, out, err);
    }
    if context.json {
        print_value(out, json!({ "survey": survey }))?;
        return Ok(0);
    }
    print_text(out, &tools_text(&node, &survey))?;
    if let Some(tool) = first_to_try(&survey) {
        print_text(out, &next_step(&draft, &tool.name))?;
    }
    Ok(0)
}
