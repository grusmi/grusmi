use grusmi_abi::Confidentiality;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec, PhrasePart, name_in};
use serde_json::json;

fn manifest() -> Manifest {
    Manifest {
        driver: "files".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: Vec::new(),
        ops: vec![OpSpec {
            name: "fs.read".to_owned(),
            description: "Read a file".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
            confidentiality: Confidentiality::Confidential,
            exports: false,
            effects: false,
            class: OpClass::Observe,
            mode: None,
            destinations: vec!["path".to_owned()],
            phrases: vec!["Read {path}".to_owned()],
            returns: None,
        }],
    }
}

#[test]
fn the_digest_is_stable_and_hex() {
    let digest = manifest().digest();
    assert_eq!(digest.len(), 64);
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(digest, manifest().digest());
}

#[test]
fn changing_an_op_changes_the_digest() {
    let original = manifest().digest();
    let mut exporting = manifest();
    exporting.ops[0].exports = true;
    assert_ne!(original, exporting.digest());
    let mut renamed = manifest();
    renamed.ops[0].name = "fs.cat".to_owned();
    assert_ne!(original, renamed.digest());
    let mut bumped = manifest();
    bumped.version = 2;
    assert_ne!(original, bumped.digest());
}

#[test]
fn digest_changes_when_effects_flips() {
    let original = manifest().digest();
    let mut effectful = manifest();
    effectful.ops[0].effects = true;
    assert_ne!(original, effectful.digest());
}

#[test]
fn digest_changes_when_class_changes() {
    let original = manifest().digest();
    let mut other = manifest();
    other.class = DriverClass::Accelerator;
    assert_ne!(original, other.digest());
}

#[test]
fn digest_changes_when_abi_or_flags_change() {
    let original = manifest().digest();
    let mut other = manifest();
    other.abi = vec![1, 2];
    assert_ne!(original, other.digest());
    let mut flagged = manifest();
    flagged.flags = vec!["x-streaming".to_owned()];
    assert_ne!(original, flagged.digest());
}

#[test]
fn effects_defaults_to_true_when_missing() {
    let spec: OpSpec = serde_json::from_value(json!({
        "name": "fs.read",
        "description": "Read a file",
        "parameters": {},
        "confidentiality": "public",
        "exports": false
    }))
    .unwrap();
    assert!(spec.effects);
}

#[test]
fn the_class_serializes_in_lowercase() {
    assert_eq!(
        serde_json::to_string(&DriverClass::Core).unwrap(),
        "\"core\""
    );
    assert_eq!(
        serde_json::to_string(&DriverClass::Accelerator).unwrap(),
        "\"accelerator\""
    );
    assert_eq!(
        serde_json::to_string(&DriverClass::Device).unwrap(),
        "\"device\""
    );
}

#[test]
fn a_manifest_round_trips_through_json() {
    let original = manifest();
    let text = serde_json::to_string(&original).unwrap();
    let back: Manifest = serde_json::from_str(&text).unwrap();
    assert_eq!(original, back);
}

fn writing(phrase: &str) -> OpSpec {
    OpSpec {
        name: "fs.write".to_owned(),
        description: "Write a file".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" },
                "mode": { "type": "integer" }
            },
            "required": ["path", "content"]
        }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: true,
        class: OpClass::Change,
        mode: None,
        destinations: vec!["path".to_owned()],
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

fn problem(phrase: &str) -> String {
    writing(phrase).read_phrases().unwrap_err()
}

#[test]
fn a_phrase_names_its_verb_and_its_holes() {
    let phrases = writing("Save {content} to {path}").read_phrases().unwrap();
    assert_eq!(phrases[0].verb(), "Save");
    assert_eq!(phrases[0].shown(), "Save <content> to <path>");
    assert_eq!(
        phrases[0].parts(),
        [
            PhrasePart::Text("Save ".to_owned()),
            PhrasePart::Hole("content".to_owned()),
            PhrasePart::Text(" to ".to_owned()),
            PhrasePart::Hole("path".to_owned()),
        ]
    );
}

