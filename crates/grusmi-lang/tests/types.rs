mod support;

use grusmi_abi::{Executable, Field, Range, Record, Schema, Step};
use grusmi_lang::CompileError;
use serde_json::Number;
use support::compile;

fn number(text: &str) -> Number {
    serde_json::from_str(text).unwrap()
}

fn range(minimum: &str, maximum: &str) -> Range {
    Range {
        minimum: Some(number(minimum)),
        maximum: Some(number(maximum)),
    }
}

fn words(words: &[&str]) -> Schema {
    Schema::OneOf(words.iter().map(|word| (*word).to_owned()).collect())
}

fn list(items: Schema) -> Schema {
    Schema::List(Box::new(items))
}

fn record(name: &str, fields: &[(&str, Schema)]) -> Schema {
    Schema::Record(Record {
        name: name.to_owned(),
        fields: fields
            .iter()
            .map(|(name, schema)| Field {
                name: (*name).to_owned(),
                schema: schema.clone(),
            })
            .collect(),
    })
}

fn program(kind: &str) -> Result<Executable, CompileError> {
    compile(&format!(
        "Program p\n\nLook at it, as {kind}, into it\nReturn it\n"
    ))
}

fn type_of(kind: &str) -> Schema {
    let exe = program(kind).unwrap_or_else(|error| panic!("{kind}: {error}"));
    let Step::Instruct { schema, .. } = &exe.body[0] else {
        panic!("not an instruction")
    };
    schema.clone()
}

fn problem(kind: &str) -> String {
    program(kind).unwrap_err().message
}

#[test]
fn a_record_with_a_range_compiles() {
    let exe = compile(
        "Program p\nInput logs: x\nInput errors: x\nInput code: x\n\nDiagnose the bug using {logs}, {errors} and {code},\n  as a diagnosis with cause, module and severity from 1 to 5, into diagnosis\nReturn diagnosis\n",
    )
    .unwrap();
    let diagnosis = record(
        "diagnosis",
        &[
            ("cause", Schema::Text),
            ("module", Schema::Text),
            ("severity", Schema::Integer(range("1", "5"))),
        ],
    );
    assert_eq!(
        exe.body[0],
        Step::Instruct {
            line: 6,
            text: "Diagnose the bug using {logs}, {errors} and {code}".to_owned(),
            schema: diagnosis.clone(),
            into: Some("diagnosis".to_owned()),
            can: Vec::new(),
            reads: vec!["logs".to_owned(), "errors".to_owned(), "code".to_owned()],
        }
    );
    assert_eq!(exe.output, diagnosis);
}

#[test]
fn simple_types_compile() {
    let cases = [
        ("text", Schema::Text),
        ("number", Schema::Number(Range::default())),
        ("a number", Schema::Number(Range::default())),
        ("a number from 0.5 to 2", Schema::Number(range("0.5", "2"))),
        ("integer", Schema::Integer(Range::default())),
        ("an integer", Schema::Integer(Range::default())),
        ("an integer from -3 to 5", Schema::Integer(range("-3", "5"))),
        ("yes or no", Schema::YesNo),
        ("a file name", Schema::FileName),
        ("a list of file name", list(Schema::FileName)),
        (
            "an entry with name (file name)",
            record("entry", &[("name", Schema::FileName)]),
        ),
        (
            "one of bug, question or feature",
            words(&["bug", "question", "feature"]),
        ),
        ("a list of text", list(Schema::Text)),
        ("a list of texts", list(Schema::Text)),
        ("a list of file names", list(Schema::FileName)),
        ("a list of numbers", list(Schema::Number(Range::default()))),
        (
            "a list of integers",
            list(Schema::Integer(Range::default())),
        ),
        (
            "a list of integers from 1 to 5",
            list(Schema::Integer(range("1", "5"))),
        ),
        (
            "a list of numbers from 0 to 1",
            list(Schema::Number(range("0", "1"))),
        ),
        (
            "a list of integer from 1 to 5",
            list(Schema::Integer(range("1", "5"))),
        ),
        (
            "a list of one of bug or feature",
            list(words(&["bug", "feature"])),
        ),
        (
            "a person with name",
            record("person", &[("name", Schema::Text)]),
        ),
    ];
    for (text, schema) in cases {
        assert_eq!(type_of(text), schema, "{text}");
    }
}

