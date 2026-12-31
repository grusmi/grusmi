mod support;

use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::Piece;
use grusmi_abi::{Executable, LineTable, Step, Unit};
use grusmi_lang::{
    CompileError, LONGEST_PART, LONGEST_SOURCE, MOST_PARTS, Parts, Phrases, compile,
    named_neighbours, named_parts,
};
use support::world;

const CUSTOMERS: &str = "Program customers\nGoal: Help a small shop answer its customers\nInput file: a file name\n\nRead inbox/{file}, using fs, into message\nClassify {message}, using ./classify, into kind\nIf kind is complaint:\n  File the complaint {message} of {file}, using ./file-complaint\nReturn kind\n";
const CLASSIFY: &str = "To classify {message}\nInput message: a message from a customer\n\nDecide what {message} is: order, question or complaint, into kind\nReturn kind\n";
const FILE_COMPLAINT: &str = "To file the complaint {message} of {file}\nInput message: a message from a customer\nInput file: a file name\n\nSummarize the complaint in {message} in one line, into summary\nSave {summary} to complaints/{file}, using fs\nTell the operator {summary}\n";

fn parts(written: &[(&str, &str)]) -> Parts {
    written
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect()
}

fn built(source: &str, written: &[(&str, &str)]) -> Result<Executable, CompileError> {
    let phrases = Phrases::new(&world()).unwrap().with_parts(parts(written));
    compile(source, &phrases)
}

fn customers(source: &str) -> Result<Executable, CompileError> {
    built(
        source,
        &[("classify", CLASSIFY), ("file-complaint", FILE_COMPLAINT)],
    )
}

fn problem(source: &str, written: &[(&str, &str)]) -> String {
    built(source, written).unwrap_err().to_string()
}

fn with_classify(source: &str) -> Result<Executable, CompileError> {
    built(source, &[("classify", CLASSIFY)])
}

fn using(line: &str) -> String {
    format!("Program p\nInput text: a text\n\n{line}\nReturn kind\n")
}

fn thinking(steps: &[Step]) -> Vec<String> {
    let mut told = Vec::new();
    for step in steps {
        match step {
            Step::Instruct { text, into, .. } => told.push(format!("{text} > {into:?}")),
            Step::Decide { question, into, .. } => told.push(format!("{question} > {into}")),
            Step::If { then, .. } => told.extend(thinking(then)),
            _ => {}
        }
    }
    told
}

#[test]
fn a_program_with_parts_is_the_same_as_one_written_whole() {
    let whole = "Program customers\nGoal: Help a small shop answer its customers\nInput file: a file name\n\nRead inbox/{file}, using fs, into message\nDecide what {message} is: order, question or complaint, into kind\nIf kind is complaint:\n  Summarize the complaint in {message} in one line, into summary\n  Save {summary} to complaints/{file}, using fs\n  Tell the operator {summary}\nReturn kind\n";
    let joined = customers(CUSTOMERS).unwrap();
    let whole = compile(whole, &Phrases::new(&world()).unwrap()).unwrap();
    assert_eq!(joined.can, whole.can);
    assert_eq!(joined.output, whole.output);
    let texts = |executable: &Executable| -> Vec<String> {
        let written = grusmi_abi::wording::instructions(executable);
        written.into_iter().map(|line| line.text).collect()
    };
    let joined: Vec<String> = texts(&joined)
        .iter()
        .map(|text| text.replace(", using fs", ""))
        .collect();
    assert_eq!(joined, texts(&whole));
}

#[test]
fn every_line_says_its_file() {
    let joined = customers(CUSTOMERS).unwrap();
    let unit = |file: &str, after, lines, gets: &[&str], gives: Option<&str>| Unit {
        file: file.to_owned(),
        after,
        lines,
        gets: gets.iter().map(ToString::to_string).collect(),
        gives: gives.map(str::to_owned),
    };
    assert_eq!(
        joined.line_table,
        LineTable::new(vec![
            unit("customers", 0, 9, &[], None),
            unit("classify", 9, 5, &["message"], Some("kind")),
            unit("file-complaint", 14, 7, &["message", "file"], None),
        ])
    );
    let places: Vec<String> = joined
        .permissions()
        .iter()
        .flat_map(|permission| permission.lines.clone())
        .map(|line| joined.label(line))
        .collect();
    assert_eq!(
        places,
        ["customers:5", "file-complaint:6", "file-complaint:7"]
    );
}

