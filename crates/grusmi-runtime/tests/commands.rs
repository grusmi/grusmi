use std::num::NonZeroUsize;
use std::sync::Arc;

use grusmi_abi::command::{CommandOn, CommandResult};
use grusmi_abi::{Confidentiality, DriverClass, NodeManifest};
use grusmi_devices::{Answer, BoxRoom};
use grusmi_hal::DeviceCall;
use grusmi_runtime::{DaemonFile, External, WalConfig, build_devices, node_commands, node_ops};
use grusmi_sandbox::Boxes;
use serde_json::json;

const DIGITS: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn compare(rest: &str) -> String {
    format!("[commands.compare]\nimage = \"sha256:{DIGITS}\"\nrun = [\"compare\"]\n{rest}")
}

fn parsed(text: &str) -> DaemonFile {
    DaemonFile::parse(text).unwrap_or_else(|error| panic!("{text}\n{error}"))
}

fn refused(text: &str) -> String {
    DaemonFile::parse(text).unwrap_err()
}

fn run_node(text: &str) -> NodeManifest {
    let mut nodes = parsed(text).nodes;
    assert_eq!(nodes.len(), 1);
    nodes.remove(0)
}

#[test]
fn a_command_needs_only_its_image_and_what_it_runs() {
    let commands = node_commands(&run_node(&compare(""))).unwrap();
    let command = &commands["compare"];
    assert_eq!(command.phrase, "Run compare on {data}");
    assert_eq!(command.result, CommandResult::Output);
    assert!(command.confidential);
    assert_eq!((command.memory_mb.get(), command.seconds.get()), (256, 60));
    for (field, expected) in [
        ("image", "missing field `image`"),
        ("run", "command `compare`: run needs the program to run"),
    ] {
        let text: String = compare("")
            .lines()
            .filter(|line| !line.starts_with(field))
            .map(|line| format!("{line}\n"))
            .collect();
        let error = refused(&text);
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn a_command_takes_what_its_operator_writes() {
    let text = compare(
        "phrase = \"Run compare for {city}\"\nresult = \"check\"\nconfidential = false\nmemory_mb = 64\nseconds = 5\n",
    );
    let commands = node_commands(&run_node(&text)).unwrap();
    let command = &commands["compare"];
    assert_eq!(command.phrase, "Run compare for {city}");
    assert_eq!(command.result, CommandResult::Check);
    assert!(!command.confidential);
    assert_eq!((command.memory_mb.get(), command.seconds.get()), (64, 5));
}

#[test]
fn the_boxes_have_their_own_limits() {
    let default = parsed("").boxes;
    assert_eq!(
        (default.podman.as_str(), default.at_once.get()),
        ("podman", 2)
    );
    let written = parsed("[boxes]\npodman = \"/opt/podman\"\nat_once = 5\n").boxes;
    assert_eq!(
        (written.podman.as_str(), written.at_once.get()),
        ("/opt/podman", 5)
    );
    assert!(refused("[boxes]\nat_once = 0\n").contains("nonzero"));
    assert_eq!(
        refused("[boxes]\npodman = \"\"\n"),
        "[boxes] podman cannot be empty"
    );
    assert!(refused("[boxes]\nnetwork = true\n").contains("unknown field `network`"));
}

#[test]
fn asking_for_network_says_that_no_box_has_one() {
    for value in ["true", "false", "[\"example.com\"]"] {
        assert_eq!(
            refused(&compare(&format!("network = {value}\n"))),
            "command `compare`: network does not exist yet, a box always runs without it"
        );
    }
}

#[test]
fn a_wrong_command_stops_the_configuration() {
    assert_eq!(
        refused("[commands.compare]\nimage = \"latest\"\nrun = [\"compare\"]\n"),
        "command `compare`: image must be the id of a local image, as in sha256:<64 hexadecimal digits>, not `latest`"
    );
    assert_eq!(
        refused(&compare("phrase = \"Compare {data}\"\n")),
        "command `compare`: the phrase `Compare {data}` must start with `Run compare`"
    );
    assert!(refused(&compare("memory_mb = 0\n")).contains("nonzero"));
    assert!(refused(&compare("seconds = 0\n")).contains("nonzero"));
    assert!(refused(&compare("result = \"json\"\n")).contains("unknown variant `json`"));
    assert!(refused(&compare("env = \"A=1\"\n")).contains("unknown field `env`"));
}

#[test]
fn the_node_of_the_commands_appears_with_them() {
    assert!(parsed("").nodes.is_empty());
    let node = run_node(&compare(""));
    assert_eq!((node.name.as_str(), node.driver.as_str()), ("run", "run"));
    assert_eq!(node.class, DriverClass::Device);
    assert_eq!(node.max_confidentiality, Confidentiality::Confidential);
    assert_eq!(node_ops(&node), ["run.compare"]);
}

#[test]
fn nobody_else_takes_the_name_of_that_node() {
    let file_node = "[[nodes]]\nname = \"run\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"public\"\n[nodes.settings]\nroot = \"x\"\n";
    let taken = "node `run`: that name belongs to the commands of the operator, written in [commands.<name>]";
    assert_eq!(refused(file_node), taken);
    assert_eq!(refused(&file_node.replace("\"files\"", "\"run\"")), taken);
    assert_eq!(
        refused(
            &file_node
                .replace("\"files\"", "\"run\"")
                .replace("name = \"run\"", "name = \"other\"")
        ),
        "node `other`: the driver `run` belongs to the commands of the operator, written in [commands.<name>]"
    );
}

#[test]
fn any_change_of_a_box_changes_the_node() {
    let digest = |text: &str| run_node(text).digest();
    let before = digest(&compare(""));
    assert_eq!(digest(&compare("seconds = 60\n")), before);
    for text in [
        compare("").replace("sha256:0", "sha256:1"),
        compare("").replace("[\"compare\"]", "[\"compare\", \"-v\"]"),
        compare("memory_mb = 64\n"),
        compare("seconds = 61\n"),
        compare("confidential = false\n"),
        compare("result = \"check\"\n"),
    ] {
        assert_ne!(digest(&text), before, "{text}");
    }
    assert_eq!(
        digest(&format!("[boxes]\nat_once = 9\n{}", compare(""))),
        before
    );
}

#[test]
fn the_log_remembers_the_commands() {
    let file = parsed(&compare("seconds = 9\n"));
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    let back = WalConfig::from_toml(&config.to_toml().unwrap()).unwrap();
    assert_eq!(back.nodes, file.nodes);
    assert_eq!(back.driver_digests.len(), 1);
}

#[tokio::test]
async fn a_table_runs_the_commands_in_the_boxes_of_its_daemon() {
    let nodes = parsed(&compare("")).nodes;
    let answer = async |external: &External| {
        let call = DeviceCall {
            op: "run.compare".to_owned(),
            arguments: json!({ "data": "x" }),
            idempotency_key: None,
            confidentiality: Confidentiality::Confidential,
            scope: Vec::new(),
            resolved: None,
        };
        build_devices(&nodes, external).unwrap().answer(&call).await
    };
    let failed = |reason: &str| Answer::Failed(format!("`compare` could not run: {reason}"));
    assert_eq!(
        answer(&External::default()).await,
        failed("this kernel has no boxes")
    );
    let boxes = Boxes::new("/nonexistent/podman", "test");
    let room = BoxRoom::new(boxes, NonZeroUsize::MIN);
    let external = External {
        boxes: Some(Arc::new(room)),
        ..External::default()
    };
    assert_eq!(
        answer(&external).await,
        failed("`/nonexistent/podman` not found")
    );
}

#[test]
fn the_operator_can_limit_the_copies() {
    let limits = |text: &str| {
        let limits = parsed(text).copies.limits();
        (limits.max_bytes, limits.max_files)
    };
    assert_eq!(limits(""), (1 << 30, 100_000));
    assert_eq!(limits("[copies]\nmax_files = 5\n"), (1 << 30, 5));
    assert_eq!(limits("[copies]\nmax_bytes = 10\n"), (10, 100_000));
    for wrong in ["max_files = 0", "max_bytes = 0", "max_size = 1"] {
        refused(&format!("[copies]\n{wrong}\n"));
    }
}

fn shell(rest: &str) -> String {
    format!("[commands.shell]\nimage = \"sha256:{DIGITS}\"\non = \"copy\"\nfree = true\n{rest}")
}

#[test]
fn a_command_can_work_on_a_copy_and_protect_a_part() {
    let text = compare("on = \"copy\"\nprotected = [\"tests/\"]\nresult = \"check\"\n");
    let commands = node_commands(&run_node(&text)).unwrap();
    let command = &commands["compare"];
    assert_eq!(command.phrase, "Run compare on {copy}");
    assert_eq!(command.on, CommandOn::Copy);
    assert_eq!(command.protected, ["tests/"]);
    assert!(!command.free);
}

#[test]
fn a_free_command_needs_no_words_and_answers_as_a_check() {
    let commands = node_commands(&run_node(&shell(""))).unwrap();
    let command = &commands["shell"];
    assert!(command.free && command.run.is_empty() && command.phrase.is_empty());
    assert_eq!(command.result, CommandResult::Check);
    let commands = node_commands(&run_node(&shell("result = \"output\"\n"))).unwrap();
    assert_eq!(commands["shell"].result, CommandResult::Output);
}

#[test]
fn a_wrong_command_on_a_copy_stops_the_configuration() {
    for (text, expected) in [
        (
            compare("protected = [\"tests/\"]\n"),
            "protected needs a copy to protect",
        ),
        (compare("free = true\n"), "free needs a copy to work on"),
        (shell("run = [\"sh\"]\n"), "a free command has no run"),
        (
            compare("on = \"copy\"\nprotected = [\"../x\"]\n"),
            "`../x` is not a path to protect",
        ),
        (compare("on = \"folder\"\n"), "unknown variant `folder`"),
    ] {
        let error = refused(&text);
        assert!(error.contains(expected), "{error}");
    }
}