#[test]
fn a_field_with_parentheses_keeps_its_commas() {
    assert_eq!(
        type_of(
            "a ticket with kind (one of bug, question or feature), tags (a list of text), urgent (yes or no) and score (a number from 0 to 1)"
        ),
        record(
            "ticket",
            &[
                ("kind", words(&["bug", "question", "feature"])),
                ("tags", list(Schema::Text)),
                ("urgent", Schema::YesNo),
                ("score", Schema::Number(range("0", "1"))),
            ]
        )
    );
}

#[test]
fn a_decimal_bound_makes_a_number() {
    assert_eq!(
        type_of("a grade with score from 0.5 to 5 and level from 1 to 5"),
        record(
            "grade",
            &[
                ("score", Schema::Number(range("0.5", "5"))),
                ("level", Schema::Integer(range("1", "5"))),
            ]
        )
    );
}

#[test]
fn an_unknown_type_does_not_compile() {
    let error =
        compile("Program p\n\nSummarize it, as short as possible, into note\n").unwrap_err();
    assert_eq!(error.line, 3);
    assert!(error.message.contains("is not a type"), "{error}");
    assert!(error.message.contains("reword"), "{error}");
    let comma = compile("Program p\n\nDo it, as asked, as a number, into note\n").unwrap_err();
    assert!(comma.message.contains("is not a type"), "{comma}");
}

#[test]
fn as_needs_into() {
    let error = compile("Program p\n\nCount the lines, as an integer\n").unwrap_err();
    assert_eq!(error.line, 3);
    assert!(error.message.contains(", into <name>"), "{error}");
    let prose = compile("Program p\n\nSay it, as short as possible\n").unwrap_err();
    assert!(prose.message.contains("is not a type"), "{prose}");
}

#[test]
fn a_record_inside_a_record_is_rejected() {
    for kind in [
        "a ticket with owner (a person with name and age)",
        "a ticket with owners (a list of a person with name)",
        "a list of a person with name",
    ] {
        assert!(problem(kind).contains("cannot contain an object"), "{kind}");
    }
}

#[test]
fn a_repeated_field_is_rejected() {
    assert_eq!(
        problem("a bug with cause and cause"),
        "the field cause is repeated"
    );
}

#[test]
fn a_range_backwards_is_rejected() {
    for kind in ["an integer from 5 to 1", "a bug with severity from 5 to 1"] {
        assert_eq!(
            problem(kind),
            "the range from 5 to 1 is backwards",
            "{kind}"
        );
    }
}

#[test]
fn malformed_types_are_rejected() {
    for kind in [
        "a list",
        "a list of",
        "a bug with",
        "a bug with cause,module",
        "a bug with cause and",
        "a bug with a, b, and c",
        "a bug with a and b and c",
        "a bug with kind (one of a, b",
        "a bug with kind )text(",
        "a bug with Cause",
        "a big bug with cause",
        "an integer from 0.5 to 2",
        "an integer from 1",
        "a number from one to two",
        "a number from 1e2 to 1e3",
        "a number with decimals",
        "one of a",
        "one of a or a",
        "yes",
        "a text",
    ] {
        assert!(program(kind).is_err(), "{kind}");
    }
}

#[test]
fn a_typed_branch_compiles_in_parallel() {
    let exe = compile("Program p\n\nIn parallel:\n  Count a, as an integer, into a\n  Open b,\n    as text, into b\nCount {a} and {b}, as an integer, into total\nReturn total\n").unwrap();
    assert_eq!(exe.output, Schema::Integer(Range::default()));
}