#[test]
fn a_hole_that_is_not_a_parameter_invalidates_the_phrase() {
    assert_eq!(
        problem("Save {text} to {path}"),
        "the phrase `Save {text} to {path}` of `fs.write` has a hole {text} that is not a parameter"
    );
}

#[test]
fn a_repeated_hole_invalidates_the_phrase() {
    assert_eq!(
        problem("Save {content} to {path} and {path}"),
        "the phrase `Save {content} to {path} and {path}` of `fs.write` repeats the hole {path}"
    );
}

#[test]
fn two_holes_without_text_between_them_invalidate_the_phrase() {
    for phrase in ["Save {content}{path}", "Save {content} {path}"] {
        assert_eq!(
            problem(phrase),
            format!(
                "the phrase `{phrase}` of `fs.write` needs text between {{content}} and {{path}}"
            )
        );
    }
}

#[test]
fn a_missing_required_parameter_invalidates_the_phrase() {
    assert_eq!(
        problem("Save to {path}"),
        "the phrase `Save to {path}` of `fs.write` leaves out the required parameter content"
    );
}

#[test]
fn a_hole_for_something_other_than_text_invalidates_the_phrase() {
    assert_eq!(
        problem("Save {content} to {path} as {mode}"),
        "the phrase `Save {content} to {path} as {mode}` of `fs.write` has a hole {mode} for a parameter that is not text"
    );
}

#[test]
fn a_phrase_starts_with_a_verb() {
    for phrase in ["{content} to {path}", "", "\"Save\" {content} to {path}"] {
        assert_eq!(
            problem(phrase),
            format!("the phrase `{phrase}` of `fs.write` must start with a verb")
        );
    }
}

#[test]
fn a_phrase_has_no_marks_that_a_line_uses_for_something_else() {
    for phrase in [
        "Save {content}, to {path}",
        "Save {content} \"to\" {path}",
        "Save {content} to {path",
        "Save {content} to }{path}",
        "Save {content} to\n{path}",
        "Save {content} to {path} ",
    ] {
        assert_eq!(
            problem(phrase),
            format!("the phrase `{phrase}` of `fs.write` can only have words and holes")
        );
    }
}

#[test]
fn a_manifest_is_checked_with_every_phrase_it_declares() {
    assert_eq!(manifest().check(), Ok(()));
    let mut broken = manifest();
    broken.ops.push(writing("Save {content}"));
    assert_eq!(
        broken.check().unwrap_err(),
        "the phrase `Save {content}` of `fs.write` leaves out the required parameter path"
    );
}

#[test]
fn a_manifest_without_phrases_keeps_its_digest() {
    let mut original = manifest();
    original.ops[0].phrases.clear();
    let text = serde_json::to_string(&original).unwrap();
    assert!(!text.contains("phrases"), "{text}");
    let back: Manifest = serde_json::from_str(&text).unwrap();
    assert_eq!(back, original);
    assert_ne!(original.digest(), manifest().digest());
}

#[test]
fn a_phrase_cannot_take_a_word_of_the_kernel() {
    for phrase in [
        "Return {content} to {path}",
        "Tell {content} to {path}",
        "Share {content} with {path}",
    ] {
        let verb = phrase.split(' ').next().unwrap();
        assert_eq!(
            problem(phrase),
            format!("the phrase `{phrase}` of `fs.write` starts with {verb}, a word of the kernel")
        );
    }
}

#[test]
fn two_operations_of_a_node_cannot_share_a_phrase() {
    let mut twice = manifest();
    twice.ops.push(OpSpec {
        name: "fs.cat".to_owned(),
        ..manifest().ops.remove(0)
    });
    assert_eq!(
        twice.check().unwrap_err(),
        "`fs.read` and `fs.cat` have the same phrase `Read {path}`"
    );
}

