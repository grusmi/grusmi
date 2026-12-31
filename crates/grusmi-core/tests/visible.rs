mod support;

use grusmi_abi::review::{Review, review};
use grusmi_abi::{Executable, JobSpec, Output, Pid};
use grusmi_core::Step;
use serde_json::{Map, Value, json};
use support::{Run, Setup, acting, submitted};

const MOST_STEPS: usize = 100;
const PROGRAM: &str = "Program shop
Goal: Help a small shop answer
Input message: what the customer wrote
Input stars: the stars of the shop, as an integer from 1 to 5

Rate {message} for a shop with {stars} stars, as a rating with urgency from 1 to 5 and reason, into score
Decide what {message} is: order, question or complaint, into kind
If score urgency is 1:
  Write a calm reply to {message}
Otherwise:
  Write a quick reply to {message}
List the products in {message}, as a list of text, into products
For each product in {products}, up to 2 at once, collecting note into notes:
  Write a line about {product} for a {kind}, into note
Agent using docs/ to change, up to 3 actions, as a report with title and pages (integer), into report:
  Put {notes} in one file.
Return report
";
const NAMES: [&str; 10] = [
    "urgency", "reason", "title", "pages", "message", "stars", "score", "kind", "product", "notes",
];
const IN_PARTS: &str = "Program shop
Input message: what the customer wrote
Input stars: the stars of the shop, as an integer from 1 to 5

Think about {message} for a shop with {stars} stars
Polish {message}, using ana/polish, into answer
Return answer
";
const POLISH: &str = "To polish {text}
Input text: a text

Rate {text}, as a rating with tone and reason, into score
Decide what {text} is: calm or angry, into mood
If mood is calm:
  Thank the author of {text}, rated {score}
Write a polite version of {text} for a {mood} reader, into draft
Return draft
";

fn sample(schema: &Value) -> Value {
    if let Some(options) = schema["enum"].as_array() {
        return options[0].clone();
    }
    match schema["type"].as_str() {
        Some("object") => {
            let properties = schema["properties"].as_object().unwrap();
            let fields = properties.iter();
            fields
                .map(|(name, field)| (name.clone(), sample(field)))
                .collect::<Map<String, Value>>()
                .into()
        }
        Some("array") => json!([sample(&schema["items"])]),
        Some("integer" | "number") => schema.get("minimum").cloned().unwrap_or(json!(1)),
        Some("boolean") => json!(true),
        _ => json!("words"),
    }
}

fn heard(executable: &Executable) -> Vec<Value> {
    let mut job_spec = JobSpec::new(executable.clone());
    for (input, value) in executable.inputs.iter().zip(["\"flour\"", "3"]) {
        job_spec
            .arguments
            .insert(input.name.clone(), value.to_owned());
    }
    let mut run = Run::new(Setup::default().build());
    let mut heard = Vec::new();
    let mut pending = vec![run.step(submitted(0, job_spec))];
    while let Some(Step { outputs, .. }) = pending.pop() {
        assert!(heard.len() < MOST_STEPS);
        for output in outputs {
            let Output::InvokeCpu { pid, request, .. } = output else {
                continue;
            };
            let exit = request.tools.iter().find(|tool| tool.name == "sys_exit");
            let result = sample(&exit.unwrap().parameters["properties"]["result"]);
            heard.push(json!([request.messages, request.tools, request.output]));
            let Pid(pid) = pid;
            pending.push(run.call(
                pid,
                "sys_exit",
                json!({ "outcome": "done", "result": result }),
            ));
        }
    }
    heard
}

fn leaves(value: &Value, path: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (name, inner) in object {
                leaves(inner, &format!("{path}/{name}"), found);
            }
        }
        Value::Array(items) => {
            for (index, inner) in items.iter().enumerate() {
                leaves(inner, &format!("{path}/{index}"), found);
            }
        }
        Value::String(_) | Value::Number(_) => found.push(path.to_owned()),
        Value::Bool(_) | Value::Null => {}
    }
}

