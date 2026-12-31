use grusmi_abi::{Action, Dur, Mode, Operation, Policy, Rule, glob_match, normalize_path};

fn rule(name: &str, op: &str, path: Option<&str>, action: Action) -> Rule {
    Rule {
        name: name.to_owned(),
        op: op.to_owned(),
        path: path.map(str::to_owned),
        kind: None,
        resource: None,
        action,
        timeout: (action == Action::Ask).then(|| Dur::from_mins(10)),
        otherwise: None,
    }
}

fn write(path: &str) -> Operation {
    Operation::tool("fs_write", Some(path))
}

fn policy(rules: Vec<Rule>) -> Policy {
    Policy {
        profile: "default".to_owned(),
        mode: Mode::Enforce,
        default: Action::Allow,
        rules,
    }
}

#[test]
fn a_star_stays_inside_one_directory() {
    assert!(glob_match("src/*.rs", "src/main.rs"));
    assert!(!glob_match("src/*.rs", "src/bin/main.rs"));
    assert!(glob_match("*", "notes.txt"));
    assert!(!glob_match("*", "docs/notes.txt"));
}

#[test]
fn a_double_star_crosses_directories() {
    assert!(glob_match(".github/**", ".github/scripts/ci.yml"));
    assert!(glob_match(".github/**", ".github"));
    assert!(glob_match("**/*.sql", "db/migrations/001.sql"));
    assert!(glob_match("**/*.sql", "001.sql"));
    assert!(!glob_match(".github/**", "src/.github"));
}

#[test]
fn a_question_mark_is_one_character() {
    assert!(glob_match("v?.txt", "v1.txt"));
    assert!(!glob_match("v?.txt", "v10.txt"));
    assert!(!glob_match("v?.txt", "v/.txt"));
}

#[test]
fn paths_are_normalized_before_matching() {
    assert_eq!(
        normalize_path("./src/./main.rs"),
        Some("src/main.rs".to_owned())
    );
    assert_eq!(normalize_path("src//lib.rs"), Some("src/lib.rs".to_owned()));
    assert_eq!(normalize_path("."), Some(String::new()));
    assert_eq!(normalize_path("../etc/passwd"), None);
    assert_eq!(normalize_path("/etc/passwd"), None);
}

#[test]
fn parent_segments_inside_the_root_are_resolved_before_matching() {
    assert_eq!(
        normalize_path("src/../.github/scripts/ci.yml"),
        Some(".github/scripts/ci.yml".to_owned())
    );
    assert_eq!(normalize_path("a/b/../../c"), Some("c".to_owned()));
    assert_eq!(normalize_path("src/../../etc/passwd"), None);
    let policy = policy(vec![rule(
        "ci",
        "fs_write",
        Some(".github/**"),
        Action::Deny,
    )]);
    let decision = policy.decide(&Operation::tool(
        "fs_write",
        Some("src/../.github/scripts/ci.yml"),
    ));
    assert_eq!(decision.action, Action::Deny);
    assert_eq!(decision.rule.as_deref(), Some("ci"));
}

#[test]
fn the_first_matching_rule_decides() {
    let policy = policy(vec![
        rule("readme", "fs_write", Some("README.md"), Action::Allow),
        rule("all", "fs_write", None, Action::Deny),
    ]);
    let decision = policy.decide(&write("README.md"));
    assert_eq!(
        (decision.action, decision.rule.as_deref()),
        (Action::Allow, Some("readme"))
    );
    let decision = policy.decide(&write("src/main.rs"));
    assert_eq!(
        (decision.action, decision.rule.as_deref()),
        (Action::Deny, Some("all"))
    );
}

#[test]
fn without_a_match_the_default_decides() {
    let mut policy = policy(Vec::new());
    policy.default = Action::Deny;
    let decision = policy.decide(&write("a"));
    assert_eq!((decision.action, decision.rule), (Action::Deny, None));
}

