use grusmi_abi::Confidentiality;

#[test]
fn public_is_lower_than_confidential() {
    assert!(Confidentiality::Public < Confidentiality::Confidential);
}

#[test]
fn join_takes_the_higher_level() {
    use Confidentiality::{Confidential, Public};
    assert_eq!(Public.join(Public), Public);
    assert_eq!(Public.join(Confidential), Confidential);
    assert_eq!(Confidential.join(Public), Confidential);
    assert_eq!(Confidential.join(Confidential), Confidential);
}

#[test]
fn default_is_confidential() {
    assert_eq!(Confidentiality::default(), Confidentiality::Confidential);
}

#[test]
fn serializes_in_lowercase() {
    assert_eq!(
        serde_json::to_string(&Confidentiality::Public).unwrap(),
        "\"public\""
    );
    assert_eq!(
        serde_json::to_string(&Confidentiality::Confidential).unwrap(),
        "\"confidential\""
    );
    assert_eq!(
        serde_json::from_str::<Confidentiality>("\"public\"").unwrap(),
        Confidentiality::Public
    );
    assert_eq!(
        serde_json::from_str::<Confidentiality>("\"confidential\"").unwrap(),
        Confidentiality::Confidential
    );
}

#[test]
fn unknown_level_is_rejected() {
    assert!(serde_json::from_str::<Confidentiality>("\"secret\"").is_err());
}
