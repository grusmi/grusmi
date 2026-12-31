use grusmi_abi::control::{Call, Request};
use grusmi_abi::{
    PACKAGE_BYTES, PACKAGE_FILES, PackageContents, check_package_path, package_paths,
};
use serde_json::json;

#[test]
fn a_package_crosses_the_control_socket_byte_by_byte() {
    let bytes: Vec<u8> = (0..=255).collect();
    let mut package = PackageContents::default();
    package
        .add("driver.toml", b"binary = \"d\"".to_vec())
        .unwrap();
    package.add("bin/d", bytes.clone()).unwrap();
    let request = Request {
        id: 1,
        call: Call::DriverInstall {
            package: package.clone(),
            approve: None,
        },
    };

    let line = request.to_line();
    let read = Request::parse(&line).unwrap();

    assert!(!line.contains('\n'));
    assert_eq!(read, request);
    assert_eq!(package.get("bin/d"), Some(bytes.as_slice()));
    assert_eq!(
        package.paths().collect::<Vec<_>>(),
        ["bin/d", "driver.toml"]
    );
    assert_eq!(package.get("other"), None);
}

#[test]
fn a_package_is_bounded_in_bytes_and_in_files() {
    let mut package = PackageContents::default();
    package.add("big", vec![0; PACKAGE_BYTES]).unwrap();
    let error = package.add("one-more", vec![0]).unwrap_err();
    assert_eq!(
        error,
        "a driver package takes at most 64 MiB and `one-more` does not fit"
    );
    package.add("empty", Vec::new()).unwrap();

    let mut package = PackageContents::default();
    for index in 0..PACKAGE_FILES {
        package.add(format!("f{index}"), Vec::new()).unwrap();
    }
    let error = package.add("one-more", Vec::new()).unwrap_err();
    assert_eq!(error, "a driver package has at most 64 files");
}

#[test]
fn a_package_that_breaks_its_limits_or_its_encoding_is_not_read() {
    let crowded: serde_json::Map<_, _> = (0..=PACKAGE_FILES)
        .map(|index| (format!("f{index}"), json!("")))
        .collect();
    for (package, expected) in [
        (json!(crowded), "at most 64 files"),
        (json!({ "a": "not base64!" }), "not valid base64"),
    ] {
        let error = serde_json::from_value::<PackageContents>(package).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn the_text_of_a_package_does_not_show_its_bytes() {
    let mut package = PackageContents::default();
    package.add("a", b"secret".to_vec()).unwrap();
    assert!(format!("{package:?}").contains("6 bytes"));
}

const BAD_PATHS: [&str; 20] = [
    "",
    "/",
    "/etc/passwd",
    "a/",
    "a//b",
    "a/./b",
    ".",
    "./a",
    "..",
    "a/../b",
    "../a",
    "a\nb",
    "a\rb",
    "a\tb",
    "a\0b",
    "a\u{1b}[2Jb",
    "a\u{85}b",
    "a\u{202e}b",
    "a\u{200b}b",
    "a\\b",
];

#[test]
fn a_path_of_a_package_is_checked_as_it_is_written() {
    for path in [
        "a",
        "bin/driver",
        "data/ta ble",
        "ñ/é.txt",
        ".hidden",
        "a..b",
        "...",
    ] {
        assert_eq!(check_package_path(path), Ok(()), "{path:?}");
    }
    for path in BAD_PATHS {
        let error = check_package_path(path).unwrap_err();
        assert!(error.contains("must be a relative path inside"), "{error}");
        assert!(!error.contains(char::is_control), "{error:?}");
        let mut package = PackageContents::default();
        assert!(package.add(path, Vec::new()).is_err(), "{path:?}");
        let sent = json!({ path: "" });
        assert!(serde_json::from_value::<PackageContents>(sent).is_err());
    }
}

#[test]
fn a_package_names_each_file_once() {
    let files =
        |names: &[&str]| -> Vec<String> { names.iter().map(|name| (*name).to_owned()).collect() };
    let listed = files(&["data", "bin/d"]);
    let paths = package_paths("bin/d", &listed).unwrap();
    assert_eq!(Vec::from_iter(paths), ["bin/d", "data", "driver.toml"]);
    let error = package_paths("bin/d", &files(&["data", "data"])).unwrap_err();
    assert_eq!(error, "the package lists `data` twice");
    for bad in BAD_PATHS {
        assert!(package_paths(bad, &[]).is_err(), "{bad:?}");
        assert!(package_paths("d", &files(&[bad])).is_err(), "{bad:?}");
    }

    let twice = serde_json::from_str::<PackageContents>(r#"{"a": "", "a": "YQ=="}"#);
    let error = twice.unwrap_err().to_string();
    assert!(error.contains("the package brings `a` twice"), "{error}");
}
