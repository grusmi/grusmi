mod support;

use std::sync::Arc;

use grusmi_abi::device::Manifest;
use grusmi_abi::{
    CacheKind, Confidentiality, CoreId, CoreSize, Dur, Executable, Input, Isolation, JobId,
    JobSpec, NodeManifest, Ts,
};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use grusmi_runtime::{
    DAEMON_MULTIPROGRAMMING, DaemonFile, External, Fraction, KernelParams, StallAfter,
    SuspendAfter, WalConfig, build_devices, check_node,
};
use grusmi_sched::default_registry;

const SECRET: &str = "[secrets.example-key]\nfrom_env = \"EXAMPLE_API_KEY\"\n";

const CORES: &str = r#"
[secrets.example-key]
from_env = "EXAMPLE_API_KEY"

[[nodes]]
name = "cloud"
driver = "openai"
class = "core"
max_confidentiality = "public"
secrets = ["example-key"]

[nodes.settings]
base_url = "https://api.example.com/v1"
model = "big-model"

[nodes.core]
concurrency = 2
cost = { input = 3.0, output = 15.0, cached_input = 0.3 }
timeout = "90s"
"#;

fn recorded(text: &str) -> WalConfig {
    let file = DaemonFile::parse(text).unwrap();
    WalConfig::new(&file, 1_000, &External::default()).unwrap()
}

#[test]
fn malformed_kernels_and_cores_are_rejected() {
    let cases = [
        format!("surprise = 1\n{CORES}"),
        "[kernel]\nbudget = { soft_tokens = 10, hard_tokens = 5 }\n".to_owned(),
        CORES.replace("concurrency = 2", "concurrency = 0"),
        CORES.replace(
            "concurrency = 2",
            "concurrency = 2\ncontext_window = 16777217",
        ),
        format!("{CORES}{}", CORES.replace(SECRET, "")),
        CORES.replace("timeout = \"90s\"", "timeout = \"90s\"\ntemperature = 1"),
        CORES.replace("max_confidentiality = \"public\"\n", ""),
        CORES.replace("name = \"cloud\"", "name = \"../cloud\""),
    ];
    for text in &cases {
        assert!(DaemonFile::parse(text).is_err(), "accepted: {text}");
    }
    DaemonFile::parse(CORES).unwrap();
}

#[test]
fn a_kernel_knows_the_cores_of_its_nodes() {
    let kernel = recorded(CORES).build_kernel(&default_registry()).unwrap();
    assert_eq!(kernel.live_processes(), 0);
    assert_eq!(kernel.core_online(&CoreId::new("cloud")), Some(true));
    assert_eq!(recorded(CORES).concurrency(), 2);
}

#[test]
fn a_retired_section_is_named_in_the_error() {
    let retired = [
        ("[loader]\npath = []\n".to_owned(), "loader"),
        (
            "[users.cli]\ncapabilities = []\nsecrets = [\"npm\"]\n\n[secrets.npm]\nfrom_env = \"NPM\"\n".to_owned(),
            "secrets",
        ),
        ("[kernel]\nmax_agents = 3\n".to_owned(), "max_agents"),
        ("[kernel]\ngoal_depth = 4\n".to_owned(), "goal_depth"),
        (
            "[drivers.container]\nprogram = \"podman\"\n".to_owned(),
            "drivers",
        ),
        ("[kernel]\nhuman_timeout = \"5m\"\n".to_owned(), "human_timeout"),
        (
            "[sources.cli]\ncapabilities = [\"tool:*\"]\n".to_owned(),
            "sources",
        ),
        (
            format!("{CORES}capabilities = [\"tools\"]\n"),
            "capabilities",
        ),
    ];
    for (text, field) in retired {
        let error = DaemonFile::parse(&text).unwrap_err();
        assert!(
            error.contains(&format!("unknown field `{field}`")),
            "{error}"
        );
    }
}

#[test]
fn recorded_configs_with_features_outside_the_vocabulary_still_load() {
    let old = recorded(CORES)
        .to_toml()
        .unwrap()
        .replace("\"tools\"", "\"code\"");
    assert!(old.contains("\"code\""), "{old}");
    assert!(WalConfig::from_toml(&old).is_ok());
    assert!(DaemonFile::parse(&format!("{CORES}features = [\"code\"]\n")).is_err());
}

