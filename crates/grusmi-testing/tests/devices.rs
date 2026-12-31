mod support;

use std::path::{Path, PathBuf};

use grusmi_abi::Confidentiality;
use grusmi_abi::exe::Scope;
use grusmi_devices::Answer;
use grusmi_hal::DeviceCall;
use grusmi_testing::Bench;
use serde_json::{Value, json};
use support::{cases, program};

const FILES: &str = "Program files
Can fs.read in inbox/, fs.write in notes/, docs.write

Do it, into done
Return done
";

const WEB: &str = "Program web
Can http.get on api.example.com

Do it, into done
Return done
";

const ANY_WEB: &str = "Program web
Can http.get

Do it, into done
Return done
";

fn bench(source: &str, text: &str) -> Bench {
    let file = cases(text);
    Bench::new(&program(source), &file.nodes, &file.cases[0]).expect("the devices are ready")
}

fn case(rest: &str) -> String {
    format!("[[case]]\nname = \"one\"\n{rest}\n")
}

fn ask(bench: &Bench, op: &str, arguments: Value, scope: &[&str]) -> Answer {
    let call = DeviceCall {
        op: op.to_owned(),
        arguments,
        idempotency_key: None,
        confidentiality: Confidentiality::Public,
        scope: scope
            .iter()
            .map(|scope| scope.parse::<Scope>().unwrap())
            .collect(),
        resolved: None,
    };
    pollster::block_on(bench.table.answer(&call))
}

fn text(answer: Answer) -> String {
    match answer {
        Answer::Text(text) => text,
        other => panic!("{other:?}"),
    }
}

fn failure(answer: Answer) -> String {
    match answer {
        Answer::Failed(reason) => reason,
        other => panic!("{other:?}"),
    }
}

fn ceiling(bench: &Bench, op: &str) -> Confidentiality {
    bench
        .table
        .tool_infos()
        .into_iter()
        .find(|tool| tool.name == op)
        .expect("the operation exists")
        .ceiling
}

fn roots(bench: &Bench) -> Vec<PathBuf> {
    ["fs", "docs"]
        .iter()
        .map(|prefix| bench.root(prefix).expect("the node has a folder"))
        .collect()
}

#[test]
fn a_file_of_the_case_is_read_through_the_real_driver() {
    let bench = bench(FILES, &case("[case.files.fs]\n\"inbox/a.txt\" = \"hello\""));
    let read = ask(
        &bench,
        "fs.read",
        json!({ "path": "inbox/a.txt" }),
        &["in inbox/"],
    );
    assert_eq!(text(read), "hello");
}

#[test]
fn a_write_out_of_scope_is_out_of_scope() {
    let bench = bench(FILES, &case(""));
    let written = ask(
        &bench,
        "fs.write",
        json!({ "path": "a.txt", "content": "x" }),
        &["in notes/"],
    );
    assert_eq!(
        written,
        Answer::OutOfScope {
            op: "fs.write".to_owned(),
            target: "a.txt".to_owned()
        }
    );
    assert_eq!(bench.file("fs", "a.txt"), None);
}

#[test]
fn a_second_file_node_has_its_own_folder() {
    let bench = bench(FILES, &case(""));
    let arguments = json!({ "path": "deep/a.txt", "content": "x" });
    text(ask(&bench, "docs.write", arguments, &[]));
    assert_eq!(bench.file("docs", "deep/a.txt").as_deref(), Some("x"));
    assert_eq!(bench.file("fs", "deep/a.txt"), None);
    let roots = roots(&bench);
    assert_ne!(roots[0], roots[1]);
}

#[test]
fn a_public_node_refuses_confidential_data() {
    let bench = bench(
        FILES,
        &format!("[nodes.docs]\nconfidential = false\n{}", case("")),
    );
    assert_eq!(ceiling(&bench, "docs.write"), Confidentiality::Public);
    assert_eq!(ceiling(&bench, "fs.write"), Confidentiality::Confidential);
    assert_eq!(ceiling(&bench, "http.get"), Confidentiality::Public);
}

#[test]
fn a_url_of_the_case_answers() {
    let bench = bench(
        WEB,
        &case(
            "[[case.http]]\nurl = \"https://API.example.com\"\nbody = \"hi\"\n[[case.http]]\nurl = \"https://api.example.com:8443/x\"\nstatus = 503",
        ),
    );
    let get = |url: &str| {
        ask(
            &bench,
            "http.get",
            json!({ "url": url }),
            &["on api.example.com"],
        )
    };
    assert_eq!(text(get("https://api.example.com/")), "hi");
    let broken = failure(get("https://api.example.com:8443/x"));
    assert!(broken.contains("the server answered 503"), "{broken}");
}

#[test]
fn a_url_without_an_answer_fails_like_a_dead_host() {
    let bench = bench(WEB, &case(""));
    let answer = failure(ask(
        &bench,
        "http.get",
        json!({ "url": "https://api.example.com/?q=hunter2" }),
        &["on api.example.com"],
    ));
    assert!(answer.starts_with("request failed"), "{answer}");
    assert!(!answer.contains("hunter2"), "{answer}");
}

#[test]
fn a_host_out_of_scope_never_reaches_the_fetch() {
    let answer = case("[[case.http]]\nurl = \"https://other.example.com/\"\nbody = \"hi\"");
    let refused = |bench: &Bench, url: &str, scope: &[&str]| {
        matches!(
            ask(bench, "http.get", json!({ "url": url }), scope),
            Answer::OutOfScope { .. }
        )
    };
    let scoped = bench(WEB, &answer);
    assert!(refused(
        &scoped,
        "https://other.example.com/",
        &["on api.example.com"]
    ));
    let open = bench(ANY_WEB, &answer);
    assert!(!refused(&open, "https://other.example.com/", &[]));
    assert!(refused(&open, "https://example.org/", &[]));
}

#[test]
fn a_file_is_read_without_following_a_link() {
    let bench = bench(FILES, &case(""));
    let root = bench.root("fs").unwrap();
    std::fs::create_dir(root.join("real")).unwrap();
    std::fs::write(root.join("real/a.txt"), "x").unwrap();
    std::os::unix::fs::symlink("real", root.join("linked")).unwrap();
    std::os::unix::fs::symlink("real/a.txt", root.join("a.txt")).unwrap();
    assert_eq!(bench.file("fs", "real/a.txt").as_deref(), Some("x"));
    assert_eq!(bench.file("fs", "linked/a.txt"), None);
    assert_eq!(bench.file("fs", "a.txt"), None);
    assert_eq!(bench.file("fs", "real/../real/a.txt"), None);
}

#[test]
fn a_file_of_the_case_never_leaves_its_folder() {
    let file = cases(&case("[case.files.fs]\n\"../a.txt\" = \"x\""));
    assert!(Bench::new(&program(FILES), &file.nodes, &file.cases[0]).is_err());
}

#[test]
fn the_folder_is_gone_after_the_case() {
    let bench = bench(FILES, &case("[case.files.fs]\n\"a.txt\" = \"x\""));
    let roots = roots(&bench);
    assert!(roots.iter().all(|root| root.is_dir()));
    drop(bench);
    assert!(!roots.iter().any(|root: &PathBuf| Path::exists(root)));
}