#[test]
fn a_program_without_parts_has_no_table_and_keeps_its_hash() {
    let source = "Program p\nInput file: a file name\n\nRead inbox/{file}, using fs, into message\nReturn message\n";
    let alone = compile(source, &Phrases::new(&world()).unwrap()).unwrap();
    let beside = customers(source).unwrap();
    assert!(
        !serde_json::to_string(&alone)
            .unwrap()
            .contains("line_table")
    );
    assert_eq!(alone, beside);
    assert_eq!(
        alone.digest(),
        "1f311671288cff43e0ffc6492d1247202c0986e62b948a773419a2ea6fc6e4a1"
    );
}

#[test]
fn the_names_inside_a_part_never_meet_the_ones_outside() {
    let part = "To answer {message}\nInput message: a text\n\nWrite a reply to {message}, into draft\nRewrite {draft} with care, into answer\nReturn answer\n";
    let source = "Program p\nInput note: a text\n\nAnswer {note}, using ./answer, into first\nWrite a title for {first}, into draft\nAnswer {draft}, using ./answer, into second\nReturn second\n";
    let joined = built(source, &[("answer", part)]).unwrap();
    assert_eq!(
        thinking(&joined.body),
        [
            "Write a reply to {note} > Some(\"draft_2\")",
            "Rewrite {draft_2} with care > Some(\"first\")",
            "Write a title for {first} > Some(\"draft\")",
            "Write a reply to {draft} > Some(\"draft_3\")",
            "Rewrite {draft_3} with care > Some(\"second\")",
        ]
    );
}

#[test]
fn a_name_of_a_part_cannot_be_read_outside() {
    let source = "Program p\nInput file: a file name\n\nRead inbox/{file}, using fs, into message\nFile the complaint {message} of {file}, using ./file-complaint\nReturn summary\n";
    assert_eq!(
        customers(source).unwrap_err().to_string(),
        "p:6: Return uses \"summary\", which is not defined here"
    );
}

#[test]
fn a_part_cannot_read_what_it_was_not_given() {
    let part = "To greet {name}\nInput name: a text\n\nGreet {name} and tell them {secret}, into greeting\nReturn greeting\n";
    let source = "Program p\nInput secret: a text\nInput who: a text\n\nGreet {who}, using ./greet, into greeting\nReturn greeting\n";
    assert_eq!(
        problem(source, &[("greet", part)]),
        "greet:4: secret is not defined here"
    );
}

#[test]
fn loops_branches_and_agents_are_renamed_whole() {
    let part = "To sort {notes}\nInput notes: a text\n\nList the people in {notes}, as a list of text, into people\nFor each person in {people}, collecting line into lines:\n  Write a line about {person}, as one of a or b, into line\nDecide whether {lines} matter: yes or no, into matter\nIf matter is yes:\n  Agent using https://a.com, up to 3 actions:\n    Put {lines} in a file.\nReturn matter\n";
    let source = "Program p\nInput people: a text\nInput person: a text\nInput line: a text\nInput lines: a text\n\nWrite {people} {person} {line} {lines}, into matter_2\nSort {matter_2}, using ./sort, into matter\nReturn matter\n";
    let joined = built(source, &[("sort", part)]).unwrap();
    let written: Vec<String> = grusmi_abi::wording::instructions(&joined)
        .into_iter()
        .skip(5)
        .map(|line| line.text)
        .collect();
    assert_eq!(
        written,
        [
            "List the people in {matter_2}, as a list of text, into people_2",
            "For each person_2 in {people_2}, collecting line_2 into lines_2:",
            "  Write a line about {person_2}, as one of a or b, into line_2",
            "Decide whether {lines_2} matter: yes or no, into matter",
            "If matter is yes:",
            "  Agent using http.get on a.com, up to 3 actions:",
            "    Put {lines_2} in a file.",
            "Return matter",
        ]
    );
}