fn parallel(width: usize) -> Executable {
    let branches: Vec<String> = (0..width)
        .map(|index| match index {
            0 => "  Do part 0, into p0".to_owned(),
            _ => format!("  Do part {index}"),
        })
        .collect();
    support::compile(&format!(
        "Program wide\n\nIn parallel:\n{}\nReturn p0\n",
        branches.join("\n")
    ))
    .unwrap()
}

#[test]
fn the_process_limit_comes_from_the_kernel_section() {
    assert_eq!(KernelParams::default().max_processes, 8);
    let text = "[kernel]\nmax_processes = 3\n";
    let file = DaemonFile::parse(text).unwrap();
    assert_eq!(file.kernel.max_processes, 3);
    assert!(DaemonFile::parse("[kernel]\nmax_processes = 0\n").is_err());
    let mut kernel = recorded(&format!("{text}{CORES}"))
        .build_kernel(&default_registry())
        .unwrap();
    let job = |job, width| Input::JobSubmitted {
        job: JobId(job),
        job_spec: Box::new(JobSpec::new(parallel(width))),
    };
    kernel.handle(Ts(0), job(0, 4));
    assert_eq!(
        kernel.job_output(JobId(0)).unwrap(),
        "a parallel block runs 4 branches and the job allows 3 processes"
    );
    kernel.handle(Ts(1), job(1, 3));
    assert_eq!(kernel.processes().len(), 3);
}

#[test]
fn the_kernel_section_survives_the_canonical_toml() {
    for section in [
        "suspend_after = \"never\"",
        "suspend_after = \"90s\"",
        "stall_after = \"never\"",
        "stall_after = 7",
        "context_high = 0.8\ncontext_target = 0.4",
    ] {
        let config = recorded(&format!("[kernel]\n{section}\n{CORES}"));
        assert_ne!(config.kernel, recorded(CORES).kernel, "{section}");
        let text = config.to_toml().unwrap();
        assert_eq!(WalConfig::from_toml(&text).unwrap(), config, "{text}");
    }
}

#[test]
fn cores_declare_their_size_and_prompt_cache() {
    let plain = DaemonFile::parse(CORES).unwrap().nodes.remove(0);
    let properties = plain.core.as_ref().unwrap();
    assert_eq!(properties.size, CoreSize::Small);
    assert_eq!(properties.cache, CacheKind::None);
    assert_eq!(plain.core_spec().unwrap().size, CoreSize::Small);
    let text =
        format!("{CORES}size = \"large\"\ncache = {{ kind = \"implicit\", ttl = \"5m\" }}\n");
    let big = DaemonFile::parse(&text).unwrap().nodes.remove(0);
    assert_eq!(big.core.as_ref().unwrap().size, CoreSize::Large);
    let spec = big.core_spec().unwrap();
    assert_eq!(spec.size, CoreSize::Large);
    assert_eq!(
        spec.cache,
        CacheKind::Implicit {
            ttl: Dur::from_mins(5)
        }
    );
    assert!(DaemonFile::parse(&format!("{CORES}size = \"medium\"\n")).is_err());
    assert!(DaemonFile::parse(&format!("{CORES}cache = {{ kind = \"implicit\" }}\n")).is_err());
}

#[test]
fn a_misspelled_core_feature_is_rejected_with_the_valid_list() {
    let error =
        DaemonFile::parse(&format!("{CORES}features = [\"tools\", \"visoin\"]\n")).unwrap_err();
    assert_eq!(
        error,
        "core `cloud`: unknown feature `visoin`; use one of completion, tools, vision, thinking, embedding, long_context, classify, structured_output or a name starting with x-"
    );
}

#[test]
fn an_empty_daemon_file_runs_two_jobs_and_declares_no_nodes() {
    let file = DaemonFile::parse("").unwrap();
    assert_eq!(file.kernel.multiprogramming, DAEMON_MULTIPROGRAMMING);
    assert!(file.nodes.is_empty());
}