#[test]
fn filters_select_kinds_and_resources() {
    let mut clone = rule("no-fork", "clone", None, Action::Deny);
    clone.kind = Some("fork".to_owned());
    let mut acquire = rule("no-db", "acquire", None, Action::Deny);
    acquire.resource = Some("db".to_owned());
    let policy = policy(vec![clone, acquire]);
    assert_eq!(
        policy.decide(&Operation::cloning("fork")).action,
        Action::Deny
    );
    assert_eq!(
        policy.decide(&Operation::cloning("thread")).action,
        Action::Allow
    );
    assert_eq!(
        policy.decide(&Operation::acquire("db")).action,
        Action::Deny
    );
    assert_eq!(
        policy.decide(&Operation::acquire("cache")).action,
        Action::Allow
    );
}

#[test]
fn ask_carries_its_timeout_and_what_happens_otherwise() {
    let mut ask = rule("migrations", "fs_write", Some("migrations/**"), Action::Ask);
    ask.otherwise = Some(Action::Allow);
    let decision = policy(vec![ask]).decide(&write("migrations/1.sql"));
    assert_eq!(decision.timeout, Some(Dur::from_mins(10)));
    assert_eq!(decision.otherwise, Action::Allow);
    let plain = rule("m", "fs_write", None, Action::Ask);
    let decision = policy(vec![plain]).decide(&write("x"));
    assert_eq!(decision.otherwise, Action::Deny);
}

#[test]
fn malformed_rules_are_rejected() {
    let cases = [
        (rule("Bad Name", "fs_write", None, Action::Deny), "name"),
        (rule("empty", "fs_write", Some(""), Action::Deny), "pattern"),
        (
            rule("up", "fs_write", Some("../x"), Action::Deny),
            "pattern",
        ),
        (rule("wrong", "clone", Some("src/**"), Action::Deny), "path"),
        (
            Rule {
                timeout: None,
                ..rule("no-timeout", "fs_write", None, Action::Ask)
            },
            "timeout",
        ),
        (
            Rule {
                timeout: Some(Dur::from_hours(25)),
                ..rule("long", "fs_write", None, Action::Ask)
            },
            "timeout",
        ),
        (
            Rule {
                otherwise: Some(Action::Ask),
                ..rule("loop", "fs_write", None, Action::Ask)
            },
            "otherwise",
        ),
        (
            Rule {
                otherwise: Some(Action::Allow),
                ..rule("stray", "fs_write", None, Action::Deny)
            },
            "otherwise",
        ),
        (rule("asks", "clone", None, Action::Ask), "ask"),
    ];
    for (rule, word) in cases {
        let error = policy(vec![rule.clone()]).validate().unwrap_err();
        assert!(error.contains(word), "{rule:?}: {error}");
    }
    let twice = policy(vec![
        rule("same", "fs_write", None, Action::Deny),
        rule("same", "fs_read", None, Action::Deny),
    ]);
    assert!(twice.validate().unwrap_err().contains("twice"));
}

#[test]
fn the_default_policy_allows_everything() {
    let policy = Policy::default();
    assert_eq!(policy.mode, Mode::Enforce);
    assert_eq!(policy.decide(&write("anything")).action, Action::Allow);
    assert!(policy.validate().is_ok());
}

#[test]
fn a_policy_reads_from_toml_like_values() {
    let rule: Rule = serde_json::from_str(
        r#"{"name":"migrations","op":"fs_write","path":"migrations/**","action":"ask","timeout":"10m","otherwise":"deny"}"#,
    )
    .unwrap();
    assert_eq!(rule.timeout, Some(Dur::from_mins(10)));
    assert!(
        serde_json::from_str::<Rule>(r#"{"name":"x","op":"fs_write","action":"maybe"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<Rule>(
            r#"{"name":"x","op":"fs_write","action":"deny","when":"now"}"#
        )
        .is_err()
    );
}