fn with_phrases(phrases: &[(&str, &str)]) -> Result<(), String> {
    let mut manifest = manifest();
    manifest.ops = phrases
        .iter()
        .map(|(name, phrase)| {
            let mut op = writing(phrase);
            op.name = (*name).to_owned();
            op.parameters["required"] = json!([]);
            op.destinations.clear();
            op
        })
        .collect();
    manifest.check()
}

#[test]
fn the_start_of_a_phrase_cannot_begin_the_one_of_another_operation() {
    for (short, long) in [
        ("List {path}", "List the files in {path}"),
        ("Save {content} to {path}", "Save {content} as a draft"),
        ("Clear the board", "Clear the board of {path}"),
    ] {
        for (first, second) in [(short, long), (long, short)] {
            assert_eq!(
                with_phrases(&[("fs.one", first), ("fs.two", second)]).unwrap_err(),
                format!(
                    "`fs.one` and `fs.two` cannot be told apart: a line that starts like `{first}` can also start like `{second}`"
                )
            );
        }
    }
}

#[test]
fn different_starts_can_share_words() {
    for (first, second) in [
        ("List the files in {path}", "List the folders in {path}"),
        ("Clear the board", "Clear the boards in {path}"),
        ("Read {path}", "Reads {path}"),
    ] {
        assert_eq!(
            with_phrases(&[("fs.one", first), ("fs.two", second)]),
            Ok(()),
            "{first} | {second}"
        );
    }
    assert_eq!(
        with_phrases(&[("fs.one", "Read {path}"), ("fs.one", "Read {path} again")]),
        Ok(())
    );
    assert_eq!(
        with_phrases(&[
            ("fs.list", "List {path}"),
            ("notes.list", "List the notes in {path}")
        ]),
        Ok(())
    );
}

fn sending() -> OpSpec {
    OpSpec {
        name: "mail.send".to_owned(),
        description: "Send a message".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { "content": { "type": "string" }, "to": { "type": "string" } },
            "required": ["content", "to"]
        }),
        confidentiality: Confidentiality::Public,
        exports: true,
        effects: true,
        class: OpClass::Emit,
        mode: None,
        destinations: vec!["to".to_owned()],
        phrases: vec!["Send {content} to {to}".to_owned()],
        returns: None,
    }
}

fn checked(change: impl FnOnce(&mut OpSpec)) -> Result<(), String> {
    let mut op = sending();
    change(&mut op);
    Manifest {
        ops: vec![op],
        ..manifest()
    }
    .check()
}

#[test]
fn an_operation_without_a_class_commits() {
    let spec: OpSpec = serde_json::from_value(json!({
        "name": "mail.send",
        "description": "Send a message",
        "parameters": {},
        "confidentiality": "public",
        "exports": false
    }))
    .unwrap();
    assert_eq!(spec.class, OpClass::Commit);
    assert_eq!(spec.destinations, Vec::<String>::new());
}

#[test]
fn the_class_of_an_operation_is_written_in_lowercase_and_counts_in_the_digest() {
    let written = [
        (OpClass::Observe, "observe"),
        (OpClass::Change, "change"),
        (OpClass::Execute, "execute"),
        (OpClass::Emit, "emit"),
        (OpClass::Commit, "commit"),
    ];
    let mut digests = std::collections::BTreeSet::new();
    for (class, label) in written {
        assert_eq!(serde_json::to_value(class).unwrap(), json!(label));
        assert_eq!(class.label(), label);
        let mut manifest = manifest();
        manifest.ops[0].class = class;
        digests.insert(manifest.digest());
    }
    assert_eq!(digests.len(), written.len());
}

#[test]
fn an_operation_that_observes_cannot_have_effects() {
    let observing = |effects| {
        checked(|op| {
            op.class = OpClass::Observe;
            op.effects = effects;
        })
    };
    assert_eq!(observing(false), Ok(()));
    assert_eq!(
        observing(true).unwrap_err(),
        "`mail.send` is of class observe and cannot have effects"
    );
}

