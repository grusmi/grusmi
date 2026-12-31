use grusmi_abi::Schema;
use grusmi_abi::exe::EMPTY_FOLDER;
use serde_json::Value;

const FOLDER_END: char = '/';

pub(crate) enum Given {
    Model,
    Operator,
    Operation,
    Folder,
}

pub(crate) fn read_answer(by: Given, schema: &Schema, answer: String) -> Result<Value, String> {
    match (by, schema) {
        (Given::Model, _) => schema.accept(&Value::from(answer)),
        (_, Schema::Text) => Ok(Value::from(answer)),
        (Given::Folder, Schema::List(items)) => entries(items, &answer)
            .map(|entry| items.read(entry))
            .collect::<Result<Vec<Value>, String>>()
            .map(Value::from)
            .map_err(|_| format!("the result must be {}", schema.describe())),
        (Given::Operator, Schema::YesNo | Schema::OneOf(_)) => schema.read_reply(answer.trim()),
        _ => schema.read_result(answer.trim()),
    }
}

fn entries<'a>(items: &Schema, listing: &'a str) -> impl Iterator<Item = &'a str> {
    let only_files = *items == Schema::FileName;
    listing.split('\n').filter(move |entry| {
        listing != EMPTY_FOLDER && !(only_files && entry.ends_with(FOLDER_END))
    })
}
