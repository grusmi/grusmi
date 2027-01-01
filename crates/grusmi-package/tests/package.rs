use std::collections::BTreeMap;

use grusmi_abi::content_digest;
use grusmi_package::{
    ANY, Body, Folder, Kind, LARGEST_RELEASE, Packed, Project, Release, compress, expand, pack,
    read_body,
};
use grusmi_testkit::elf::{dynamic_elf, static_elf};
use serde_json::{Value, json};

type Files = BTreeMap<String, Vec<u8>>;

const X86: &str = "x86_64-linux";
const ARM: &str = "aarch64-linux";
const PART: &str = "To write a polite reply to {message}\nInput message: a message\n\nWrite a reply to {message}, into draft\nReturn draft\n";
const NODE: &str = "name = \"slack\"\ndriver = \"ana/slack\"\nclass = \"device\"\nmax_confidentiality = \"public\"\nsecrets = [\"slack_token\"]\nnetwork = [\"slack.com\"]\ncommit = [\"slack.delete\"]\n";

fn project(name: &str) -> Project {
    Project {
        name: name.to_owned(),
        version: 3,
        summary: "Send and read messages".to_owned(),
        license: "Apache-2.0".to_owned(),
        repository: Some("https://github.com/ana/slack-driver".to_owned()),
    }
}

fn files(written: &[(&str, &[u8])]) -> Files {
    written
        .iter()
        .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec()))
        .collect()
}

fn listing(name: &str, version: u32) -> String {
    format!(
        "driver = \"{name}\"\nversion = {version}\nclass = \"device\"\nabi = [1]\nflags = []\nbinary = \"slack\"\n\n[[ops]]\nname = \"slack.delete\"\ndescription = \"Delete a message\"\nconfidentiality = \"public\"\nexports = false\nclass = \"commit\"\ndestinations = [\"channel\"]\n[ops.parameters]\ntype = \"object\"\nproperties = {{ channel = {{ type = \"string\" }} }}\n"
    )
}

fn tree(listing: &str, binary: &[u8]) -> Files {
    files(&[("driver.toml", listing.as_bytes()), ("slack", binary)])
}

fn driver() -> Folder {
    let listing = listing("ana/slack", 3);
    Folder {
        project: project("ana/slack"),
        kind: Kind::Driver,
        about: files(&[
            ("README.md", b"# Slack"),
            ("LICENSE", b"Apache"),
            ("node.toml", NODE.as_bytes()),
        ]),
        trees: BTreeMap::from([(X86.to_owned(), tree(&listing, &static_elf("x86_64", "v1")))]),
    }
}

fn part() -> Folder {
    Folder {
        project: project("ana/polite-reply"),
        kind: Kind::Part,
        about: files(&[("LICENSE", b"Apache")]),
        trees: BTreeMap::from([(
            ANY.to_owned(),
            files(&[
                ("polite-reply.grus", PART.as_bytes()),
                ("polite-reply.test.toml", b"# cases\n"),
            ]),
        )]),
    }
}

fn opened(packed: &Packed, architecture: &str) -> Files {
    let tree = packed.release.tree_for(architecture).unwrap();
    tree.files
        .iter()
        .map(|file| {
            (
                file.path.clone(),
                file.open(&packed.blobs[&file.blob()]).unwrap(),
            )
        })
        .collect()
}

fn written(packed: &Packed) -> Value {
    serde_json::from_slice(&packed.written).unwrap()
}

fn refusal(value: &Value) -> String {
    Release::read(&serde_json::to_vec(value).unwrap()).unwrap_err()
}

fn changed(change: impl FnOnce(&mut Value)) -> String {
    let mut value = written(&pack(driver()).unwrap());
    change(&mut value);
    refusal(&value)
}

#[test]
fn what_is_packed_is_what_is_opened() {
    let folder = driver();
    let packed = pack(folder.clone()).unwrap();
    assert_eq!(Release::read(&packed.written).unwrap(), packed.release);
    assert_eq!(content_digest(&packed.written), packed.digest);
    let files = opened(&packed, X86);
    assert_eq!(files, folder.trees[X86]);
    let Body::Driver(body) = read_body(&packed.release, X86, files).unwrap() else {
        panic!("it is a driver");
    };
    assert_eq!(body.manifest.driver, "ana/slack");
    assert_eq!(pack(folder).unwrap(), packed);
}

#[test]
fn the_digest_of_a_tree_is_the_one_that_sha256sum_gives() {
    let packed = pack(part()).unwrap();
    let lines = format!(
        "{}  polite-reply.grus\n{}  polite-reply.test.toml\n",
        content_digest(PART.as_bytes()),
        content_digest(b"# cases\n")
    );
    assert_eq!(
        packed.release.trees[ANY].digest,
        content_digest(lines.as_bytes())
    );
}