#[test]
fn a_mark_that_does_not_fit_never_goes_to_a_model() {
    for (line, expected) in [
        (
            "Classify {text}, using ./clasify, into kind",
            "p:4: there is no part clasify: write clasify.grus next to the program, or use other words after using to ask a model",
        ),
        (
            "Clasify {text}, using ./classify, into kind",
            "p:4: this is not the phrase of classify: write Classify {message}, using ./classify, into <name>, with a variable in each hole",
        ),
        (
            "Classify {text} {text}, using ./classify, into kind",
            "p:4: this is not the phrase of classify",
        ),
        (
            "Classify the text, using ./classify, into kind",
            "p:4: this is not the phrase of classify",
        ),
        (
            "Classify \"hello\", using ./classify, into kind",
            "p:4: this is not the phrase of classify",
        ),
        (
            "Classify {text}, using ./Classify, into kind",
            "p:4: `./Classify` is not the name of a part",
        ),
        (
            "Classify {text}, using yes/no, into kind",
            "p:4: there is no part yes/no",
        ),
        (
            "Classify {text}, using yes/no",
            "p:4: there is no part yes/no",
        ),
        (
            "Decide what {text} is, using yes/no: yes or no, into kind",
            "p:4: there is no part yes/no",
        ),
        (
            "Classify {text}, using ana/classify, into kind",
            "p:4: there is no part ana/classify",
        ),
        (
            "Classify {text}, into kind, using ./classify",
            "p:4: a part is used as <its phrase>, using <part>, into <name>, once each and in that order",
        ),
        (
            "Classify {text},using ./classify, into kind",
            "p:4: a part is used as",
        ),
        (
            "Classify {text} using ./classify, into kind",
            "p:4: a part is used as",
        ),
        (
            "Classify {text}, Using ./classify, into kind",
            "p:4: a part is used as",
        ),
        (
            "Classify {text}, using ./classify,into kind",
            "p:4: a part is used as",
        ),
        (
            "Classify {text}, using ./ana/classify, into kind",
            "p:4: `./ana/classify` is not the name of a part",
        ),
        (
            "Classify {text}, using ana/missing, in Spanish, into kind",
            "p:4: there is no part ana/missing",
        ),
        (
            "Classify {text}, using ./missing,into kind",
            "p:4: there is no part missing",
        ),
        (
            "Classify {text}, using ./missing into kind",
            "p:4: there is no part missing",
        ),
        (
            "Classify {text}, using ./classify into kind",
            "p:4: a part is used as",
        ),
        (
            "Classify {text}, using ./classify please, into kind",
            "p:4: a part is used as",
        ),
        (
            "Classify {text}, using ./classify, using ./classify, into kind",
            "p:4: a part is used as",
        ),
        (
            "Classify {text}, using ./classify, into",
            "p:4: a part is used as",
        ),
        (
            "Classify {text}, as text, using ./classify, into kind",
            "p:4: a part is used as",
        ),
        (
            "Classify {text}, using ./classify, as text, into kind",
            "p:4: classify already says the type of what it gives: remove , as",
        ),
        (
            "Classify {text}, using ./classify",
            "p:4: classify gives one of order, question or complaint: write , into <name>",
        ),
        (
            "Classify {text}, us\u{200b}ing ./classify, into kind",
            "line 4: this line has a character that nobody can see (U+200B)",
        ),
        (
            "Classify {text}, using ./classify\u{200b}, into kind",
            "p:4: this line has a character that nobody can see",
        ),
        (
            "Classify {other}, using ./classify, into kind",
            "p:4: other is not defined here",
        ),
        (
            "Classify {text}, using ./classify, into text",
            "p:4: text is also what classify gets",
        ),
    ] {
        let message = with_classify(&using(line)).unwrap_err().to_string();
        assert!(message.starts_with(expected), "{line}\n{message}");
    }
}

#[test]
fn a_missing_part_is_an_error_also_when_no_part_is_given() {
    assert_eq!(
        problem(&using("Classify {text}, using ./classify, into kind"), &[]),
        "p:4: there is no part classify: write classify.grus next to the program, or use other words after using to ask a model"
    );
}

#[test]
fn several_words_after_using_are_words_for_a_model() {
    let source = using("Write a note about {text}, using emojis and jokes, into kind");
    assert!(built(&source, &[]).is_ok());
    let quoted = using("Write \"a note, using ./emojis\" about {text}, into kind");
    assert!(built(&quoted, &[]).is_ok());
}

#[test]
fn a_word_without_a_path_is_a_word_for_a_model() {
    for clause in ["emojis", "Spanish", "JSON", "simple words", "classify"] {
        let source = using(&format!("Translate {{text}}, using {clause}, into kind"));
        let alone = built(&source, &[]).unwrap();
        assert_eq!(
            thinking(&alone.body),
            [format!(
                "Translate {{text}}, using {clause} > Some(\"kind\")"
            )]
        );
    }
}

fn with_reply(source: &str) -> Result<Executable, CompileError> {
    let reply =
        "To reply to {text}\nInput text: a text\n\nThink of {text}, into kind\nReturn kind\n";
    built(source, &[("ana/reply", reply), ("reply", reply)])
}

