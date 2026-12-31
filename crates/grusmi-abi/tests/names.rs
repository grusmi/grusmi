use grusmi_abi::valid_name;

#[test]
fn names_use_lowercase_letters_digits_dashes_and_underscores() {
    assert!(valid_name("reviewer"));
    assert!(valid_name("code-2_fast"));
    assert!(valid_name("0day"));
    assert!(!valid_name(""));
    assert!(!valid_name("-lead"));
    assert!(!valid_name("Reviewer"));
    assert!(!valid_name("has space"));
    assert!(!valid_name("dots.md"));
    assert!(!valid_name(&"a".repeat(65)));
    assert!(valid_name(&"a".repeat(64)));
}