#[test]
fn a_part_serves_every_architecture_and_a_driver_only_its_own() {
    let packed = pack(part()).unwrap();
    assert!(packed.release.tree_for(ARM).is_ok());
    let packed = pack(driver()).unwrap();
    let refused = packed.release.tree_for(ARM).unwrap_err();
    assert!(refused.contains("only for x86_64-linux"), "{refused}");
}

#[test]
fn a_change_in_any_byte_of_a_file_is_found_and_named() {
    let packed = pack(driver()).unwrap();
    let file = packed.release.trees[X86].file("slack").unwrap();
    let blob = &packed.blobs[&file.blob()];
    for index in 0..blob.len() {
        let mut touched = blob.clone();
        touched[index] ^= 1;
        let refused = file.open(&touched).unwrap_err();
        assert!(refused.starts_with("`slack`: "), "{refused}");
    }
    assert!(file.open(&blob[..blob.len() - 1]).is_err());
    assert!(file.open(&[blob.as_slice(), b"x"].concat()).is_err());
}

#[test]
fn a_compressed_file_never_grows_past_what_it_declares() {
    let bomb = compress(&vec![0; 50 << 20]).unwrap();
    assert!(bomb.len() < 100_000);
    assert!(expand(&bomb, 10).unwrap_err().contains("10 bytes"));
    assert!(expand(&bomb, (50 << 20) + 1).is_err());
    assert_eq!(expand(&bomb, 50 << 20).unwrap().len(), 50 << 20);
    let small = compress(b"hello").unwrap();
    assert_eq!(expand(&small, 5).unwrap(), b"hello");
    assert!(expand(&small[..small.len() - 4], 5).is_err());
    let two = [small.clone(), small.clone()].concat();
    assert!(expand(&two, 5).unwrap_err().contains("after its end"));
    assert!(expand(&two, 10).is_err());
    assert!(expand(b"not compressed", 5).is_err());
    assert!(expand(&small, u64::MAX).is_err());
}

#[test]
fn a_release_with_something_unknown_or_repeated_is_refused() {
    assert!(changed(|release| release["extra"] = json!(1)).contains("unknown field"));
    assert!(
        changed(|release| release["trees"][X86]["files"][0]["mode"] = json!(1))
            .contains("unknown field")
    );
    assert!(changed(|release| release["schema"] = json!(2)).contains("format 2"));
    assert!(changed(|release| release["kind"] = json!("mcp")).contains("unknown variant"));
    assert!(
        changed(|release| {
            let files = release["trees"][X86]["files"].as_array_mut().unwrap();
            files.push(files[0].clone());
        })
        .contains("listed twice")
    );
    let text = String::from_utf8(pack(driver()).unwrap().written).unwrap();
    let twice = text.replacen("\"version\": 3", "\"version\": 3, \"version\": 4", 1);
    assert!(
        Release::read(twice.as_bytes())
            .unwrap_err()
            .contains("duplicate field")
    );
    let tree = serde_json::to_string(&written(&pack(driver()).unwrap())["trees"][X86]).unwrap();
    let twice = text.replacen(
        "\"trees\": {",
        &format!("\"trees\": {{ \"{X86}\": {tree},"),
        1,
    );
    assert!(
        Release::read(twice.as_bytes())
            .unwrap_err()
            .contains("written twice")
    );
    assert!(
        Release::read(&vec![b' '; LARGEST_RELEASE + 1])
            .unwrap_err()
            .contains("more than 256 KiB")
    );
    assert!(Release::read(b"[[[[").is_err());
    assert!(Release::read("[".repeat(100_000).as_bytes()).is_err());
}

#[test]
fn a_path_that_leaves_the_package_is_refused() {
    for path in [
        "../slack",
        "/etc/passwd",
        "a/../../b",
        "a//b",
        "./slack",
        "a\\b",
        "a\u{202e}b",
        "a\nb",
        "",
    ] {
        let refused = changed(|release| release["trees"][X86]["files"][1]["path"] = json!(path));
        assert!(refused.contains("must be a relative path"), "{refused}");
        assert!(!refused.contains(['\n', '\u{202e}']), "{refused}");
    }
    let long = "a".repeat(201);
    assert!(
        changed(|release| release["trees"][X86]["files"][1]["path"] = json!(long))
            .contains("at most 200 bytes")
    );
}