#[test]
fn a_bound_that_would_be_rounded_is_rejected() {
    for bounds in [
        "from 9007199254740993.0 to 9007199254740995",
        "from 1 to 9007199254740992.5",
        "from 1 to 18446744073709551617",
        "from 9007199254740996.0 to 9007199254740995",
    ] {
        assert!(program(&format!("a number {bounds}")).is_err(), "{bounds}");
    }
}

#[test]
fn an_integer_that_does_not_fit_in_64_signed_bits_is_rejected() {
    for bounds in [
        "from 1 to 9223372036854775807",
        "from -9223372036854775808 to 1",
    ] {
        assert!(program(&format!("an integer {bounds}")).is_ok(), "{bounds}");
    }
    for bounds in [
        "from 1 to 9223372036854775808",
        "from 1 to 18446744073709551616",
    ] {
        for kind in [
            format!("an integer {bounds}"),
            format!("a bug with severity {bounds}"),
        ] {
            let error = program(&kind).unwrap_err().to_string();
            assert!(
                error.contains("an integer must fit in 64 signed bits"),
                "{kind}: {error}"
            );
        }
        assert!(program(&format!("a number {bounds}")).is_ok(), "{bounds}");
    }
}

#[test]
fn an_integer_is_not_compared_with_a_number_it_cannot_reach() {
    let compared = |value: &str| {
        compile(&format!(
            "Program p\nInput n: a count, as an integer\n\nIf n is {value}:\n  Return \"many\"\nReturn \"few\"\n"
        ))
    };
    assert!(compared("9223372036854775807 or more").is_ok());
    let error = compared("9223372036854775808 or more").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("an integer must fit in 64 signed bits"),
        "{error}"
    );
}

#[test]
fn an_input_can_be_a_file_name() {
    let exe =
        compile("Program p\nInput file: which one, as a file name\n\nIf file is a.txt:\n  Return file\nReturn \"no\"\n")
            .unwrap();
    assert_eq!(exe.inputs[0].schema, Schema::FileName);
    assert_eq!(exe.output, Schema::Text);
}

fn input(rest: &str) -> Result<grusmi_abi::exe::Input, CompileError> {
    let exe = compile(&format!("Program p\nInput it{rest}\n\nReturn it\n"))?;
    Ok(exe.inputs[0].clone())
}

fn described(description: &str) -> Schema {
    let input =
        input(&format!(": {description}")).unwrap_or_else(|error| panic!("{description}: {error}"));
    assert_eq!(input.description, description);
    input.schema
}

fn misdescribed(description: &str) -> String {
    match input(&format!(": {description}")) {
        Err(error) => {
            assert_eq!(error.line, 2);
            error.message
        }
        Ok(input) => panic!("{description:?} was read as {:?}", input.schema),
    }
}

#[test]
fn a_description_that_is_a_type_is_the_type_of_the_input() {
    for (description, schema) in [
        ("a file name", Schema::FileName),
        ("text", Schema::Text),
        ("yes or no", Schema::YesNo),
        (
            "one of caracas, lima, madrid",
            words(&["caracas", "lima", "madrid"]),
        ),
        ("one of a or b", words(&["a", "b"])),
        ("a number", Schema::Number(Range::default())),
        ("an integer from 1 to 5", Schema::Integer(range("1", "5"))),
        ("a list of text", list(Schema::Text)),
        ("a list of one of a or b", list(words(&["a", "b"]))),
        ("a list of numbers", list(Schema::Number(Range::default()))),
        (
            "a bug with cause and severity from 1 to 5",
            record(
                "bug",
                &[
                    ("cause", Schema::Text),
                    ("severity", Schema::Integer(range("1", "5"))),
                ],
            ),
        ),
    ] {
        assert_eq!(described(description), schema, "{description}");
    }
    let public = input(" (public): one of caracas, lima, madrid").unwrap();
    assert!(public.public);
    assert_eq!(public.schema, words(&["caracas", "lima", "madrid"]));
}