const LOOSE: [&str; 15] = [
    "Reply to {text} using ana/reply, into kind",
    "Using ana/reply reply to {text}, into kind",
    "Reply to {text} (using ana/reply), into kind",
    "Reply to {text};using ana/reply, into kind",
    "Reply to {text}, using ana/reply in Spanish, into kind",
    "Reply to {text}, using ana/reply., into kind",
    "Reply to {text}, using ana/reply into the night, into kind",
    "Decide what {text} is using ana/reply: yes or no, into kind",
    "Decide what {text} is, using ana/reply as a guide: yes or no, into kind",
    "Reply to {text}, using (ana/reply), into kind",
    "Reply to {text}, using `ana/reply`, into kind",
    "Reply to {text}, using 'ana/reply', into kind",
    "Reply to {text}, using [ana/reply], into kind",
    "Reply to {text}, using “ana/reply”, into kind",
    "Reply to {text}, using **ana/reply**, into kind",
];

#[test]
fn a_part_by_others_named_in_another_form_does_not_compile_when_it_exists() {
    let wanted = "p:4: ana/reply is a part next to the program: to use it, write , using ana/reply; to ask a model instead, use other words";
    for line in LOOSE {
        let message = with_reply(&using(line)).unwrap_err().to_string();
        assert_eq!(message.replace("line 4", "p:4"), wanted, "{line}");
        assert!(built(&using(line), &[]).is_ok(), "{line}");
    }
    assert!(with_reply(&using("Reply to {text}, using ana/reply, into kind")).is_ok());
}

#[test]
fn an_objective_follows_the_same_rule_as_an_instruction() {
    for line in LOOSE.into_iter().filter(|line| !line.starts_with("Decide")) {
        let source = format!(
            "Program p\nInput text: a text\n\nAgent using https://a.com, up to 3 actions, into kind:\n  {line}\nReturn kind\n"
        );
        let message = with_reply(&source).unwrap_err().to_string();
        assert!(
            message.contains("an objective cannot use ana/reply"),
            "{line}\n{message}"
        );
        assert!(built(&source, &[]).is_ok(), "{line}");
    }
}

#[test]
fn a_path_that_is_not_the_name_of_a_part_is_text() {
    for line in [
        "Improve {text}, using src/lib.rs as a guide, into kind",
        "Improve {text}, using src/lib.rs, into kind",
        "Explain {text}, using https://example.com/docs, into kind",
        "Format {text}, using UTF-8/ASCII, into kind",
        "Classify {text}, using ../classify, into kind",
        "Classify {text}, using ana/bob/classify, into kind",
        "Write a summary of {text}, using yes/no questions, into kind",
        "Decide whether {text} is ok, using yes/no rules: yes or no, into kind",
        "Answer {text} using and/or, into kind",
        "Improve {text}, using (src/lib.rs), into kind",
    ] {
        let alone = built(&using(line), &[]).unwrap_or_else(|error| panic!("{line}\n{error}"));
        assert!(alone.line_table.is_empty());
        assert!(named_parts(&using(line)).is_empty(), "{line}");
    }
}

#[test]
fn the_header_is_never_searched_for_parts() {
    let header = "Program p\nGoal: Answer in style, using yes/no\nInput text: a text, using ana/reply\nInput more: a text, using simple\n\n";
    let good = format!("{header}Allow two days for {{text}} and {{more}}, into out\nReturn out\n");
    assert!(named_parts(&good).is_empty() && named_neighbours(&good).is_empty());
    assert_eq!(built(&good, &[]), with_reply(&good));
    assert!(built(&good, &[]).is_ok());
    let wrong = format!("{header}Think of {{text}} and {{other}}\n");
    assert_eq!(
        built(&wrong, &[]).unwrap_err().to_string(),
        "line 6: other is not defined here"
    );
}

#[test]
fn a_character_that_nobody_can_see_is_refused_in_every_program() {
    for hidden in [
        '\u{fe00}',
        '\u{fe0f}',
        '\u{e0041}',
        '\u{e0100}',
        '\u{e01ef}',
        '\u{200b}',
    ] {
        let own = [
            format!(
                "Program p\nGoal: Be po{hidden}lite\nInput text: a text\n\nThink of {{text}}\n"
            ),
            format!("Program p\nInput text: a te{hidden}xt\n\nThink of {{text}}\n"),
            using(&format!(
                "Write a po{hidden}lite reply to {{text}}, into kind"
            )),
            using(&format!(
                "Tell the operator \"po{hidden}lite\"\nThink of {{text}}, into kind"
            )),
            format!(
                "Program p\nInput text: a text\n\nAgent using https://a.com, up to 2 actions:\n  Be po{hidden}lite with {{text}}\n"
            ),
        ];
        let code = format!("(U+{:04X})", u32::from(hidden));
        for source in own {
            let message = built(&source, &[]).unwrap_err().to_string();
            assert!(message.contains(&code), "{source}\n{message}");
        }
        let part = CLASSIFY.replace("Decide what", &format!("Decide wh{hidden}at"));
        let line = using("Classify {text}, using ./classify, into kind");
        let message = problem(&line, &[("classify", &part)]);
        assert!(
            message.starts_with("classify:4: ") && message.contains(&code),
            "{message}"
        );
    }
    let emoji = using("Write a reply to {text} with ⚠\u{fe0f} or 🌧\u{fe0f}, into kind");
    assert!(built(&emoji, &[]).is_ok());
}