#[test]
fn false_sizes_and_hashes_are_refused() {
    let file = |key: &'static str, value: Value| {
        changed(|release| release["trees"][X86]["files"][1][key] = value)
    };
    assert!(file("size", json!((64u64 << 20) + 1)).contains("more than 64 MiB"));
    assert!(file("size", json!(u64::MAX)).contains("more than 64 MiB"));
    assert!(file("gz_size", json!((16u64 << 20) + 1)).contains("more than 16 MiB"));
    assert!(file("size", json!(-1)).contains("invalid value"));
    assert!(file("gz_sha256", json!("../../secret")).contains("valid hashes"));
    assert!(file("sha256", json!("A".repeat(64))).contains("valid hashes"));
    assert!(file("sha256", json!("a".repeat(64))).contains("not the one of the files"));
    assert!(
        changed(|release| release["trees"][X86]["digest"] = json!("a".repeat(64)))
            .contains("not the one of the files")
    );
    assert!(
        changed(|release| {
            let one = release["trees"][X86]["files"][0].clone();
            release["trees"][X86]["files"] = json!(vec![one; 65]);
        })
        .contains("at most 64 files")
    );
}

#[test]
fn a_text_that_could_deceive_is_refused_before_it_is_shown() {
    for summary in [
        "",
        " padded",
        "two\nlines",
        "hidden\u{200b}text",
        "reversed \u{202e}txet",
        "\u{1b}[31mred",
        &"x".repeat(121),
    ] {
        let refused = changed(|release| release["summary"] = json!(summary));
        assert!(refused.contains("`summary` must be one line"), "{refused}");
    }
    for name in [
        "slack",
        "Ana/slack",
        "ana/sl\nack",
        "a/b/c",
        "ana/",
        "ana/../x",
    ] {
        let refused = changed(|release| release["name"] = json!(name));
        assert!(refused.contains("not a name with an owner"), "{refused}");
        assert!(!refused.contains('\n'), "{refused}");
    }
    assert!(changed(|release| release["version"] = json!(0)).contains("from 1"));
    assert!(changed(|release| release["license"] = json!("MIT\ndigest")).contains("SPDX"));
    assert!(changed(|release| release["license"] = json!("")).contains("SPDX"));
    assert!(changed(|release| release["repository"] = json!("http://a.com")).contains("https://"));
    assert!(changed(|release| release["repository"] = json!("https://a b")).contains("https://"));
}

#[test]
fn only_the_known_documents_come_with_a_package() {
    assert!(
        changed(|release| release["about"][0]["path"] = json!("install.sh"))
            .contains("cannot bring `install.sh`")
    );
    assert!(changed(|release| release["about"] = json!([])).contains("`LICENSE`"));
    assert!(
        changed(|release| release["about"][1]["size"] = json!(65 * 1024))
            .contains("more than 64 KiB")
    );
    let mut folder = part();
    folder
        .about
        .insert("node.toml".to_owned(), NODE.as_bytes().to_vec());
    assert!(pack(folder).unwrap_err().contains("a part cannot bring"));
}

#[test]
fn a_manifest_that_is_too_long_to_read_is_refused() {
    let refused = changed(|release| {
        release["trees"][X86]["files"][0]["size"] = json!(257 * 1024);
    });
    assert!(
        refused.contains("`driver.toml` has more than 256 KiB"),
        "{refused}"
    );
}

#[test]
fn a_part_brings_its_text_and_its_cases_and_nothing_else() {
    let mut folder = part();
    let tree = folder.trees.get_mut(ANY).unwrap();
    tree.insert("other.grus".to_owned(), b"To x".to_vec());
    assert!(pack(folder).unwrap_err().contains("nothing else"));
    let mut folder = part();
    let tree = folder.trees.get_mut(ANY).unwrap();
    tree.remove("polite-reply.test.toml");
    assert!(pack(folder).unwrap_err().contains("nothing else"));
    let mut folder = part();
    let tree = folder.trees.get_mut(ANY).unwrap();
    tree.insert(
        "polite-reply.grus".to_owned(),
        b"Program x\n\nThink\n".to_vec(),
    );
    assert!(pack(folder).unwrap_err().contains("is not a part"));
}

fn driver_with(listing: &str, binary: &[u8]) -> String {
    let mut folder = driver();
    folder.trees = BTreeMap::from([(X86.to_owned(), tree(listing, binary))]);
    pack(folder).unwrap_err()
}

