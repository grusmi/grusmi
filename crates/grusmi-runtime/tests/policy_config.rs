use std::collections::BTreeSet;

use grusmi_abi::{Action, Dur, Mode};
use grusmi_runtime::{DaemonFile, SuspendAfter};

const PROFILES: &str = r#"
[profiles.strict]
mode = "enforce"
default = "allow"

[[profiles.strict.rules]]
name = "ci-config"
op = "fs.write"
path = ".github/**"
action = "deny"

[[profiles.strict.rules]]
name = "migrations"
op = "fs.write"
path = "migrations/**"
action = "ask"
timeout = "10m"
otherwise = "deny"

[profiles.watch]
mode = "complain"

[users.cli]
capabilities = ["tool:*"]
profile = "strict"
"#;

#[test]
fn a_user_resolves_to_its_profile() {
    let file = DaemonFile::parse(PROFILES).unwrap();
    let policy = file.user_policy("cli").unwrap();
    assert_eq!(policy.profile, "strict");
    assert_eq!(policy.mode, Mode::Enforce);
    assert_eq!(policy.rules.len(), 2);
    assert_eq!(policy.rules[1].timeout, Some(Dur::from_mins(10)));
    let watched = PROFILES.replace("profile = \"strict\"", "profile = \"watch\"");
    let file = DaemonFile::parse(&watched).unwrap();
    let policy = file.user_policy("cli").unwrap();
    assert_eq!(
        (policy.profile.as_str(), policy.mode),
        ("watch", Mode::Complain)
    );
}

#[test]
fn a_section_of_users_without_effect_is_refused() {
    let locked =
        "[profiles.locked]\ndefault = \"deny\"\n[users.cli]\ncapabilities = [\"tool:*\"]\n";
    assert!(DaemonFile::parse(locked).is_ok());
    let section = |name: &str, profile: &str| {
        format!("[users.{name}]\ncapabilities = [\"tool:fs.read\"]\nprofile = \"{profile}\"\n")
    };
    let refused = |sections: &str| DaemonFile::parse(&format!("{locked}{sections}")).unwrap_err();
    assert_eq!(
        refused(&section("worker", "locked")),
        "[users.worker] has no effect: every job runs as the user `cli`; move its limits to [users.cli], where they apply to every program, or remove the section"
    );
    let both = refused(&(section("worker", "locked") + &section("jira", "missing")));
    assert!(
        both.starts_with("[users.jira] and [users.worker] have no effect: "),
        "{both}"
    );
}

#[test]
fn a_user_without_a_profile_allows_everything() {
    let file = DaemonFile::parse("").unwrap();
    let policy = file.user_policy("cli").unwrap();
    assert_eq!(policy.profile, "default");
    assert_eq!(policy.default, Action::Allow);
    assert!(policy.rules.is_empty());
}

#[test]
fn profiles_and_their_users_are_checked_when_the_daemon_starts() {
    let unknown = "[users.cli]\ncapabilities = []\nprofile = \"ghost\"\n";
    assert!(DaemonFile::parse(unknown).unwrap_err().contains("ghost"));
    let bad_op =
        "[profiles.p]\n[[profiles.p.rules]]\nname = \"x\"\nop = \"rm_rf\"\naction = \"deny\"\n";
    assert!(DaemonFile::parse(bad_op).unwrap_err().contains("rm_rf"));
    let bad_rule =
        "[profiles.p]\n[[profiles.p.rules]]\nname = \"x\"\nop = \"fs.write\"\naction = \"ask\"\n";
    assert!(DaemonFile::parse(bad_rule).unwrap_err().contains("timeout"));
    let syscall = "[profiles.p]\n[[profiles.p.rules]]\nname = \"x\"\nop = \"clone\"\nkind = \"fork\"\naction = \"deny\"\n";
    assert!(DaemonFile::parse(syscall).is_ok());
    let retired = syscall.replace("\"clone\"", "\"exec\"");
    assert!(DaemonFile::parse(&retired).unwrap_err().contains("`exec`"));
}

#[test]
fn questions_wait_forever_unless_a_timeout_is_set() {
    let file = DaemonFile::parse("").unwrap();
    assert_eq!(file.kernel.operator_timeout, SuspendAfter::Never);
    let file = DaemonFile::parse("[kernel]\noperator_timeout = \"30m\"\n").unwrap();
    assert_eq!(
        file.kernel.operator_timeout,
        SuspendAfter::After(Dur::from_mins(30))
    );
}

#[test]
fn a_rule_that_an_earlier_one_covers_is_a_warning() {
    let file = DaemonFile::parse(
        "[profiles.p]\n[[profiles.p.rules]]\nname = \"all-writes\"\nop = \"fs.write\"\naction = \"allow\"\n\n[[profiles.p.rules]]\nname = \"late\"\nop = \"fs.write\"\npath = \"src/**\"\naction = \"deny\"\n",
    )
    .unwrap();
    let offered = BTreeSet::from(["fs.write".to_owned()]);
    assert_eq!(
        file.rule_warnings(&offered),
        ["profile `p`: rule `late` never applies: rule `all-writes` comes first and covers it"]
    );
    let file = DaemonFile::parse(PROFILES).unwrap();
    assert!(file.rule_warnings(&offered).is_empty());
}