#[test]
fn the_daemon_keeps_one_process_ready_beyond_what_its_models_take() {
    let core = |name: &str, concurrency: u32| {
        format!(
            "[[nodes]]\nname = \"{name}\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\n\n[nodes.settings]\nbase_url = \"http://localhost:1/v1\"\nmodel = \"m\"\n\n[nodes.core]\nconcurrency = {concurrency}\n\n"
        )
    };
    let places = |text: &str| DaemonFile::parse(text).unwrap().kernel.multiprogramming;
    assert_eq!(places(&core("one", 1)), 2);
    assert_eq!(places(&(core("one", 4) + &core("two", 2))), 7);
    let chosen = format!("[kernel]\nmultiprogramming = 3\n\n{}", core("one", 4));
    assert_eq!(places(&chosen), 3);
}

#[test]
fn a_kernel_that_lets_nobody_wait_is_rejected() {
    let error = DaemonFile::parse("[kernel]\nmax_waiting = 0\n").unwrap_err();
    assert_eq!(error, "kernel max_waiting must be at least 1");
}

#[test]
fn a_partial_kernel_section_keeps_the_places_for_its_models() {
    let file = DaemonFile::parse(&format!("[kernel]\nquantum_turns = 2\n{CORES}")).unwrap();
    assert_eq!(file.kernel.multiprogramming, 3);
    assert_eq!(file.kernel.quantum_turns, 2);
    assert_eq!(file.nodes[0].name, "cloud");
    assert!(DaemonFile::parse("[kernel]\nmultiprogramming = 0\n").is_err());
    assert!(DaemonFile::parse("[daemon]\n").is_err());
}

#[test]
fn wal_configs_round_trip_and_compare_without_the_epoch() {
    let file = DaemonFile::parse(CORES).unwrap();
    let config = WalConfig::new(&file, 1_000, &External::default()).unwrap();
    let text = config.to_toml().unwrap();
    assert!(!text.contains("EXAMPLE_API_KEY"), "{text}");
    assert!(text.contains("secrets = [\"example-key\"]"), "{text}");
    assert_eq!(WalConfig::from_toml(&text).unwrap(), config);
    assert!(config.same_setup(&WalConfig::new(&file, 2_000, &External::default()).unwrap()));
    let busier = DaemonFile::parse(&format!("[kernel]\nmultiprogramming = 5\n{CORES}")).unwrap();
    assert!(!config.same_setup(&WalConfig::new(&busier, 1_000, &External::default()).unwrap()));
}

#[test]
fn processes_waiting_on_others_are_suspended_after_ten_minutes_by_default() {
    assert_eq!(
        KernelParams::default().suspend_after,
        SuspendAfter::After(Dur::from_mins(10))
    );
    let file = DaemonFile::parse("[kernel]\nsuspend_after = \"30s\"\n").unwrap();
    assert_eq!(
        file.kernel.suspend_after,
        SuspendAfter::After(Dur::from_secs(30))
    );
    let file = DaemonFile::parse("[kernel]\nsuspend_after = \"never\"\n").unwrap();
    assert_eq!(file.kernel.suspend_after, SuspendAfter::Never);
    assert!(DaemonFile::parse("[kernel]\nsuspend_after = \"soon\"\n").is_err());
}

#[test]
fn the_watchdog_flags_three_turns_without_progress_by_default() {
    assert_eq!(KernelParams::default().stall_after, StallAfter::Turns(3));
    let file = DaemonFile::parse("[kernel]\nstall_after = 5\n").unwrap();
    assert_eq!(file.kernel.stall_after, StallAfter::Turns(5));
    let file = DaemonFile::parse("[kernel]\nstall_after = \"never\"\n").unwrap();
    assert_eq!(file.kernel.stall_after, StallAfter::Never);
    assert!(DaemonFile::parse("[kernel]\nstall_after = \"soon\"\n").is_err());
    let error = DaemonFile::parse("[kernel]\nstall_after = 0\n").unwrap_err();
    assert!(
        error.contains("stall_after must be at least 1 turn"),
        "{error}"
    );
}

#[test]
fn context_pressure_starts_at_three_quarters_and_reclaims_to_half_by_default() {
    let defaults = KernelParams::default();
    assert_eq!(defaults.context_high, Fraction(0.75));
    assert_eq!(defaults.context_target, Fraction(0.5));
    let file = DaemonFile::parse("[kernel]\ncontext_high = 0.9\ncontext_target = 0.6\n").unwrap();
    assert_eq!(file.kernel.context_high, Fraction(0.9));
    assert_eq!(file.kernel.context_target, Fraction(0.6));
    for broken in [
        "context_high = 0.5\ncontext_target = 0.5\n",
        "context_high = 1.5\n",
        "context_target = 0.0\n",
    ] {
        let error = DaemonFile::parse(&format!("[kernel]\n{broken}")).unwrap_err();
        assert!(
            error.contains("context_target below context_high"),
            "{broken}: {error}"
        );
    }
}