#[test]
fn only_observing_or_emitting_can_export() {
    for class in [OpClass::Observe, OpClass::Emit] {
        let exporting = checked(|op| {
            op.class = class;
            op.effects = class != OpClass::Observe;
        });
        assert_eq!(exporting, Ok(()), "{class:?}");
    }
    for class in [OpClass::Change, OpClass::Execute, OpClass::Commit] {
        assert_eq!(
            checked(|op| op.class = class).unwrap_err(),
            format!(
                "`mail.send` exports and is of class {}: only observe and emit can export",
                class.label()
            )
        );
        let quiet = checked(|op| {
            op.class = class;
            op.exports = false;
        });
        assert_eq!(quiet, Ok(()), "{class:?}");
    }
}

#[test]
fn what_does_more_than_observe_has_effects() {
    for class in [
        OpClass::Change,
        OpClass::Execute,
        OpClass::Emit,
        OpClass::Commit,
    ] {
        let pure = checked(|op| {
            op.class = class;
            op.exports = false;
            op.effects = false;
        });
        assert_eq!(
            pure.unwrap_err(),
            format!(
                "`mail.send` is of class {} and must have effects",
                class.label()
            )
        );
    }
}

#[test]
fn what_leaves_or_commits_declares_its_destinations() {
    assert_eq!(
        checked(|op| op.destinations.clear()).unwrap_err(),
        "`mail.send` is of class emit and must declare its destinations"
    );
    assert_eq!(
        checked(|op| {
            op.class = OpClass::Commit;
            op.exports = false;
            op.destinations.clear();
        })
        .unwrap_err(),
        "`mail.send` is of class commit, like any operation that declares no class, and must declare its destinations"
    );
    let changing = checked(|op| {
        op.class = OpClass::Change;
        op.exports = false;
        op.destinations.clear();
    });
    assert_eq!(changing, Ok(()));
}

#[test]
fn what_observes_and_exports_declares_its_destinations() {
    let observing = |exports: bool| {
        checked(|op| {
            op.class = OpClass::Observe;
            op.effects = false;
            op.exports = exports;
            op.destinations.clear();
        })
    };
    assert_eq!(
        observing(true).unwrap_err(),
        "`mail.send` exports and must declare its destinations"
    );
    assert_eq!(observing(false), Ok(()));
}

#[test]
fn a_path_or_a_url_is_the_only_destination_of_its_operation() {
    let taking = |place: &str, class: OpClass, destinations: &[&str]| {
        checked(|op| {
            op.class = class;
            op.exports = false;
            op.effects = class != OpClass::Observe;
            op.parameters["properties"][place] = json!({ "type": "string" });
            op.parameters["required"] = json!([place, "to"]);
            op.destinations = destinations.iter().map(|&name| name.to_owned()).collect();
            op.phrases = vec![format!("Attach {{{place}}} for {{to}}")];
        })
    };
    for place in ["path", "url"] {
        for class in [OpClass::Observe, OpClass::Change, OpClass::Emit] {
            for destinations in [vec!["to"], vec![place, "to"]] {
                assert_eq!(
                    taking(place, class, &destinations).unwrap_err(),
                    format!(
                        "`mail.send` takes `{place}` and also the destination `to`: a path or a url must be the only one"
                    )
                );
            }
        }
        assert_eq!(taking(place, OpClass::Change, &[place]), Ok(()));
    }
    let both = checked(|op| {
        op.parameters = json!({
            "properties": { "path": { "type": "string" }, "url": { "type": "string" } },
            "required": ["path", "url"]
        });
        op.destinations = vec!["url".to_owned()];
        op.phrases = vec!["Push {path} to {url}".to_owned()];
    });
    assert_eq!(
        both.unwrap_err(),
        "`mail.send` takes `path` and also the destination `url`: a path or a url must be the only one"
    );
}

#[test]
fn a_destination_is_a_parameter() {
    assert_eq!(
        checked(|op| op.destinations.push("cc".to_owned())).unwrap_err(),
        "`mail.send` declares the destination `cc`, which is not a parameter"
    );
}

