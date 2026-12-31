mod support;

use support::compile;

const FIXTURE: &str = include_str!("fixtures/triage.grus");

#[test]
fn the_reference_program_compiles() {
    let exe = compile(FIXTURE).unwrap();
    assert_eq!(exe.name, "triage");
}

#[test]
fn compiling_twice_gives_the_same_digest() {
    assert_eq!(
        compile(FIXTURE).unwrap().digest(),
        compile(FIXTURE).unwrap().digest()
    );
}

#[test]
fn whitespace_variants_compile_to_the_same_bytes() {
    let crlf = FIXTURE.replace('\n', "\r\n");
    let trailing = FIXTURE.replace('\n', "   \n");
    let clean = compile(FIXTURE).unwrap();
    assert_eq!(compile(&crlf).unwrap(), clean);
    assert_eq!(compile(&trailing).unwrap(), clean);
}

const TYPED: &str = "Program typed\nInput level: a level, as an integer from 1 to 5\n\nDiagnose it using {level}, as a diagnosis with cause, zone and severity from 1 to 5, into diagnosis\nReturn diagnosis severity\n";

#[test]
fn a_typed_program_has_a_stable_digest() {
    let exe = compile(TYPED).unwrap();
    assert_eq!(exe.digest(), compile(TYPED).unwrap().digest());
    let spaced = TYPED.replace('\n', "  \r\n");
    assert_eq!(exe.digest(), compile(&spaced).unwrap().digest());
    let loaded = grusmi_abi::Executable::from_json(&serde_json::to_string(&exe).unwrap()).unwrap();
    assert_eq!(loaded.digest(), exe.digest());
}