const FILES: &str = r#"
name = "docs"
driver = "files"
class = "device"
max_confidentiality = "confidential"

[settings]
root = "/srv/docs"
"#;

const THING: &str = r#"
name = "thing"
driver = "acme.thing"
class = "device"
max_confidentiality = "public"
"#;

fn manifest(text: &str, change: impl FnOnce(&mut NodeManifest)) -> NodeManifest {
    let mut node: NodeManifest = toml::from_str(text).unwrap();
    change(&mut node);
    node
}

#[test]
fn a_builtin_node_cannot_declare_isolation() {
    check_node(&manifest(FILES, |_| ())).unwrap();
    let open = |node: &mut NodeManifest| node.isolation = Isolation::WithoutFilesystem;
    let error = check_node(&manifest(FILES, open)).unwrap_err();
    assert!(error.contains("docs"), "{error}");
    assert!(error.contains("isolation"), "{error}");
    check_node(&manifest(THING, open)).unwrap();
}

#[test]
fn a_relative_path_is_rejected() {
    let with = |path: &str| manifest(THING, |node| node.paths = vec![path.to_owned()]);
    for path in ["/srv/data", "/srv/..data/.hidden"] {
        check_node(&with(path)).unwrap();
    }
    for path in [
        "",
        "data",
        "./data",
        "/",
        "//srv",
        "/srv/",
        "/srv//data",
        "/srv/./data",
        "/srv/../etc",
        "/srv/data/..",
        "/srv/\0data",
    ] {
        let error = check_node(&with(path)).unwrap_err();
        assert!(error.contains("thing"), "{path:?}: {error}");
        assert!(error.contains("absolute"), "{path:?}: {error}");
    }
}

#[test]
fn the_operators_are_uids_a_group_or_both() {
    let file =
        DaemonFile::parse("[operators]\nuids = [1000, 1001]\ngroup = \"grusmi-operators\"\n")
            .unwrap();
    let operators = file.operators.unwrap();
    assert_eq!(operators.uids, [1000, 1001]);
    assert_eq!(operators.group.as_deref(), Some("grusmi-operators"));
    assert_eq!(DaemonFile::parse("").unwrap().operators, None);
}

#[test]
fn an_empty_list_of_operators_is_an_error() {
    for text in [
        "[operators]\n",
        "[operators]\nuids = []\n",
        "[operators]\ngroup = \"\"\n",
    ] {
        let error = DaemonFile::parse(text).unwrap_err();
        assert!(error.contains("[operators]"), "{text}: {error}");
    }
    assert!(DaemonFile::parse("[operators]\nusers = [\"ana\"]\n").is_err());
}

#[test]
fn an_overflow_uid_is_refused_in_the_configuration() {
    for uid in [65_534, u32::MAX] {
        let error = DaemonFile::parse(&format!("[operators]\nuids = [1000, {uid}]\n")).unwrap_err();
        assert!(error.contains(&uid.to_string()), "{error}");
    }
}

#[test]
fn the_largest_context_of_the_kernel_fits_in_a_request() {
    const CHARACTERS: usize = 4_000;
    let widest = grusmi_abi::Message::user("\u{1f642}".repeat(CHARACTERS));
    let bytes = widest.text.as_ref().unwrap().len();
    let reserve = grusmi_core::context::RESPONSE_RESERVE;
    let tokens = grusmi_core::context::estimate_tokens(&[widest], []) - reserve;
    let largest = usize::try_from(grusmi_abi::LARGEST_CONTEXT / tokens).unwrap() * bytes;
    assert!(largest <= grusmi_hal::REQUEST_MESSAGE);
}