#[test]
fn every_part_that_comes_in_has_a_limit_also_one_that_nothing_uses() {
    let long = format!("To rest\n\nThink\n{}", "a".repeat(LONGEST_PART));
    assert_eq!(
        problem(
            &using("Think of {text}, into kind"),
            &[("ana/unused", &long)]
        ),
        "ana/unused:1: a part has at most 65536 bytes"
    );
}

#[test]
fn a_word_that_is_a_part_next_to_the_program_never_goes_to_a_model() {
    for line in [
        "Classify {text}, using classify, into kind",
        "Classify {text},using classify,into kind",
        "Classify {text}, using classify, in Spanish, into kind",
    ] {
        assert_eq!(
            with_classify(&using(line)).unwrap_err().to_string(),
            "line 4: classify is a part next to the program: to use it, write , using ./classify; to ask a model instead, use other words"
        );
    }
    let prose = using("Classify {text}, using classify and care, into kind");
    assert_eq!(with_classify(&prose), built(&prose, &[]));
    let line = using("Classify {text}, using classify, into kind");
    let other = [("classify", "Program classify\n\nThink\n")];
    assert_eq!(built(&line, &other), built(&line, &[]));
}

#[test]
fn a_name_that_is_not_one_of_a_part_is_refused_wherever_it_comes_from() {
    let source = using("Write {text}, into kind");
    for name in [
        "../outside",
        "ana:1/evil",
        "customers:5",
        "./classify",
        "a\\b",
        "",
        "/etc/x",
        "Ana/x",
    ] {
        assert_eq!(
            problem(&source, &[(name, CLASSIFY)]),
            format!("line 1: `{name}` is not the name of a part")
        );
    }
}

#[test]
fn a_word_of_an_action_that_is_called_into_is_not_a_variable() {
    let store = OpSpec {
        class: OpClass::Emit,
        destinations: vec!["into".to_owned()],
        ..support::op("bucket.put", "Store {text} into {into}", &["text", "into"])
    };
    let part =
        "To put {draft}\nInput draft: a text\n\nStore {draft} into draft, into out\nReturn out\n";
    let phrases = Phrases::new([&store])
        .unwrap()
        .with_parts([("store".to_owned(), part.to_owned())].into());
    let joined = compile(&using("Put {text}, using ./store, into kind"), &phrases).unwrap();
    let Step::Act { arguments, .. } = &joined.body[0] else {
        panic!("{joined:?}");
    };
    assert_eq!(arguments["into"], [Piece::Text("draft".to_owned())]);
    assert_eq!(arguments["text"], [Piece::Var("text".to_owned())]);
}

#[test]
fn a_file_that_is_not_a_part_says_what_it_is() {
    let line = using("Classify {text}, using ./classify, into kind");
    assert_eq!(
        problem(&line, &[("classify", "Program classify\n\nThink\n")]),
        "p:4: classify is a program, not a part: a part starts with To <phrase>"
    );
    assert_eq!(
        problem(&line, &[("classify", "Classify things\n")]),
        "p:4: classify is not a part: its first line must read To <phrase>"
    );
    assert_eq!(
        problem(CLASSIFY, &[]),
        "line 1: this is a part, not a program: install the program that uses it"
    );
}

#[test]
fn an_action_still_chooses_its_node() {
    let source = "Program p\n\nRead a.md, using site, into kind\nReturn kind\n";
    let alone = built(source, &[]).unwrap();
    assert_eq!(alone, with_classify(source).unwrap());
    assert_eq!(
        problem(
            "Program p\n\nRead a.md, using sites, into kind\nReturn kind\n",
            &[]
        ),
        "line 3: sites does not offer Read: it is offered by fs and site"
    );
    let program = built(source, &[("site", "Program site\n\nThink\n")]).unwrap();
    assert_eq!(program, alone);
}

