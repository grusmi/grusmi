mod support;

use std::collections::BTreeMap;

use grusmi_abi::{ClassSpec, Grant, Input, JobId, JobSpec, LockClass, Ts};
use grusmi_core::Kernel;
use grusmi_runtime::{DaemonFile, External, WalConfig};
use grusmi_sched::default_registry;

const DAEMON: &str = r#"
[users.cli]
capabilities = ["tool:*", "resource:migrations"]

[resources.migrations]
kind = "lock"

[resources.db]
kind = "lock"
capacity = 3
rw = true
"#;

const LOCAL_CORE: &str = r#"
[[nodes]]
name = "ollama-small"
driver = "openai"
class = "core"
max_confidentiality = "confidential"

[nodes.settings]
base_url = "http://localhost:11434/v1"
model = "qwen3:4b-instruct"

[nodes.core]
"#;

#[test]
fn the_daemon_file_declares_users_and_locks() {
    let file = DaemonFile::parse(DAEMON).unwrap();
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    assert_eq!(
        config.users["cli"],
        [
            Grant::parse("tool:*").unwrap(),
            Grant::parse("resource:migrations").unwrap()
        ]
    );
    let by_name: BTreeMap<&str, &ClassSpec> = config
        .classes
        .iter()
        .map(|class| (class.name.as_str(), class))
        .collect();
    assert_eq!(
        by_name["db"].lock,
        LockClass {
            capacity: 3,
            rw: true
        }
    );
    assert_eq!(
        by_name["migrations"].lock,
        LockClass {
            capacity: 1,
            rw: false
        }
    );
    let empty = DaemonFile::parse("").unwrap();
    assert!(empty.resources.is_empty() && empty.users.is_empty());
}

#[test]
fn malformed_daemon_files_are_rejected() {
    for (text, message) in [
        (
            "[sandbox]\nprogram = \"podman\"\n",
            "unknown field `sandbox`",
        ),
        (
            "[resources.a]\nkind = \"lock\"\nimage = \"x\"\n",
            "unknown field `image`",
        ),
        (
            "[resources.a]\nkind = \"lock\"\ncapacity = 0\n",
            "zero capacity",
        ),
        (
            "[resources.\"a b\"]\nkind = \"lock\"\n",
            "invalid resource name",
        ),
        ("[resources.a]\ncapacity = 2\n", "missing field `kind`"),
        (
            "[users.cli]\ncapabilities = [\"all\"]\n",
            "invalid capability",
        ),
    ] {
        let error = DaemonFile::parse(text).unwrap_err();
        assert!(error.contains(message), "{text}: {error}");
    }
}

#[test]
fn wal_configs_record_the_resources_and_detect_changes() {
    let file = DaemonFile::parse(DAEMON).unwrap();
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    let text = config.to_toml().unwrap();
    assert_eq!(WalConfig::from_toml(&text).unwrap(), config);
    let plain =
        WalConfig::new(&DaemonFile::parse("").unwrap(), 1_000, &External::default()).unwrap();
    assert!(!config.same_setup(&plain));
    assert!(!plain.to_toml().unwrap().contains("classes"));
}

fn refusal(kernel: &mut Kernel, job: u64, job_spec: JobSpec) -> Option<String> {
    kernel.handle(
        Ts(job),
        Input::JobSubmitted {
            job: JobId(job),
            job_spec: Box::new(job_spec),
        },
    );
    kernel.job_output(JobId(job))
}

fn locking(lock: &str) -> JobSpec {
    let source = format!(
        "Program migrate\nCan sys_acquire on {lock}\n\nMigrate it, into result\nReturn result\n"
    );
    JobSpec::new(support::compile(&source).unwrap())
}

#[test]
fn the_kernel_checks_jobs_against_the_grants_of_their_user() {
    let file = DaemonFile::parse(&format!("{DAEMON}\n{LOCAL_CORE}")).unwrap();
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    let mut kernel = config.build_kernel(&default_registry()).unwrap();
    assert_eq!(refusal(&mut kernel, 0, locking("migrations")), None);
    assert_eq!(
        refusal(&mut kernel, 1, locking("db")).unwrap(),
        "the program needs `resource:db` and the job does not grant it"
    );
    let greedy = JobSpec {
        capabilities: Some(vec![Grant::parse("resource:*").unwrap()]),
        ..locking("migrations")
    };
    assert_eq!(
        refusal(&mut kernel, 2, greedy).unwrap(),
        "capability `resource:*` is not granted to user `cli`"
    );
}

#[test]
fn a_sandbox_class_is_rejected_by_name() {
    for (kind, text) in [
        ("sandbox", "[resources.web]\nkind = \"sandbox\"\n"),
        ("pipe", "[resources.web]\nkind = \"pipe\"\n"),
    ] {
        let error = DaemonFile::parse(text).unwrap_err();
        assert!(
            error.contains(&format!("unknown variant `{kind}`")) && error.contains("lock"),
            "{error}"
        );
    }
    let error = DaemonFile::parse("[drivers.container]\nprogram = \"podman\"\n").unwrap_err();
    assert!(error.contains("unknown field `drivers`"), "{error}");
}
