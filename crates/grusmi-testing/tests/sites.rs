use grusmi_testing::{Finding, ProgramReport, test_program};

const DAILY: &str =
    "Program daily\n\nFetch https://metrics.example.com/daily, into data\nReturn data\n";
const ANSWERED: &str = "[[case]]\nname = \"one\"\n[[case.http]]\nurl = \"https://metrics.example.com/daily\"\nbody = \"61 orders\"\n[case.expect]\noutput = \"61 orders\"\n";

fn using(node: &str) -> String {
    DAILY.replace("/daily, into", &format!("/daily, using {node}, into"))
}

fn sites(names: &[&str]) -> String {
    let nodes = names
        .iter()
        .map(|name| format!("[nodes.{name}]\ndriver = \"http\"\n"));
    nodes.collect()
}

fn test(source: &str, nodes: &str) -> ProgramReport {
    test_program(source, Some(&format!("{nodes}{ANSWERED}")), None)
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

fn calls(op: &str) -> String {
    format!("{ANSWERED}calls = [\"{op} metrics.example.com\"]\n")
}

#[test]
fn a_site_is_reached_through_a_node_of_any_name() {
    for (source, nodes, op) in [
        (DAILY.to_owned(), sites(&[]), "http.get"),
        (DAILY.to_owned(), sites(&["metrics"]), "metrics.get"),
        (using("web"), sites(&["web"]), "web.get"),
        (using("http"), sites(&["http"]), "http.get"),
    ] {
        let text = format!("{nodes}{}", calls(op));
        let report = test_program(&source, Some(&text), None);
        assert!(!report.cases.is_empty(), "{op}");
        assert_eq!(told(&report), "", "{op}");
    }
}

#[test]
fn two_sites_need_a_name_in_the_line() {
    let report = test(DAILY, &sites(&["metrics", "web"]));
    assert!(
        told(&report).contains("metrics and web offer this action"),
        "{}",
        told(&report)
    );
    let absent = test(&using("http"), &sites(&["metrics"]));
    assert!(
        told(&absent).contains("http does not offer Fetch: it is offered by metrics"),
        "{}",
        told(&absent)
    );
    let unused = test(&using("web"), &sites(&["metrics", "web"]));
    assert!(
        told(&unused).contains("the program uses no node `metrics`"),
        "{}",
        told(&unused)
    );
}

#[test]
fn a_site_that_is_badly_declared_is_a_wrong_file() {
    let look = "[[nodes.web.ops]]\nname = \"look\"\nclass = \"observe\"\n";
    for (nodes, wanted) in [
        (
            sites(&["files"]),
            "a node of a case cannot be named `files`",
        ),
        (
            format!("{}{look}", sites(&["web"])),
            "the node `web` has the driver http, whose operations are known: remove [[nodes.web.ops]]",
        ),
        (
            sites(&["web"]).replace("http", "ftp"),
            "unknown variant `ftp`, expected `http`",
        ),
    ] {
        let report = test(DAILY, &nodes);
        assert!(report.wrong_file, "{nodes}");
        assert!(told(&report).contains(wanted), "{nodes}\n{}", told(&report));
    }
}