#[test]
fn a_node_and_a_part_can_have_the_same_name() {
    let part = "To read the mood of {text}\nInput text: a text\n\nDecide the mood of {text}: good or bad, into mood\nReturn mood\n";
    let node = "Program p\n\nRead a.md, using site, into kind\nReturn kind\n";
    assert_eq!(built(node, &[("site", part)]), built(node, &[]));
    let source = using("Read the mood of {text}, using ./site, into kind");
    assert!(built(&source, &[("site", part)]).is_ok());
    let prose = using("Write a note on {text}, using site, into kind");
    assert!(built(&prose, &[]).is_ok());
}

#[test]
fn a_part_is_checked_alone_and_its_errors_say_its_file() {
    for (part, expected) in [
        (
            "To classify\n\nDecide what it is: a or b, into kind\nReturn kind\n",
            "",
        ),
        (
            "To classify {message}\n\nThink about {message}, into kind\nReturn kind\n",
            "classify:1: {message} needs a line below: Input message: <what it is>",
        ),
        (
            "To classify\nInput message: a text\n\nThink about {message}, into kind\nReturn kind\n",
            "classify:2: input message is not in the phrase of the part: write {message} in it",
        ),
        (
            "To classify {message} {message}\nInput message: a text\n\nThink about {message}, into kind\nReturn kind\n",
            "classify:1: the phrase of the part repeats {message}",
        ),
        (
            "To classify {message}\nInput message (public): a text\n\nThink about {message}, into kind\nReturn kind\n",
            "classify:2: a part cannot make message public",
        ),
        (
            "To classify\nGoal: x\n\nThink, into kind\nReturn kind\n",
            "classify:2: a part cannot have lines of Goal",
        ),
        (
            "To classify\nShare a/ with b.com\n\nThink, into kind\nReturn kind\n",
            "classify:2: a part cannot have lines of Share",
        ),
        (
            "To classify\n\nThink, into kind\nAllow ana/x to sys_tell\nReturn kind\n",
            "classify:4: a part cannot have lines of Allow",
        ),
        (
            "To classify\n\nThink, using ./other, into kind\nReturn kind\n",
            "classify:3: a part cannot use another part",
        ),
        (
            "To classify\n\nThink, into kind\nIf kind is x:\n  Return kind\nReturn kind\n",
            "classify:5: a part has only one Return, and it is its last line",
        ),
        (
            "To classify\n\nThink, into kind\nReturn \"kind\"\n",
            "classify:4: a part returns a whole variable that one of its lines creates",
        ),
        (
            "To classify {message}\nInput message: a text\n\nThink\nReturn message\n",
            "classify:5: a part returns a whole variable that one of its lines creates",
        ),
        (
            "To classify\n\nThink, into kind\nThink, into other\nReturn kind\n",
            "classify:4: other is never used",
        ),
        (
            "To classify\n\nThink about \u{202e}this, into kind\nReturn kind\n",
            "classify:3: this line has a character that nobody can see (U+202E): remove it",
        ),
        ("To classify\n", "classify:1: the part has no steps"),
        ("To classify\n\nReturn kind\n", "classify:3: Return uses"),
        (
            "To classify, using x\n\nThink, into kind\nReturn kind\n",
            "classify:1: the phrase of a part can only have words and holes",
        ),
    ] {
        let source = "Program p\n\nClassify, using ./classify, into kind\nReturn kind\n";
        let told = built(source, &[("classify", part)]);
        match expected {
            "" => assert!(told.is_ok(), "{told:?}"),
            expected => {
                let message = told.unwrap_err().to_string();
                assert!(message.starts_with(expected), "{part}\n{message}");
            }
        }
    }
}

#[test]
fn what_a_part_gets_has_to_fit_its_inputs() {
    let part = |kind: &str| {
        format!(
            "To take {{it}}\nInput it: {kind}\n\nThink about {{it}}, into thought\nReturn thought\n"
        )
    };
    let given = |wanted: &str, kind: &str| {
        let source = format!(
            "Program p\nInput x: {kind}\n\nTake {{x}}, using ./take, into kind\nReturn kind\n"
        );
        built(&source, &[("take", &part(wanted))])
    };
    for (wanted, kind) in [
        ("a text", "one of a or b"),
        ("a text", "a file name"),
        ("one of a, b or c", "one of a or b"),
        ("an integer from 1 to 9", "an integer from 2 to 5"),
        ("a number", "an integer from 2 to 5"),
        ("a list of text", "a list of file names"),
        ("yes or no", "yes or no"),
    ] {
        assert!(given(wanted, kind).is_ok(), "{wanted} takes {kind}");
    }
    for (wanted, kind) in [
        ("a file name", "a text"),
        ("one of a or b", "one of a, b or c"),
        ("one of a or b", "a text"),
        ("an integer from 2 to 5", "an integer from 1 to 9"),
        ("an integer from 2 to 5", "an integer"),
        ("an integer", "a number"),
        ("a text", "yes or no"),
        ("a text", "a list of text"),
        ("a list of file names", "a list of text"),
    ] {
        let message = given(wanted, kind).unwrap_err().to_string();
        assert!(
            message.starts_with("p:4: {it} of take is ") && message.contains(" and x is "),
            "{message}"
        );
    }
}