fn is_not_a_text_of_its_own(path: &str) -> bool {
    let repeats_the_names_of_the_text = path.contains("/reads/");
    repeats_the_names_of_the_text || path.ends_with("/line") || ["/name", "/format"].contains(&path)
}

fn renamed(value: &Value, from: &str, to: &str) -> Value {
    serde_json::from_str(&value.to_string().replace(from, to)).unwrap()
}

fn mutations(whole: &Value, names: &[&str]) -> Vec<(String, Value)> {
    let mut paths = Vec::new();
    leaves(whole, "", &mut paths);
    let mut mutations = Vec::new();
    for path in paths {
        if is_not_a_text_of_its_own(&path) {
            continue;
        }
        let mut mutated = whole.clone();
        let leaf = mutated.pointer_mut(&path).unwrap();
        *leaf = match &*leaf {
            Value::String(text) => json!(format!("{text}x")),
            number => json!(number.as_u64().unwrap() + 1),
        };
        mutations.push((path, mutated));
    }
    for name in names {
        let mutated = renamed(whole, name, &format!("{name}x"));
        mutations.push(((*name).to_owned(), mutated));
    }
    mutations
}

fn shown(executable: &Executable) -> Review {
    review(executable, &|_| None)
}

#[derive(Debug)]
struct Changed {
    path: String,
    review: Review,
}

fn changed_for_a_model(whole: &Executable, names: &[&str]) -> Vec<Changed> {
    let (before, told) = (heard(whole), shown(whole));
    let mut changed = Vec::new();
    for (path, mutated) in mutations(&serde_json::to_value(whole).unwrap(), names) {
        let Ok(mutated) = Executable::from_json(&mutated.to_string()) else {
            continue;
        };
        if heard(&mutated) == before {
            continue;
        }
        let review = shown(&mutated);
        let is_shown =
            !review.reworded_since(&told).is_empty() || !review.changes_since(&told).is_empty();
        assert!(is_shown, "{path} reaches a model and is not shown");
        changed.push(Changed { path, review });
    }
    changed
}

fn assert_known(changed: &[Changed], paths: &[&str]) {
    let known: Vec<&str> = changed.iter().map(|one| one.path.as_str()).collect();
    for path in paths {
        assert!(known.contains(path), "{path}: {known:#?}");
    }
}

#[test]
fn every_text_that_reaches_a_model_is_shown_before_an_approval() {
    let whole = acting(PROGRAM);
    assert_eq!(heard(&whole).len(), 6);
    assert_known(
        &changed_for_a_model(&whole, &NAMES),
        &[
            "/body/0/schema/title",
            "/goal",
            "/body/1/options/0",
            "urgency",
            "stars",
        ],
    );
}

fn file_of<'e>(whole: &'e Executable, path: &str) -> Option<&'e str> {
    let index = path.strip_prefix("/body/")?.split('/').next()?;
    let step = &whole.body[index.parse::<usize>().unwrap()];
    whole.line_table.find(step.line()).map(|(file, _)| file)
}

#[test]
fn every_text_of_a_part_by_others_that_reaches_a_model_is_shown_as_theirs() {
    let parts = [("ana/polish".to_owned(), POLISH.to_owned())].into();
    let phrases = grusmi_lang::Phrases::builtin().with_parts(parts);
    let whole = grusmi_lang::compile(IN_PARTS, &phrases).unwrap();
    assert_eq!(heard(&whole).len(), 5);
    let changed = changed_for_a_model(&whole, &["tone", "reason", "mood", "message"]);
    let told = shown(&whole).by_others;
    let (theirs, own): (Vec<&Changed>, Vec<&Changed>) = changed
        .iter()
        .partition(|one| file_of(&whole, &one.path) == Some("ana/polish"));
    assert!(theirs.len() > 8 && own.len() > 2, "{theirs:?} {own:?}");
    for one in theirs {
        assert_ne!(one.review.by_others, told, "{}", one.path);
    }
    assert_known(
        &changed,
        &["/body/0/text", "/body/1/text", "/body/2/options/0", "tone"],
    );
}
