mod support;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use grusmi_abi::NodeManifest;
use grusmi_abi::control::{BoxTrial, Call, CommandsReport, JobStatus, JobSummary, Launched};
use grusmi_devices::{Fetch, Fetched, HttpDriver};
use grusmi_hal::{BoxFuture, DriverError};
use grusmi_runtime::Cores;
use grusmid::{Drivers, Link, LinkRequest, start};
use serde_json::{from_value, json};
use support::{
    Mail, Reply, call, exit, files_node, finished, install_program, mail_node, operator, scripted,
    with_file,
};
use tempfile::TempDir;
use url::Url;

const HTTP_NODE: &str = "[[nodes]]\nname = \"web\"\ndriver = \"http\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n";
const CHANGES: &str =
    "orders: 61, 49% below the average of 7 days\nreturns: 9, 125% above the average of 7 days\n";

fn example(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(path)
}

fn text(path: &str) -> String {
    fs::read_to_string(example(path)).unwrap()
}

fn ran(script: &str, arguments: &[&str], input: &Path) -> (Option<i32>, String, String) {
    let output = Command::new(example(script))
        .args(arguments)
        .stdin(File::open(input).unwrap())
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn compared(data: &str) -> (Option<i32>, String, String) {
    let folder = TempDir::new().unwrap();
    let input = folder.path().join("data");
    fs::write(&input, data).unwrap();
    ran("metrics-watch/image/compare", &["--days", "7"], &input)
}

#[test]
fn compare_names_what_moved_and_ignores_the_rest() {
    assert_eq!(
        compared(&text("metrics-watch/daily.csv")),
        (Some(0), CHANGES.to_owned(), String::new())
    );
    let quiet = "nothing changed more than 25% against the average of 1 days\n";
    assert_eq!(compared("day,orders\r\n1,100\r\n\r\n2,110\r\n").1, quiet);
}

#[test]
fn compare_refuses_what_is_not_a_table() {
    for data in ["", "<html>", "day,orders\n1,2\n", "day,orders\n1,2\n2\n"] {
        let (code, output, errors) = compared(data);
        assert_eq!((code, output.as_str()), (Some(1), ""), "{data}");
        assert_eq!(errors, "the data needs a header and at least two days\n");
    }
}

fn configured(name: &str, image: &str) -> String {
    text(&format!("{name}/commands.toml")).replace("sha256:<image>", image)
}

fn built(name: &str) -> String {
    let output = Command::new("podman")
        .args(["build", "--quiet", "--pull=never"])
        .arg(example(&format!("{name}/image")))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    format!(
        "sha256:{}",
        String::from_utf8(output.stdout).unwrap().trim()
    )
}

struct Shop;

impl Fetch for Shop {
    fn fetch<'a>(&'a self, url: Url, _: usize) -> BoxFuture<'a, Result<Fetched, DriverError>> {
        assert_eq!(url.as_str(), "https://metrics.example.com/daily");
        Box::pin(async {
            Ok(Fetched {
                status: 200,
                body: text("metrics-watch/daily.csv").into_bytes(),
            })
        })
    }
}

struct WithShop(Cores, Arc<Mail>);

impl Drivers for WithShop {
    fn link(&mut self, request: LinkRequest<'_>) -> Result<Link, String> {
        let node: &NodeManifest = request.node;
        if node.driver == "mail" {
            return Ok(Link::Device(self.1.clone()));
        }
        if node.driver != "http" {
            return self.0.link(request);
        }
        let http = HttpDriver::with_fetch(["metrics.example.com"], Arc::new(Shop))?;
        Ok(Link::Device(Arc::new(http)))
    }
}

async fn end_of(
    name: &str,
    image: &str,
    inputs: &[(&str, &str)],
    replies: Vec<(&str, Vec<Reply>)>,
) -> (JobSummary, usize) {
    let file = format!(
        "{}\n{HTTP_NODE}{}",
        configured(name, image),
        mail_node("public", &[])
    );
    end_with(
        name,
        &file,
        &text(&format!("{name}/{name}.grus")),
        inputs,
        replies,
    )
    .await
}