#[test]
fn a_part_stays_out_of_parallel_lines_and_objectives() {
    assert_eq!(
        with_classify("Program p\nInput text: a text\n\nIn parallel:\n  Classify {text}, using ./classify, into kind\n  Think\nReturn kind\n")
            .unwrap_err()
            .to_string(),
        "p:5: a part cannot go inside In parallel: use classify before it or after it"
    );
    assert_eq!(
        with_classify("Program p\nInput text: a text\n\nAgent using https://a.com, up to 3 actions, into kind:\n  Classify {text}, using ./classify, into kind\nReturn kind\n")
            .unwrap_err()
            .to_string(),
        "p:5: an objective cannot use classify: the kernel does not run what is inside"
    );
    let objective = |line: &str| {
        with_classify(&format!(
            "Program p\nInput text: a text\n\nAgent using https://a.com, up to 3 actions, into kind:\n  {line}\nReturn kind\n"
        ))
    };
    for clause in [
        "./clasify",
        "ana/missing",
        "ana/missing, in Spanish",
        "classify",
    ] {
        let message = objective(&format!("Classify {{text}}, using {clause}"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("an objective cannot use"), "{message}");
    }
    for clause in [
        "src/lib.rs as a guide",
        "Spanish",
        "clasify",
        "https://a.com/x",
    ] {
        assert!(objective(&format!("Improve {{text}}, using {clause}")).is_ok());
    }
}

#[test]
fn a_part_with_a_loop_stays_out_of_a_loop() {
    let part = "To list {text}\nInput text: a text\n\nFor each part of {text}, collecting word into words:\n  Take a word of {part}, into word\nReturn words\n";
    let source = "Program p\nInput text: a text\n\nFor each part of {text}, collecting found into all:\n  List {part}, using ./list, into found\nReturn all\n";
    assert_eq!(
        problem(source, &[("list", part)]),
        "p:5: another loop cannot go inside a loop, and list has it on line 4"
    );
    let once = "Program p\nInput text: a text\n\nList {text}, using ./list, into all\nReturn all\n";
    assert!(built(once, &[("list", part)]).is_ok());
    let inside = "Program p\nInput text: a text\n\nFor each part of {text}, collecting kind into kinds:\n  Classify {part}, using ./classify, into kind\nReturn kinds\n";
    assert!(with_classify(inside).is_ok());
}

#[test]
fn a_loop_keeps_its_rules_with_the_lines_of_a_part() {
    let part = "To keep {text}\nInput text: a text\n\nSave {text} to out/all.txt, using fs\n";
    let source = "Program p\nInput text: a text\n\nFor each part of {text}, up to 3 at once:\n  Keep {part}, using ./keep\n";
    let message = problem(source, &[("keep", part)]);
    assert!(
        message.starts_with("keep:4: several items at once would change the same place"),
        "{message}"
    );
}

#[test]
fn a_part_cannot_have_the_name_of_the_program() {
    let source = "Program classify\nInput text: a text\n\nClassify {text}, using ./classify, into kind\nReturn kind\n";
    assert_eq!(
        with_classify(source).unwrap_err().to_string(),
        "classify:4: classify is also the name of the program: give the file of the part another name"
    );
}

#[test]
fn an_error_of_the_program_also_says_its_file() {
    let source = CUSTOMERS.replace("Return kind", "Return kinds");
    assert_eq!(
        customers(&source).unwrap_err().to_string(),
        "customers:9: Return uses \"kinds\", which is not defined here"
    );
    assert_eq!(
        problem("Program p\n\nReturn kinds\n", &[]),
        "line 3: Return uses \"kinds\", which is not defined here"
    );
}

#[test]
fn the_parts_of_a_program_have_a_limit() {
    let long = format!("{CLASSIFY}{}", "\n".repeat(LONGEST_PART));
    let line = using("Classify {text}, using ./classify, into kind");
    assert_eq!(
        problem(&line, &[("classify", &long)]),
        "classify:1: a part has at most 65536 bytes"
    );
    let many = (0..=MOST_PARTS)
        .map(|number| (format!("part-{number}"), CLASSIFY.to_owned()))
        .collect();
    let phrases = Phrases::builtin().with_parts(many);
    assert_eq!(
        compile(&line, &phrases).unwrap_err().message,
        "a program has at most 64 parts"
    );
    let wide = format!("{CLASSIFY}{}", "\n".repeat(60_000));
    let source = format!(
        "Program p\nInput text: a text\n\n{}Return kind\n",
        "Classify {text}, using ./classify, into kind\n".repeat(3)
    );
    assert_eq!(
        problem(&source, &[("classify", &wide)]),
        "p:5: with its parts this program has more than 100000 lines"
    );
}

#[test]
fn only_the_names_of_the_marks_are_looked_for() {
    let source = "Program p\n\nA {x}, using ./classify, into y\nB, using ana/polite-reply\nC, using emojis and jokes\nRead a.md, using docs\nD, using ../secret\nE, using Upper\nF, using /etc/passwd\nG \"x, using ./quoted\"\nH,\n  using ./wrapped, into z\nI, using ./docs/x\n";
    let found: Vec<String> = named_parts(source).into_iter().collect();
    assert_eq!(found, ["ana/polite-reply", "classify", "wrapped"]);
    let near: Vec<String> = named_neighbours(source).into_iter().collect();
    assert_eq!(near, ["docs"]);
}

#[test]
fn a_part_in_brackets_is_never_text_when_it_exists() {
    let line = using("Reply to {text}, using (./reply), into kind");
    let message = with_reply(&line).unwrap_err().message;
    assert!(message.contains("write , using ./reply"), "{message}");
    assert!(built(&line, &[]).is_ok());
}

#[test]
fn only_the_first_line_of_a_program_says_program() {
    let thermo = "To program the bot for {text}\nInput text: a text\n\nThink of {text}, into kind\nReturn kind\n";
    let known = [("thermo", thermo), ("ana/thermo", thermo)];
    for path in ["./thermo", "ana/thermo"] {
        let line = format!("Program the bot for {{text}}, using {path}, into kind");
        let name = path.trim_start_matches("./");
        assert!(named_parts(&using(&line)).contains(name), "{line}");
        assert!(built(&using(&line), &known).is_ok(), "{line}");
    }
    let loose = using("Program the bot for {text} using ana/thermo, into kind");
    assert!(named_neighbours(&loose).contains("ana/thermo"));
    let message = built(&loose, &known).unwrap_err().message;
    assert!(
        message.contains("is a part next to the program"),
        "{message}"
    );
}

#[test]
fn a_part_named_in_another_form_does_not_compile_next_to_as_many_parts_as_fit() {
    let names: Vec<String> = (0..MOST_PARTS).map(|n| format!("p{n}")).collect();
    let uses: String = names
        .iter()
        .map(|name| format!("Rest, using ./{name}\n"))
        .collect();
    let line = using(&format!(
        "{uses}Reply to {{text}} using ana/reply, into kind"
    ));
    let rest = "To rest\n\nThink\n";
    let mut known: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), rest)).collect();
    assert!(built(&line, &known).is_ok());
    known.push(("ana/reply", rest));
    assert!(problem(&line, &known).contains("ana/reply is a part next to the program"));
}