#[test]
fn a_type_after_as_wins_over_the_description() {
    let input = input(": a file name, as text").unwrap();
    assert_eq!(input.schema, Schema::Text);
    assert_eq!(input.description, "a file name");
    let input = self::input(": one of a, as yes or no").unwrap();
    assert_eq!(input.schema, Schema::YesNo);
}

#[test]
fn a_description_that_only_sounds_like_a_type_is_text() {
    for description in [
        "a Jira ticket",
        "a ticket",
        "x",
        "one of our customers",
        "one of our customers, new or old",
        "one of the teams or partners",
        "one of three regions, north to south",
        "one of them",
        "one of Ana's clients",
        "One of our customers.",
        "a number of tickets",
        "a number or a name",
        "a number's owner",
        "a number-one priority",
        "a number from the invoice",
        "a number from one of our invoices",
        "a number from invoices to pay",
        "an integer from the first page to the last",
        "numbers",
        "a file name in reports/",
        "a file names list",
        "file names",
        "yes or no answer of the client",
        "a list of tickets",
        "a list of one of our customers",
        "a list of steps, one of them urgent",
        "a ticket with the details of the client",
        "text of the ticket",
        "the city, one of caracas or lima",
    ] {
        assert_eq!(described(description), Schema::Text, "{description}");
    }
}

#[test]
fn a_description_that_starts_as_a_closed_type_and_is_not_one_does_not_compile() {
    for (description, message) in [
        ("one of a", "a choice needs at least two options"),
        ("one of a, a", "the option a is repeated"),
        ("one of caracas, sao paulo", "invalid option: \"sao paulo\""),
        (
            "one of buenos aires, lima",
            "invalid option: \"buenos aires\"",
        ),
        (
            "one of caracas and lima",
            "invalid option: \"caracas and lima\"",
        ),
        ("one of Lima, Quito", "invalid option: \"Lima\""),
        ("one of 1, 2 or 3", "invalid option: \"1\""),
        ("a number from 5 to 1", "the range from 5 to 1 is backwards"),
        (
            "a number from 1 up",
            "a range must read from <number> to <number>",
        ),
        (
            "a number from one to ten",
            "a range must read from <number> to <number>",
        ),
        (
            "an integer from 1.5 to 3",
            "the bounds of an integer cannot have decimals",
        ),
        ("a list of one of a", "a choice needs at least two options"),
    ] {
        assert_eq!(misdescribed(description), message, "{description}");
    }
    for description in [
        "one of: a, b",
        "One of caracas, lima",
        "A file name",
        "a file name.",
        "a  file name",
        "a file name, such as a.txt",
        "a file name (without its folder)",
        "Yes or No",
        "yes or no, whether to greet",
        "yes or no: whether to greet",
        "a number between 1 and 5",
        "a number between one and five",
        "a number 1 to 5",
        "a number - how many",
        "an integer, how many",
        "A list of yes or no",
    ] {
        assert_eq!(
            misdescribed(description),
            format!(
                "{description:?} starts as a type and is not one; write only the type, such as `one of a or b`, or put it at the end, such as `whether it is urgent, as yes or no`"
            )
        );
    }
}

#[test]
fn a_plural_describes_an_input_as_its_singular_does() {
    let input = |kind: &str| {
        compile(&format!("Program p\nInput x: {kind}\n\nThink of {{x}}\n"))
            .map(|exe| exe.inputs[0].schema.clone())
    };
    assert_eq!(
        input("a list of file names").unwrap(),
        list(Schema::FileName)
    );
    for (plural, singular) in [
        (
            "a list of file names, to read",
            "a list of file name, to read",
        ),
        ("a list of integers from 1", "a list of integer from 1"),
        (
            "a list of numbers: the prices",
            "a list of number: the prices",
        ),
    ] {
        assert!(input(singular).is_err(), "{singular}");
        assert!(input(plural).is_err(), "{plural}");
    }
    assert_eq!(input("a list of textsheets").unwrap(), Schema::Text);
}
