use std::collections::BTreeMap;

use grusmi_abi::Confidentiality;
use grusmi_abi::NodeManifest;
use grusmi_abi::bridge::{NODE_OPS_FLAG, NodeOp};
use grusmi_abi::device::{DriverClass, Manifest, OpClass};
use grusmi_abi::server_box::{Folder, ServerBox};

const STOCK: &str = r#"
name = "stock"
driver = "mcp"
class = "device"
max_confidentiality = "confidential"
commit = ["stock.remove"]

[settings]
shop = "bakery"

[box]
image = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
run = ["stock-mcp", "/data"]

[[box.folders]]
path = "/home/ana/bakery"
at = "/data"

[[ops]]
name = "count"
tool = "count"
class = "observe"
mode = "count"
phrase = "Count the stock of {product}"
arguments = { product = "{product}" }
fingerprint = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

[[ops]]
name = "reserve"
tool = "reserve"
class = "change"
mode = "reserve"
phrase = "Reserve {amount} of {product}"
arguments = { product = "{product}", amount = "{amount}" }
fingerprint = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

[[ops]]
name = "remove"
tool = "remove"
class = "commit"
phrase = "Remove {product} from {shop}"
to = "shop"
arguments = { product = "{product}" }
fingerprint = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
"#;

fn stock() -> NodeManifest {
    toml::from_str(STOCK).unwrap()
}

fn with_op(name: &str, change: impl FnOnce(&mut NodeOp)) -> Result<(), String> {
    let mut node = stock();
    let op = node.ops.iter_mut().find(|op| op.name == name).unwrap();
    change(op);
    node.check_ops()
}

fn with_box(change: impl FnOnce(&mut ServerBox)) -> Result<(), String> {
    let mut server_box = stock().server_box.unwrap();
    change(&mut server_box);
    server_box.check()
}

fn folder(path: &str, at: &str) -> Folder {
    Folder {
        path: path.to_owned(),
        at: at.to_owned(),
        change: false,
    }
}

#[test]
fn a_server_in_a_box_sends_nothing_out() {
    let node = stock();
    node.check_ops().unwrap();
    node.server_box.as_ref().unwrap().check().unwrap();
    let driver = Manifest {
        driver: "mcp".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: vec![NODE_OPS_FLAG.to_owned()],
        ops: Vec::new(),
    };
    let serving = driver.serving(&node).unwrap();
    for (op, class, destinations) in [
        (0, OpClass::Observe, vec![]),
        (1, OpClass::Change, vec![]),
        (2, OpClass::Commit, vec!["shop".to_owned()]),
    ] {
        let spec = &serving.ops[op];
        assert_eq!((spec.class, spec.exports), (class, false));
        assert_eq!(spec.destinations, destinations);
        assert_eq!(spec.effects, class != OpClass::Observe);
        assert_eq!(spec.confidentiality, Confidentiality::Confidential);
    }
}

#[test]
fn a_class_belongs_to_the_place_of_the_server() {
    let told = with_op("reserve", |op| op.class = OpClass::Emit).unwrap_err();
    assert!(told.contains("no way to send anything out"), "{told}");
    with_op("reserve", |op| op.class = OpClass::Execute).unwrap();
    let told = with_op("count", |op| op.to = "product".to_owned()).unwrap_err();
    assert!(told.contains("remove that line"), "{told}");
    let told = with_op("remove", |op| op.to = String::new()).unwrap_err();
    assert!(told.contains("needs `to`"), "{told}");

    let mut remote = stock();
    remote.server_box = None;
    let told = remote.check_ops().unwrap_err();
    assert!(
        told.contains("needs `to`") && told.contains("who receives its data"),
        "{told}"
    );
    remote.ops.retain(|op| op.name == "reserve");
    let told = remote.check_ops().unwrap_err();
    assert!(told.contains("outside this machine"), "{told}");
}

#[test]
fn a_box_is_written_whole() {
    for (path, at, expected) in [
        ("bakery", "/data", "it must be whole"),
        ("~/bakery", "/data", "it must be whole"),
        ("/home/ana/../eva", "/data", "it must be whole"),
        ("/home/ana/bakery/", "/data", "it must be whole"),
        ("/home/ana:z", "/data", "it must be whole"),
        ("/", "/data", "it must be whole"),
        ("/home/ana/bakery", "data", "it must be whole"),
        ("/run/user/1000", "/data", "belongs to the machine"),
        ("/proc/self", "/data", "belongs to the machine"),
        ("/tmp", "/data", "belongs to the machine"),
        ("/var", "/data", "belongs to the machine"),
        ("/home/ana/bakery", "/proc/x", "belongs to the box"),
        ("/home/ana/bakery", "/tmp", "belongs to the box"),
    ] {
        let told = with_box(|server| server.folders = vec![folder(path, at)]).unwrap_err();
        assert!(told.contains(expected), "{path} {at}: {told}");
    }
    with_box(|server| server.folders = vec![folder("/tmp/x", "/data")]).unwrap();
    let both = vec![folder("/home/a", "/data"), folder("/home/b", "/data/in")];
    let told = with_box(|server| server.folders = both).unwrap_err();
    assert!(told.contains("at the same place"), "{told}");
    let told = with_box(|server| server.image = "alpine:3.20".to_owned()).unwrap_err();
    assert!(told.contains("the id of a local image"), "{told}");
    assert!(with_box(|server| server.run.clear()).is_err());
    assert!(with_box(|server| server.run.push("\0".to_owned())).is_err());
}

#[test]
fn a_node_without_a_box_keeps_its_digest() {
    let mut node = stock();
    node.server_box = None;
    let written = serde_json::to_value(&node).unwrap();
    assert!(written.get("box").is_none() && written.get("server_box").is_none());
    assert_ne!(node.digest(), stock().digest());
    let read: NodeManifest =
        serde_json::from_value(serde_json::to_value(stock()).unwrap()).unwrap();
    assert_eq!(read, stock());
}

#[test]
fn what_runs_in_the_box_is_part_of_what_a_program_approves() {
    let before = stock().identity(&[]);
    assert!(
        before
            .to_string()
            .contains("a box of aaaaaaaaaaaa runs stock-mcp /data and reads /home/ana/bakery"),
        "{before}"
    );
    let mut other = stock();
    let server = other.server_box.as_mut().unwrap();
    server.folders[0].change = true;
    server.run[1] = "/other".to_owned();
    assert_eq!(
        other.identity(&[]).changes_since(&before),
        ["its box has another program and folders"]
    );
    assert!(
        other
            .identity(&[])
            .to_string()
            .contains("changes /home/ana/bakery")
    );
    other.server_box = None;
    assert_eq!(
        other.identity(&[]).changes_since(&before),
        ["its server is no longer in a box"]
    );
    assert!(
        before.changes_since(&other.identity(&[]))[0].starts_with("its server is now in a box")
    );
}

#[test]
fn the_kernel_tells_the_driver_that_its_server_is_in_a_box() {
    let settings = stock().settings_with_ops();
    assert_eq!(settings["box"], "true");
    let mut node = stock();
    node.server_box = None;
    assert!(!node.settings_with_ops().contains_key("box"));
    node.settings = BTreeMap::from([("box".to_owned(), "true".to_owned())]);
    let told = node.check_ops().unwrap_err();
    assert!(told.contains("belongs to the kernel"), "{told}");
}