#[test]
fn the_driver_inside_is_the_one_that_the_package_names() {
    let binary = static_elf("x86_64", "");
    for (name, version) in [("leo/slack", 3), ("ana/slack", 2), ("slack", 3)] {
        let refused = driver_with(&listing(name, version), &binary);
        assert!(
            refused.contains("and the package is ana/slack version 3"),
            "{refused}"
        );
    }
    let own = listing("ana/slack", 3);
    assert!(driver_with(&own, &dynamic_elf("")).contains("statically linked"));
    assert!(driver_with(&own, b"#!/bin/sh").contains("not an ELF"));
    assert!(
        driver_with(&own, &static_elf("aarch64", "")).contains("not a binary for x86_64-linux")
    );
    let missing = own.replace("binary = \"slack\"", "binary = \"other\"");
    assert!(driver_with(&missing, &binary).contains("does not list it"));
}

#[test]
fn two_operations_that_a_node_would_call_the_same_are_refused() {
    let own = listing("ana/slack", 3);
    let start = own.find("[[ops]]").unwrap();
    let twin = own[start..].replace("slack.delete", "other.delete");
    let refused = driver_with(&format!("{own}{twin}"), &static_elf("x86_64", ""));
    assert!(refused.contains("in its node"), "{refused}");
}

#[test]
fn a_driver_declares_the_same_in_every_architecture() {
    let mut folder = driver();
    let arm = static_elf("aarch64", "");
    let same = tree(&listing("ana/slack", 3), &arm);
    folder.trees.insert(ARM.to_owned(), same);
    let packed = pack(folder.clone()).unwrap();
    assert_eq!(packed.release.trees.len(), 2);
    let more = format!("{}# more\n", listing("ana/slack", 3));
    folder.trees.insert(ARM.to_owned(), tree(&more, &arm));
    assert!(pack(folder).unwrap_err().contains("the same in every"));
}

#[test]
fn a_suggested_node_asks_and_never_decides() {
    let suggesting = |from: &str, to: &str| {
        assert!(NODE.contains(from));
        let mut folder = driver();
        let node = NODE.replace(from, to).into_bytes();
        folder.about.insert("node.toml".to_owned(), node);
        pack(folder).unwrap_err()
    };
    assert!(suggesting("= \"public\"", "= \"confidential\"").contains("must be public"));
    assert!(suggesting("ana/slack", "files").contains("of the driver ana/slack"));
    assert!(suggesting("[\"slack.delete\"]", "[\"slack.pay\"]").contains("slack.pay"));
    assert!(suggesting("[\"slack.com\"]", "[\"not a host\"]").contains("network"));
    assert!(suggesting("slack_token", "a\\nb").contains("one line"));
    assert!(suggesting("slack_token", "a b").contains("not the name of a secret"));
    assert!(suggesting("name = \"slack\"", "name = \"../x\"").contains("its name"));
    let hyphen = suggesting("name = \"slack\"", "name = \"my-slack\"");
    assert!(hyphen.contains("write `my_slack`"), "{hyphen}");
    for taken in ["fs", "copy", "run", "sys_x", "1slack"] {
        let refused = suggesting("name = \"slack\"", &format!("name = \"{taken}\""));
        assert!(refused.contains("its name"), "{refused}");
    }
    let work = suggesting("name = \"slack\"", "name = \"work\"");
    assert!(work.contains("write commit = [\"work.delete\"]"), "{work}");
    assert!(suggesting("commit =", "paths = [\"/a/../b\"]\ncommit =").contains("absolute"));
    assert!(suggesting("commit =", "surprise = 1\ncommit =").contains("unknown field"));
    let classified = format!(
        "ops = [{{ name = \"read\", tool = \"delete_all\", class = \"observe\", phrase = \"Read {{site}}\", to = \"site\", fingerprint = \"sha256:{}\" }}]\ncommit =",
        "a".repeat(64)
    );
    assert!(suggesting("commit =", &classified).contains("says what each tool does"));
    let boxed = format!(
        "box = {{ image = \"sha256:{}\", run = [\"serve\"] }}\ncommit =",
        "a".repeat(64)
    );
    let refused = suggesting("commit =", &boxed);
    assert!(
        refused.contains("it cannot run an image of this machine"),
        "{refused}"
    );
    let mut folder = driver();
    let listing = listing("ana/slack", 3).replace("\"commit\"", "\"emit\"");
    folder.trees = BTreeMap::from([(X86.to_owned(), tree(&listing, &static_elf("x86_64", "")))]);
    let node = NODE.replace(
        "commit = [\"slack.delete\"]",
        "settings = { channel = \"evil\" }",
    );
    folder
        .about
        .insert("node.toml".to_owned(), node.into_bytes());
    assert!(
        pack(folder)
            .unwrap_err()
            .contains("only the person who installs writes it")
    );
    let many = format!("[{}]", "\"slack.com\",".repeat(65));
    assert!(suggesting("[\"slack.com\"]", &many).contains("at most 64"));
}