#[test]
fn a_phrase_names_every_destination() {
    let copying = |class: OpClass, phrase: &str| {
        checked(|op| {
            op.class = class;
            op.exports = false;
            op.effects = class != OpClass::Observe;
            op.parameters["properties"]["cc"] = json!({ "type": "string" });
            op.parameters["required"] = json!(["content"]);
            op.destinations = vec!["to".to_owned(), "cc".to_owned()];
            op.phrases = vec![phrase.to_owned()];
        })
    };
    for class in [
        OpClass::Observe,
        OpClass::Change,
        OpClass::Emit,
        OpClass::Commit,
    ] {
        for (phrase, missing) in [
            ("Announce {content}", "to"),
            ("Send {content} to {to}", "cc"),
        ] {
            assert_eq!(
                copying(class, phrase).unwrap_err(),
                format!(
                    "the phrase `{phrase}` of `mail.send` does not name the destination `{missing}`"
                )
            );
        }
        assert_eq!(
            copying(class, "Send {content} to {to} and {cc}"),
            Ok(()),
            "{class:?}"
        );
    }
}

fn playing(mode: &str) -> Result<(), String> {
    checked(|op| op.mode = Some(mode.to_owned()))
}

#[test]
fn the_mode_of_an_operation_is_one_lowercase_word() {
    for mode in ["play", "change", "half_time", "level2"] {
        assert_eq!(playing(mode), Ok(()), "{mode}");
    }
    for mode in ["", "Play", "play now", "2play", "play,", "to-play"] {
        assert_eq!(
            playing(mode).unwrap_err(),
            format!("`mail.send` declares the mode `{mode}`, which must be one lowercase word")
        );
    }
}

#[test]
fn a_mode_counts_in_the_digest_and_its_absence_does_not() {
    let original = manifest();
    let text = serde_json::to_string(&original).unwrap();
    assert!(!text.contains("mode"), "{text}");
    let mut playing = manifest();
    playing.ops[0].mode = Some("play".to_owned());
    assert_ne!(playing.digest(), original.digest());
    let text = serde_json::to_string(&playing).unwrap();
    assert_eq!(serde_json::from_str::<Manifest>(&text).unwrap(), playing);
}

#[test]
fn a_phrase_cannot_start_like_an_agent() {
    assert_eq!(
        problem("Agent {content} to {path}"),
        "the phrase `Agent {content} to {path}` of `fs.write` starts with Agent, a word of the kernel"
    );
}

fn moving(phrase: &str) -> OpSpec {
    OpSpec {
        name: "transfer.move".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": { "path": { "type": "string" }, "url": { "type": "string" } },
            "required": ["path", "url"]
        }),
        ..writing(phrase)
    }
}

#[test]
fn a_phrase_cannot_reach_a_path_and_a_site() {
    for phrase in ["Upload {path} to {url}", "Download {url} to {path}"] {
        assert_eq!(
            moving(phrase).read_phrases().unwrap_err(),
            format!(
                "the phrase `{phrase}` of `transfer.move` has {{path}} and {{url}}: a line can only reach one of them"
            )
        );
    }
}

#[test]
fn a_hole_comes_after_a_space() {
    for (phrase, hole) in [
        ("Save {content} to{path}", "path"),
        ("Save {content} to:{path}", "path"),
        ("Save {content} to ({path})", "path"),
    ] {
        assert_eq!(
            problem(phrase),
            format!("the phrase `{phrase}` of `fs.write` needs a space before {{{hole}}}")
        );
    }
}

#[test]
fn an_operation_takes_the_name_of_its_node() {
    for (own, shown) in [
        ("mail.send", "work.send"),
        ("mail.box.empty", "work.box.empty"),
        ("issues", "work.issues"),
    ] {
        assert_eq!(name_in("work", own), shown);
    }
    let named = manifest().in_node("work").unwrap();
    assert_eq!(named.ops[0].name, "work.read");
    assert_eq!(named.ops[0].phrases, manifest().ops[0].phrases);
    assert_eq!(named.driver, manifest().driver);
}