#[test]
fn only_a_device_node_can_let_operations_commit() {
    let core = "[[nodes]]\nname = \"c\"\ndriver = \"openai\"\nclass = \"core\"\nmax_confidentiality = \"public\"\ncommit = [\"bank.pay\"]\n[nodes.settings]\nbase_url = \"http://localhost:1/v1\"\nmodel = \"m\"\n[nodes.core]\n";
    assert_eq!(
        DaemonFile::parse(core).unwrap_err(),
        "node `c` is not a device and cannot allow operations to commit"
    );
    let bank = "[[nodes]]\nname = \"bank\"\ndriver = \"bank\"\nclass = \"device\"\nmax_confidentiality = \"public\"\ncommit = [\"bank.pay\"]\n";
    let file = DaemonFile::parse(bank).unwrap();
    assert_eq!(file.nodes[0].commit, ["bank.pay"]);
}

fn files_nodes(folders: [(&str, &str, bool); 2]) -> Result<DaemonFile, String> {
    let text: String = ["one", "other"]
        .into_iter()
        .zip(folders)
        .map(|(name, (root, ceiling, confidential))| {
            format!(
                "[[nodes]]\nname = \"{name}\"\ndriver = \"files\"\nclass = \"device\"\nmax_confidentiality = \"{ceiling}\"\n[nodes.settings]\nroot = \"{root}\"\nconfidential = \"{confidential}\"\n"
            )
        })
        .collect();
    DaemonFile::parse(&text)
}

#[test]
fn folders_inside_one_another_need_the_same_level() {
    let secret = ("/data/notes", "confidential", true);
    for other in [
        ("/data/notes", "confidential", false),
        ("/data/notes/open", "public", false),
        ("/data/", "public", false),
        ("/data/./notes//open", "confidential", false),
        ("/data/notes/open", "public", true),
    ] {
        for folders in [[secret, other], [other, secret]] {
            assert_eq!(
                files_nodes(folders).unwrap_err(),
                "nodes `one` and `other` share a folder and have different levels: what is written through one would be read through the other as if it were its own; use the same levels or separate folders",
                "{other:?}"
            );
        }
    }
    for other in [
        ("/data/notes/open", "confidential", true),
        ("/data/notes-of-ana", "public", false),
        ("/data/open", "public", false),
    ] {
        assert!(files_nodes([secret, other]).is_ok(), "{other:?}");
    }
}

const MAIL: &str = r#"
name = "mail"
driver = "mail"
class = "device"
max_confidentiality = "confidential"

[settings]
from = "kernel@example.com"
to = "team@example.com"
"#;

#[test]
fn the_settings_of_a_mail_node_are_read_before_it_runs() {
    check_node(&manifest(MAIL, |_| ())).unwrap();
    for (setting, value, problem) in [
        (
            "from",
            "bot@2001:db8::1",
            "node `mail`: the setting `from` has \"bot@2001:db8::1\", which is not an email address",
        ),
        (
            "to",
            "team@example.com, \"a\"@example.com",
            "node `mail`: the setting `to` has \"\\\"a\\\"@example.com\", which is not an email address",
        ),
        (
            "confidential",
            "yes",
            "node `mail`: `confidential` must be \"true\" or \"false\", not `yes`",
        ),
    ] {
        let node = manifest(MAIL, |node| {
            node.settings.insert(setting.to_owned(), value.to_owned());
        });
        assert_eq!(check_node(&node).unwrap_err(), problem);
    }
}

struct Post;

impl Driver for Post {
    fn describe(&self) -> Manifest {
        grusmi_testkit::mail_manifest()
    }
}

impl DeviceDriver for Post {
    fn call<'a>(&'a self, _: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async { Err(DriverError::Unavailable) })
    }
}

#[test]
fn a_mail_node_takes_secrets_only_when_its_settings_say_so() {
    let external = External {
        devices: [("mail".to_owned(), Arc::new(Post) as Arc<dyn DeviceDriver>)].into(),
        ..External::default()
    };
    for (confidential, ceiling) in [
        (None, Confidentiality::Public),
        (Some("false"), Confidentiality::Public),
        (Some("true"), Confidentiality::Confidential),
    ] {
        let node = manifest(MAIL, |node| {
            let value = confidential.map(|value| ("confidential".to_owned(), value.to_owned()));
            node.settings.extend(value);
        });
        let table = build_devices(&[node], &external).unwrap();
        assert_eq!(
            table.ceiling_of("mail.send"),
            Some(ceiling),
            "{confidential:?}"
        );
    }
}