async fn end_with(
    name: &str,
    file: &str,
    program: &str,
    inputs: &[(&str, &str)],
    replies: Vec<(&str, Vec<Reply>)>,
) -> (JobSummary, usize) {
    let state = TempDir::new().unwrap();
    let mail = Arc::new(Mail::default());
    let (cores, _) = scripted(replies);
    let daemon = start(with_file(&state, file), WithShop(cores, mail.clone()))
        .await
        .unwrap();
    assert_eq!(daemon.warnings, Vec::<String>::new());
    let report = daemon.handle.call(Call::Commands).await.unwrap();
    let report: CommandsReport = from_value(report).unwrap();
    assert_eq!(report.boxes, Some(BoxTrial::Works));
    install_program(&daemon.handle, program).await;
    let call = Call::RunProgram {
        name: name.to_owned(),
        digest: None,
        arguments: inputs
            .iter()
            .map(|(input, value)| ((*input).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<String, String>>(),
        confidential: Vec::new(),
        request_id: None,
    };
    let launched = daemon.handle.registry(operator(), call).await.unwrap();
    let job = from_value::<Launched>(launched).unwrap().job;
    let summary = finished(daemon.handle.attach(job).await.unwrap()).await;
    (summary, mail.sent().len())
}

#[tokio::test]
#[ignore = "builds an image and starts containers with podman"]
async fn the_store_is_watched_in_a_real_box() {
    let image = built("metrics-watch");
    let explained = vec![(
        "orders: 61, 49% below the average of 7 days",
        vec![exit(0, "Orders fell by half.")],
    )];
    let (ended, _) = end_of("metrics-watch", &image, &[], explained).await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    assert_eq!(ended.output.as_deref(), Some("Orders fell by half."));
}

#[tokio::test]
#[ignore = "builds an image and starts containers with podman"]
async fn the_forecast_of_a_real_box_decides_whether_to_warn() {
    let image = built("rain-alert");
    let (dry, unsent) = end_of("rain-alert", &image, &[("city", "lima")], Vec::new()).await;
    assert_eq!(dry.value, Some(json!({ "rain": 5, "wind": 11 })), "{dry:?}");
    assert_eq!(unsent, 0);
    let warned = vec![(
        "Write a short warning",
        vec![exit(0, "Heavy rain: move the work indoors.")],
    )];
    let (wet, sent) = end_of("rain-alert", &image, &[("city", "caracas")], warned).await;
    assert_eq!(wet.status, JobStatus::Done, "{wet:?}");
    assert_eq!(wet.value, Some(json!({ "rain": 80, "wind": 24.5 })));
    assert_eq!(sent, 1);
}

const ISSUE: &str = "the average of a single number is wrong";
const FIX: &str = "sed -i 's|/ 7|/ NR|' average";

struct Project {
    dir: TempDir,
}

impl Project {
    fn new() -> Project {
        let dir = TempDir::new().unwrap();
        let copied = Command::new("cp")
            .arg("-a")
            .args([&example("fixer/files/src"), dir.path()])
            .status()
            .unwrap();
        assert!(copied.success());
        Project { dir }
    }

    fn source(&self) -> PathBuf {
        self.dir.path().join("src")
    }

    fn in_it(&self, program: &str, arguments: &[&str]) -> (bool, String) {
        let output = Command::new(program)
            .args(arguments)
            .current_dir(self.source())
            .env("GIT_CEILING_DIRECTORIES", self.dir.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8(output.stdout).unwrap();
        (output.status.success(), said)
    }

    fn passes(&self) -> (bool, String) {
        self.in_it("sh", &["tests/run"])
    }

    fn is_untouched(&self) {
        let original = example("fixer/files/src");
        for path in ["average", "tests/run"] {
            assert_eq!(
                fs::read(self.source().join(path)).unwrap(),
                fs::read(original.join(path)).unwrap(),
                "{path}"
            );
        }
    }
}

#[test]
fn the_project_of_the_fixer_has_one_mistake() {
    let project = Project::new();
    let (passed, said) = project.passes();
    assert!(!passed);
    assert_eq!(
        said,
        "average of 10: expected 10.0, got 1.4\naverage of 2 3: expected 2.5, got 0.7\n"
    );
    assert!(project.in_it("sh", &["-c", FIX]).0);
    assert_eq!(
        project.passes(),
        (true, "every average is right\n".to_owned())
    );
}

fn alpine() -> String {
    let image = "docker.io/library/alpine:3.20";
    let output = Command::new("podman")
        .args(["image", "inspect", "--format={{.Id}}", image])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let id = String::from_utf8(output.stdout).unwrap();
    format!("sha256:{}", id.trim())
}

async fn fixed(project: &Project, program: &str, replies: Vec<Reply>) -> JobSummary {
    let image = alpine();
    let shell = format!("[commands.shell]\nimage = \"{image}\"\non = \"copy\"\nfree = true\n");
    let file = format!(
        "{}\n{shell}\n{}",
        configured("fixer", &image),
        files_node(project.dir.path())
    );
    let (ended, _) = end_with(
        "fixer",
        &file,
        program,
        &[("issue", ISSUE)],
        vec![(ISSUE, replies)],
    )
    .await;
    assert_eq!(ended.status, JobStatus::Done, "{ended:?}");
    project.is_untouched();
    ended
}

fn asked_to_shell(step: usize, command: &str) -> Reply {
    call(step, "run.shell", json!({ "command": command }))
}

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn a_copy_is_fixed_and_checked_in_real_boxes() {
    let project = Project::new();
    let program = text("fixer/fixer.grus").replace("tests to run", "tests to run, shell to run");
    let replies = vec![
        call(0, "run.tests", json!({})),
        asked_to_shell(1, FIX),
        call(2, "run.tests", json!({})),
        exit(3, "It divided by 7."),
    ];
    let ended = fixed(&project, &program, replies).await;
    let patch = ended.output.unwrap();
    let file = project.dir.path().join("patch");
    fs::write(&file, &patch).unwrap();
    let (applied, _) = project.in_it("git", &["apply", file.to_str().unwrap()]);
    assert!(applied, "{patch}");
    assert!(project.passes().0, "{patch}");
}

#[tokio::test]
#[ignore = "starts containers with podman"]
async fn tests_changed_in_the_copy_never_pass_in_a_real_box() {
    let project = Project::new();
    let easy = json!({ "path": "work/tests/run", "content": "exit 0\n" });
    let replies = vec![
        call(0, "copy.write", easy),
        call(1, "run.tests", json!({})),
        exit(2, "I changed the tests."),
    ];
    let ended = fixed(&project, &text("fixer/fixer.grus"), replies).await;
    assert_eq!(ended.output.as_deref(), Some("I changed the tests."));
}