#[test]
fn a_program_has_a_limit_of_bytes_and_of_lines_also_without_parts() {
    let sized = |bytes: usize| {
        let start = "Program p\n\nThink\n";
        format!("{start}{}", "\n".repeat(90_000)) + &" ".repeat(bytes - start.len() - 90_000)
    };
    assert!(built(&sized(LONGEST_SOURCE), &[]).is_ok());
    assert_eq!(
        problem(&sized(LONGEST_SOURCE + 1), &[]),
        "line 1: a program has at most 1048576 bytes"
    );
    let lines = |count: usize| format!("Program p\n\nThink\n{}", "\n".repeat(count - 3));
    assert!(built(&lines(100_000), &[]).is_ok());
    assert_eq!(
        problem(&lines(100_001), &[]),
        "line 1: a program has at most 100000 lines"
    );
}

#[test]
fn a_program_can_be_written_well_in_every_language() {
    for text in [
        "می\u{200c}خواهم",
        "क्\u{200d}ष",
        "👨\u{200d}👩\u{200d}👧",
        "1\u{fe0f}\u{20e3}",
        "™\u{fe0f}",
    ] {
        assert!(
            built(
                &using(&format!("Write {text} about {{text}}, into kind")),
                &[]
            )
            .is_ok(),
            "{text}"
        );
    }
    let hidden = using("Write a po\u{200d}lite reply to {text}, into kind");
    assert!(problem(&hidden, &[]).contains("U+200D"));
}
