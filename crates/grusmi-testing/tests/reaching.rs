use grusmi_testing::{Finding, ProgramReport, test_program};

fn node(name: &str, settings: &str) -> String {
    format!(
        "[nodes.{name}]\nconfidential = false\n{settings}\n[[nodes.{name}.ops]]\nname = \"search\"\nclass = \"observe\"\nexports = true\ndestinations = [\"site\"]\nphrases = [\"Look up {{question}} in {{site}}\"]\n\n"
    )
}

fn site(name: &str, place: &str) -> String {
    node(name, &format!("settings = {{ site = \"{place}\" }}"))
}

fn case(op: &str) -> String {
    format!(
        "[[case]]\nname = \"one\"\n[[case.answer]]\nop = \"{op}\"\ntext = \"found\"\n[case.expect]\noutput = \"found\"\ncalls = [\"{op}\"]\n"
    )
}

fn looks(place: &str) -> String {
    format!("Program p\n\nLook up \"timers\" in {place}, into pages\nReturn pages\n")
}

fn told(report: &ProgramReport) -> String {
    let findings = report.cases.iter().flat_map(|case| &case.findings);
    findings
        .map(|finding| match finding {
            Finding::Problem(problem) => problem.message.clone(),
            Finding::Mismatch(mismatch) => format!("{mismatch:?}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn test(source: &str, file: &str) -> String {
    let report = test_program(source, Some(file), None);
    assert!(!report.cases.is_empty());
    told(&report)
}

#[test]
fn a_simulated_node_is_found_by_its_place_as_in_the_daemon() {
    let both = site("docs", "learn.microsoft.com") + &site("manuals", "manuals.example");
    let told = test(
        &looks("learn.microsoft.com"),
        &(both.clone() + &case("docs.search")),
    );
    assert_eq!(told, "the program uses no node `manuals`");
    let source = "Program p\n\nLook up \"timers\" in learn.microsoft.com, into pages\nLook up \"timers\" in manuals.example, into more\nTell the operator {pages}\nReturn more\n";
    let answers = "[[case]]\nname = \"one\"\n[[case.answer]]\nop = \"docs.search\"\ntext = \"a\"\n[[case.answer]]\nop = \"manuals.search\"\ntext = \"b\"\n[case.expect]\noutput = \"b\"\ntold = [\"a\"]\n";
    assert_eq!(test(source, &(both.clone() + answers)), "");
    assert!(
        test(&looks("other.example"), &(both + &case("docs.search")))
            .starts_with("none of these nodes goes to other.example: docs goes to learn.microsoft.com; manuals goes to manuals.example."),
    );
}

#[test]
fn a_simulated_node_that_does_not_say_where_it_goes_is_as_before() {
    let silent = node("docs", "");
    assert_eq!(
        test(
            &looks("anywhere.example"),
            &(silent.clone() + &case("docs.search"))
        ),
        ""
    );
    let both = silent + &node("manuals", "");
    assert_eq!(
        test(
            &looks("learn.microsoft.com"),
            &(both + &case("docs.search"))
        ),
        "docs and manuals offer this action: choose one with , using docs or , using manuals"
    );
}

#[test]
fn an_agent_only_goes_where_its_simulated_node_goes() {
    let source = |to: &str| {
        format!(
            "Program p\n\nAgent using desk to send to {to}, up to 3 actions and 1 message, into notes:\n  Tell them.\nReturn notes\n"
        )
    };
    let file = "[nodes.desk]\nconfidential = false\nsettings = { to = \"team@example.com\" }\n[[nodes.desk.ops]]\nname = \"send\"\nclass = \"emit\"\nmode = \"send\"\nexports = true\ndestinations = [\"to\"]\nphrases = [\"Send {text} to {to}\"]\n\n[[case]]\nname = \"one\"\n[[case.reply]]\nstep = \"Tell\"\nresult = \"told\"\n";
    assert_eq!(test(&source("team@example.com"), file), "");
    assert_eq!(
        test(&source("eva@example.com"), file),
        "the node `desk` does not admit eva@example.com for `desk.send`: its operator can add it to the setting `to`"
    );
}

#[test]
fn a_simulated_site_only_answers_for_its_hosts() {
    let sites = "[nodes.metrics]\ndriver = \"http\"\nconfidential = false\nsettings = { hosts = \"metrics.example.com\" }\n[nodes.web]\ndriver = \"http\"\nconfidential = false\nsettings = { hosts = \"www.example.com\" }\n\n";
    let answers = "[[case]]\nname = \"one\"\n[[case.http]]\nurl = \"https://metrics.example.com/a\"\nbody = \"1\"\n[[case.http]]\nurl = \"https://www.example.com/b\"\nbody = \"2\"\n[case.expect]\ncalls = [\"metrics.get metrics.example.com\", \"web.get www.example.com\"]\ntold = [\"1\"]\n";
    let source = "Program p\n\nFetch https://metrics.example.com/a, into one\nFetch https://www.example.com/b, into two\nTell the operator {one}\nReturn two\n";
    assert_eq!(test(source, &format!("{sites}{answers}")), "");
    let elsewhere = source.replace("www.example.com/b", "other.example/b");
    assert!(
        test(&elsewhere, &format!("{sites}{answers}"))
            .starts_with("none of these nodes goes to other.example:"),
    );
}

#[test]
fn a_setting_that_says_no_place_is_a_wrong_file() {
    for (settings, problem) in [
        (
            "settings = { url = \"https://a.example\" }",
            "the node `docs` of a case has the setting `url`, and only `site` says where it goes",
        ),
        (
            "settings = { site = 3 }",
            "line 3 of the case file: invalid type: integer `3`, expected a string",
        ),
    ] {
        let file = node("docs", settings) + &case("docs.search");
        let report = test_program(&looks("a.example"), Some(&file), None);
        assert!(report.wrong_file, "{settings}");
        assert_eq!(told(&report), problem);
    }
    let files = "[nodes.fs]\nsettings = { root = \"/a\" }\n\n[[case]]\nname = \"one\"\n";
    let report = test_program(&looks("a.example"), Some(files), None);
    assert_eq!(
        told(&report),
        "the node `fs` of a case has the setting `root`, and this node goes nowhere that a setting can say"
    );
    let web = "[nodes.web]\ndriver = \"http\"\nsettings = { hosts = \"a b\" }\n\n[[case]]\nname = \"one\"\n";
    let report = test_program(
        "Program p\n\nFetch https://a.example/, into x\nReturn x\n",
        Some(web),
        None,
    );
    assert!(
        told(&report).contains("allowed host \"a b\""),
        "{}",
        told(&report)
    );
}
