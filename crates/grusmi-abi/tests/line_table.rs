use grusmi_abi::{LineTable, Unit};
use serde_json::json;

fn unit(file: &str, after: u32, lines: u32) -> Unit {
    Unit {
        file: file.to_owned(),
        after,
        lines,
        gets: Vec::new(),
        gives: None,
    }
}

fn customers() -> LineTable {
    LineTable::new(vec![
        unit("customers", 0, 11),
        unit("classify", 11, 5),
        unit("ana/polite-reply", 16, 6),
        unit("classify", 22, 5),
    ])
}

#[test]
fn a_line_is_told_with_its_file() {
    let table = customers();
    for (line, place) in [
        (1, "customers:1"),
        (11, "customers:11"),
        (12, "classify:1"),
        (16, "classify:5"),
        (17, "ana/polite-reply:1"),
        (27, "classify:5"),
    ] {
        assert_eq!(table.place(line).as_deref(), Some(place));
        assert_eq!(table.label(line), place);
    }
}

#[test]
fn a_line_outside_every_file_keeps_its_number() {
    assert_eq!(customers().place(0), None);
    assert_eq!(customers().place(28), None);
    assert_eq!(customers().label(28), "line 28");
    assert_eq!(LineTable::default().label(4), "line 4");
}

#[test]
fn only_a_file_in_the_folder_of_an_author_is_by_others() {
    let by_others: Vec<bool> = customers().units().iter().map(Unit::is_by_others).collect();
    assert_eq!(by_others, [false, false, true, false]);
}

#[test]
fn a_table_is_written_as_a_plain_list() {
    let table = LineTable::new(vec![Unit {
        gets: vec!["message".to_owned()],
        gives: Some("kind".to_owned()),
        ..unit("classify", 11, 5)
    }]);
    let written = json!([
        { "file": "classify", "after": 11, "lines": 5, "gets": ["message"], "gives": "kind" }
    ]);
    assert_eq!(serde_json::to_value(&table).unwrap(), written);
    assert_eq!(serde_json::from_value::<LineTable>(written).unwrap(), table);
}
