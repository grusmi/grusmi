use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use grusmi_abi::control::{
    BoxTrial, CommandReport, CommandsReport, ConfigReport, NodeReport, OperatorsReport,
    SecretReport,
};
use grusmi_abi::registry::{Channel, DriverState, NodeEntry, ProcessView, Status};
use grusmi_abi::{
    Confidentiality, CoreProperties, DriverClass, FileFence, HostReport, Isolation, LaunchFailure,
    Layer, NodeManifest, ProbeResult,
};
use grusmi_cli::Mode;
use grusmi_cli::doctor::{
    Check, Health, commands, configuration, daemon, detour, disk, isolation, mode, needs_a_fence,
    nodes, other_daemon, planned_nodes, programs, secrets, service, sockets,
};
use grusmi_cli::doctor::{DaemonState, NodeState};

fn report() -> ConfigReport {
    ConfigReport {
        nodes: Vec::new(),
        secrets: Vec::new(),
        shared_folders: Vec::new(),
    }
}

fn health(checks: &[Check]) -> Vec<Health> {
    checks.iter().map(|check| check.status).collect()
}

fn fix(check: &Check) -> &str {
    check.fix.as_deref().unwrap_or_default()
}

const CONFIG: &str = "/home/ana/.config/grusmi/daemon.toml";

#[test]
fn the_configuration_is_missing_valid_or_broken() {
    let path = Path::new(CONFIG);
    let missing = configuration(path, false, &Ok(report()));
    assert_eq!(missing.status, Health::Warn);
    assert!(fix(&missing).contains("grusmi daemon start"));
    assert_eq!(configuration(path, true, &Ok(report())).status, Health::Ok);
    let broken = configuration(path, true, &Err("multiprogramming is 0".to_owned()));
    assert_eq!(broken.status, Health::Fail);
    assert!(broken.detail.contains("multiprogramming is 0"));
    assert!(fix(&broken).contains(CONFIG));
}

#[test]
fn a_socket_path_may_have_107_bytes_and_no_more() {
    let path = |length: usize| PathBuf::from(format!("/{}", "x".repeat(length - 1)));
    let (fits, over) = (path(107), path(108));
    let checks = sockets(&[&fits, &over]);
    assert_eq!(health(&checks), [Health::Ok, Health::Fail]);
    assert!(
        checks[1].detail.contains("108 bytes"),
        "{}",
        checks[1].detail
    );
    assert!(fix(&checks[1]).contains("XDG_RUNTIME_DIR"));
}

#[test]
fn the_daemon_runs_is_stopped_refuses_or_hangs() {
    let program = Some(Path::new("/usr/bin/grusmid"));
    let check = |state: &DaemonState| daemon(state, program);
    assert_eq!(
        check(&DaemonState::Running { taint: Vec::new() }).status,
        Health::Ok
    );
    let tainted = check(&DaemonState::Running {
        taint: vec!["permissive".to_owned()],
    });
    assert_eq!(tainted.status, Health::Warn);
    assert!(tainted.detail.contains("permissive"));
    let stopped = check(&DaemonState::Stopped);
    assert_eq!(stopped.status, Health::Warn);
    assert!(fix(&stopped).contains("grusmi daemon start"));
    assert_eq!(check(&DaemonState::Denied).status, Health::Fail);
    assert_eq!(check(&DaemonState::Silent).status, Health::Fail);
    assert_eq!(daemon(&DaemonState::Stopped, None).status, Health::Fail);
}

#[test]
fn secrets_are_named_and_a_missing_one_says_where_to_look() {
    let checks = secrets(
        &[
            SecretReport {
                name: "key".to_owned(),
                available: true,
                credential: None,
            },
            SecretReport {
                name: "token".to_owned(),
                available: false,
                credential: None,
            },
        ],
        Path::new(CONFIG),
    );
    assert_eq!(health(&checks), [Health::Ok, Health::Warn]);
    assert_eq!(checks[0].name, "secret key");
    assert!(fix(&checks[1]).contains("[secrets.token]"));
}

fn node(name: &str) -> NodeState {
    NodeState {
        name: name.to_owned(),
        state: Status::Approved,
        degraded: None,
        online: None,
        process: None,
        is_fenced: true,
        rules: Vec::new(),
    }
}

fn process(state: DriverState, reason: Option<&str>) -> Option<ProcessView> {
    Some(ProcessView {
        state,
        generation: 2,
        pid: None,
        fence: None,
        reason: reason.map(str::to_owned),
    })
}

#[test]
fn a_node_is_judged_by_the_process_of_its_driver() {
    let with = |state, reason, online| NodeState {
        online: Some(online),
        process: process(state, reason),
        ..node("cloud")
    };
    for (node, status, detail) in [
        (
            with(DriverState::Idle, None, true),
            Health::Ok,
            "approved, starts on first use",
        ),
        (
            with(DriverState::Ready, None, true),
            Health::Ok,
            "approved, online",
        ),
        (
            with(DriverState::Waiting, Some("killed by signal 9"), true),
            Health::Warn,
            "its driver starts again on the next use: killed by signal 9",
        ),
        (
            with(DriverState::Degraded, Some("file system: no fence"), false),
            Health::Fail,
            "degraded: file system: no fence",
        ),
    ] {
        let check = nodes(&[node]).remove(0);
        assert_eq!((check.status, check.detail.as_str()), (status, detail));
        assert_eq!(check.fix.is_some(), status != Health::Ok);
    }
}

#[test]
fn a_degraded_node_gives_the_command_that_repairs_it() {
    for (reason, expected) in [
        (
            "driver \"openai\" is not installed: grusmi driver install <folder>",
            "grusmi driver install <folder>",
        ),
        (
            "driver \"openai\" is waiting for approval: grusmi driver approve openai",
            "grusmi driver approve openai",
        ),
        (
            "add network = [\"ollama.lan:11434/private\"] and approve the node again",
            "write that line in the file of the node, then grusmi node add <file>",
        ),
        ("no key", "correct the cause and restart the daemon"),
    ] {
        let degraded = NodeState {
            degraded: Some(reason.to_owned()),
            ..node("cloud")
        };
        let checks = nodes(&[degraded]);
        assert_eq!(health(&checks), [Health::Fail]);
        assert_eq!(fix(&checks[0]), expected);
    }
}

#[test]
fn a_degraded_node_is_a_failure_even_when_a_change_of_it_waits() {
    let changed = NodeState {
        state: Status::Pending,
        online: Some(false),
        process: process(DriverState::Degraded, Some("no key")),
        ..node("cloud")
    };
    let check = nodes(&[changed]).remove(0);
    assert_eq!(check.status, Health::Fail);
    assert_eq!(check.detail, "degraded: no key");
}

#[test]
fn nodes_are_judged_by_state_health_and_connection() {
    let checks = nodes(&[
        node("files"),
        NodeState {
            online: Some(true),
            ..node("cloud")
        },
        NodeState {
            online: Some(false),
            ..node("local")
        },
        NodeState {
            state: Status::Pending,
            ..node("new")
        },
        NodeState {
            degraded: Some("no key".to_owned()),
            ..node("broken")
        },
    ]);
    assert_eq!(
        health(&checks),
        [
            Health::Ok,
            Health::Ok,
            Health::Warn,
            Health::Warn,
            Health::Fail
        ]
    );
    assert!(fix(&checks[3]).contains("grusmi inbox"));
    assert!(checks[4].detail.contains("no key"));
    let without_model = nodes(&[node("files")]);
    let last = without_model.last().unwrap();
    assert_eq!(last.status, Health::Warn);
    assert!(last.detail.contains("no model"), "{}", last.detail);
}

#[test]
fn without_a_daemon_the_nodes_of_the_configuration_are_checked() {
    let checks = planned_nodes(&[
        NodeReport {
            name: "files".to_owned(),
            driver: "files".to_owned(),
            problem: Some("cannot use `/nope`".to_owned()),
            isolation: Isolation::Full,
        },
        NodeReport {
            name: "local".to_owned(),
            driver: "openai".to_owned(),
            problem: None,
            isolation: Isolation::Full,
        },
    ]);
    assert_eq!(health(&checks), [Health::Fail, Health::Ok]);
    assert!(checks[0].detail.contains("/nope"));
}

#[test]
fn an_old_program_is_named_with_its_way_out() {
    let old = "program notes was compiled with format 1; reinstall it";
    let checks = programs(&[("notes".to_owned(), old.to_owned())]);
    assert_eq!(health(&checks), [Health::Warn]);
    assert!(checks[0].detail.contains("format 1"));
    assert!(fix(&checks[0]).contains("grusmi program install"));
    assert_eq!(health(&programs(&[])), [Health::Ok]);
}

#[test]
fn the_disk_warns_under_a_gigabyte_and_fails_under_a_hundred_megabytes() {
    let state = Path::new("/state");
    let check = |free| disk(state, Some(free)).status;
    assert_eq!(check(5_000_000_000), Health::Ok);
    assert_eq!(check(999_999_999), Health::Warn);
    assert_eq!(check(99_999_999), Health::Fail);
    assert_eq!(disk(state, None).status, Health::Warn);
}

const LANDLOCK: ProbeResult = ProbeResult::Works {
    fence: FileFence::Landlock { abi: 4 },
};
const NAMESPACE: ProbeResult = ProbeResult::Works {
    fence: FileFence::MountNamespace,
};

fn fails(layer: Layer, reason: &str) -> ProbeResult {
    ProbeResult::Fails(LaunchFailure {
        layer,
        reason: reason.to_owned(),
    })
}

fn measured(landlock: ProbeResult, mount_namespace: ProbeResult) -> [Check; 2] {
    let report = HostReport {
        landlock,
        mount_namespace,
    };
    let checks = isolation(&Ok(report), false);
    checks.try_into().unwrap()
}

fn without_landlock() -> ProbeResult {
    fails(
        Layer::Filesystem,
        "landlock: Operation not supported (os error 95)",
    )
}

fn without_namespace() -> ProbeResult {
    fails(
        Layer::Filesystem,
        "mount namespace: cannot create: Operation not permitted (os error 1)",
    )
}

#[test]
fn one_file_fence_is_enough() {
    for (landlock, namespace, files) in [
        (LANDLOCK, NAMESPACE, "landlock (abi 4), mount namespace"),
        (LANDLOCK, without_namespace(), "landlock (abi 4)"),
        (without_landlock(), NAMESPACE, "mount namespace"),
    ] {
        let [layers, fence] = measured(landlock, namespace);
        assert_eq!(layers.name, "isolation");
        assert_eq!(layers.status, Health::Ok);
        assert_eq!(layers.detail, "sealed memory, system calls, limits");
        assert_eq!(fence.name, "isolation files");
        assert_eq!(fence.status, Health::Ok);
        assert_eq!(fence.detail, files);
    }
}

#[test]
fn a_host_without_a_file_fence_says_how_to_get_either() {
    let [layers, files] = measured(without_landlock(), without_namespace());
    assert_eq!(files.status, Health::Warn);
    assert!(files.detail.contains("os error 95"), "{}", files.detail);
    assert!(files.detail.contains("os error 1)"), "{}", files.detail);
    assert!(fix(&files).contains("add landlock to lsm= in the kernel command line"));
    assert!(fix(&files).contains("allow unprivileged user namespaces, or enable landlock"));
    assert_eq!(layers.status, Health::Warn);
    assert!(layers.detail.contains("not reached"), "{}", layers.detail);
}

#[test]
fn a_missing_fence_is_a_failure_when_a_driver_needs_it() {
    let report = Ok(HostReport {
        landlock: without_landlock(),
        mount_namespace: without_namespace(),
    });
    assert_eq!(health(&isolation(&report, true)), [Health::Fail; 2]);
    assert_eq!(health(&isolation(&report, false)), [Health::Warn; 2]);
    let one = Ok(HostReport {
        landlock: LANDLOCK,
        mount_namespace: without_namespace(),
    });
    assert_eq!(health(&isolation(&one, true)), [Health::Ok; 2]);
}

fn manifest(isolation: Isolation) -> NodeManifest {
    NodeManifest {
        name: "cloud".to_owned(),
        driver: "openai".to_owned(),
        class: DriverClass::Core,
        max_confidentiality: Confidentiality::Public,
        settings: BTreeMap::new(),
        secrets: Vec::new(),
        network: Vec::new(),
        paths: Vec::new(),
        commit: Vec::new(),
        isolation,
        core: Some(CoreProperties::default()),
        server_box: None,
        session: None,
        signed_in: None,
        ops: Vec::new(),
    }
}

fn entry(latest: Isolation, state: Status, approved: Option<Isolation>) -> NodeEntry {
    let approved = approved.map(manifest);
    NodeEntry {
        digest: manifest(latest).digest(),
        manifest: manifest(latest),
        state,
        approved_digest: approved.as_ref().map(NodeManifest::digest),
        approved,
        origin: Channel::Grusmi,
        degraded: None,
        process: None,
    }
}

#[test]
fn the_version_in_use_decides_if_a_node_needs_the_fence() {
    let (full, none) = (Isolation::Full, Isolation::WithoutFilesystem);
    let needs = |entry, revoked: &[String]| needs_a_fence(&[NodeState::of(entry, None, revoked)]);
    for (latest, state, approved, expected) in [
        (full, Status::Approved, Some(full), true),
        (none, Status::Approved, Some(none), false),
        (full, Status::Pending, None, false),
        (full, Status::Pending, Some(none), false),
        (none, Status::Pending, Some(full), true),
        (none, Status::Revoked, Some(full), true),
    ] {
        let entry = entry(latest, state, approved);
        assert_eq!(
            needs(entry, &[]),
            expected,
            "{latest:?} {state:?} {approved:?}"
        );
    }
    let revoked = [manifest(full).digest()];
    assert!(!needs(entry(none, Status::Pending, Some(full)), &revoked));
    let running = NodeEntry {
        process: process(DriverState::Ready, None),
        ..entry(full, Status::Pending, None)
    };
    assert!(needs(running, &[]));
}

#[test]
fn a_layer_that_fails_before_the_files_is_named_with_its_correction() {
    for (layer, reason, correction) in [
        (
            Layer::ExecutableMemory,
            "memfd_create: Permission denied (os error 13)",
            "set vm.memfd_noexec to 0 or 1",
        ),
        (
            Layer::Protocol,
            "cannot start the launcher /bin/grusmi-launcher: No such file or directory (os error 2)",
            "install grusmi-launcher next to grusmid",
        ),
        (
            Layer::ExecutableMemory,
            "the driver must be statically linked, and this binary asks for a dynamic loader",
            "musl",
        ),
        (
            Layer::Syscalls,
            "the driver created a socket",
            "--check-host",
        ),
    ] {
        let [layers, files] = measured(fails(layer, reason), fails(layer, reason));
        for check in [&layers, &files] {
            assert_eq!(check.status, Health::Warn);
            assert!(fix(check).contains(correction), "{check:?}");
        }
        assert!(layers.detail.contains(reason), "{}", layers.detail);
        assert!(files.detail.contains("not measured"), "{}", files.detail);
    }
}

#[test]
fn a_host_that_cannot_be_measured_is_a_warning() {
    let checks = isolation(&Err("unknown method `isolation`".to_owned()), true);
    assert_eq!(health(&checks), [Health::Warn]);
    assert!(checks[0].detail.contains("unknown method"));
    assert!(checks[0].fix.is_some());
}

#[test]
fn doctor_explains_the_limit_of_the_user_mode() {
    let own = mode(Mode::User, 1000, Some(1000), None);
    assert_eq!(own.status, Health::Ok);
    assert_eq!(
        own.detail,
        "this daemon runs as you (uid 1000): any process of yours, an agent included, can approve and control it"
    );
    assert_eq!(
        fix(&own),
        "to separate them, run grusmi daemon system-files --out <dir>, and start agents with another uid"
    );
    let stopped = mode(Mode::User, 1000, None, None);
    assert_eq!(stopped.detail, own.detail);
    let theirs = mode(Mode::User, 0, Some(1000), None);
    assert!(theirs.detail.contains("runs as uid 1000:"), "{theirs:?}");
}

#[test]
fn doctor_names_the_operators_of_the_system_mode() {
    let operators = |uids: &[u32], group: Option<&str>| OperatorsReport {
        uids: uids.to_vec(),
        group: group.map(str::to_owned),
    };
    let detail = |report| mode(Mode::System, 1000, Some(990), Some(&report)).detail;
    assert_eq!(
        detail(operators(&[], Some("grusmi-operators"))),
        "the daemon runs as uid 990; operators: group grusmi-operators"
    );
    assert_eq!(
        detail(operators(&[1000, 1001], Some("staff"))),
        "the daemon runs as uid 990; operators: group staff, uid 1000, uid 1001"
    );
    let refused = mode(Mode::System, 1002, None, None);
    assert_eq!(refused.status, Health::Ok);
    assert!(refused.detail.contains("its own user"), "{refused:?}");
}

#[test]
fn doctor_warns_about_two_daemons() {
    let check = other_daemon(
        Path::new("/run/user/1000/grusmi/grusmi.sock"),
        Path::new("/run/grusmi/grusmi.sock"),
    );
    assert_eq!(check.status, Health::Warn);
    assert!(check.detail.contains("/run/user/1000/grusmi/grusmi.sock"));
    assert!(check.detail.contains("/run/grusmi/grusmi.sock"));
    assert!(fix(&check).contains("GRUSMI_SOCKET"));
}

#[test]
fn the_service_is_managed_with_systemctl() {
    let running = service(&DaemonState::Running { taint: Vec::new() });
    assert_eq!(running.status, Health::Ok);
    let stopped = service(&DaemonState::Stopped);
    assert_eq!(stopped.status, Health::Fail);
    assert_eq!(fix(&stopped), "sudo systemctl start grusmid");
    assert!(fix(&service(&DaemonState::Silent)).contains("journalctl -u grusmid"));
    assert!(fix(&service(&DaemonState::Denied)).contains("log in again"));
}

#[test]
fn a_folder_the_daemon_cannot_see_repeats_the_correction() {
    let mut hidden = node("notes");
    hidden.degraded = Some(
        "the folder /home/ana/notes is not visible to grusmid (uid 990); share it with: grusmi daemon share"
            .to_owned(),
    );
    let checks = nodes(&[hidden]);
    assert_eq!(checks[0].status, Health::Fail);
    assert_eq!(
        fix(&checks[0]),
        "grusmi daemon share <folder> --name notes --out <dir>"
    );
}

const NO_USERS: &str = "podman image exists failed: running `/usr/bin/newuidmap 9 0 1000 1`: newuidmap: write to uid_map failed: Operation not permitted";

fn commands_report(has_image: bool, boxes: Option<BoxTrial>) -> Result<CommandsReport, String> {
    Ok(CommandsReport {
        commands: vec![CommandReport {
            name: "compare".to_owned(),
            image: "0123456789ab".to_owned(),
            has_image,
        }],
        boxes,
    })
}

#[test]
fn a_command_is_ready_when_its_image_is_here_and_a_box_starts() {
    let checks = commands(&commands_report(true, Some(BoxTrial::Works)), Mode::User);
    assert_eq!(health(&checks), [Health::Ok, Health::Ok]);
    assert_eq!(
        (checks[0].name.as_str(), checks[0].detail.as_str()),
        ("command compare", "its image 0123456789ab is here")
    );
    assert_eq!(
        (checks[1].name.as_str(), checks[1].detail.as_str()),
        ("boxes", "one started")
    );
}

#[test]
fn a_command_without_its_image_is_named() {
    let checks = commands(&commands_report(false, None), Mode::User);
    assert_eq!(health(&checks), [Health::Fail]);
    assert_eq!(
        checks[0].detail,
        "not available: its image 0123456789ab is not on this machine"
    );
    assert_eq!(
        fix(&checks[0]),
        "build or load that image, or write another id in [commands.compare] and restart the daemon"
    );
}

#[test]
fn a_service_that_cannot_start_boxes_says_who_can() {
    let failing = |reason: &str| {
        Ok(CommandsReport {
            commands: Vec::new(),
            boxes: Some(BoxTrial::Fails(reason.to_owned())),
        })
    };
    let service = commands(&failing(NO_USERS), Mode::System);
    assert_eq!(health(&service), [Health::Fail]);
    assert_eq!(
        service[0].detail,
        "the system service cannot start boxes: it runs with NoNewPrivileges, which stops newuidmap"
    );
    assert_eq!(
        fix(&service[0]),
        "use a daemon of your own for the programs that run commands: grusmi daemon start"
    );
    let own = commands(&failing(NO_USERS), Mode::User);
    assert_eq!(own[0].detail, format!("none starts: {NO_USERS}"));
    assert_eq!(
        fix(&own[0]),
        "run podman info as the user of the daemon, then restart it; podman in [boxes] names the program"
    );
    let missing = commands(&failing("`podman` not found"), Mode::System);
    assert_eq!(missing[0].detail, "none starts: `podman` not found");
}

#[test]
fn commands_that_cannot_be_asked_for_are_a_warning() {
    let checks = commands(&Err("the daemon does not answer".to_owned()), Mode::User);
    assert_eq!(health(&checks), [Health::Warn]);
    assert_eq!(
        checks[0].detail,
        "cannot be measured: the daemon does not answer"
    );
}

#[test]
fn boxes_with_every_place_taken_are_not_a_failure() {
    let checks = commands(&commands_report(true, Some(BoxTrial::Busy)), Mode::User);
    let boxes = checks.iter().find(|check| check.name == "boxes").unwrap();
    assert_eq!(boxes.status, Health::Ok);
    assert_eq!(
        boxes.detail,
        "not tried: every place of at_once is running a command"
    );
}

#[test]
fn a_name_that_this_machine_sends_to_a_private_address_is_told_with_its_fix() {
    let rules = ["api.example.com:443", "files.example.com:443"];
    let cloud = NodeState {
        rules: rules.map(|rule| rule.parse().unwrap()).into(),
        ..node("cloud")
    };
    let detoured = |name: &str| match name {
        "api.example.com" => vec!["192.168.1.7".parse().unwrap()],
        _ => vec!["93.184.215.14".parse().unwrap()],
    };
    let check = detour(&cloud, &detoured).unwrap();
    assert_eq!(check.status, Health::Warn);
    assert_eq!(
        check.detail,
        "api.example.com resolves here to 192.168.1.7, a private address that the node does not allow"
    );
    assert!(
        fix(&check)
            .contains(r#"network = ["api.example.com:443/private", "files.example.com:443"]"#),
        "{}",
        fix(&check)
    );
}

#[test]
fn a_public_an_unknown_or_an_allowed_name_is_no_detour() {
    let with = |rule: &str| NodeState {
        rules: vec![rule.parse().unwrap()],
        ..node("cloud")
    };
    let answers = |addresses: &'static [&'static str]| {
        move |_: &str| addresses.iter().map(|text| text.parse().unwrap()).collect()
    };
    let plain = with("api.example.com:443");
    assert_eq!(detour(&plain, &answers(&["93.184.215.14"])), None);
    assert_eq!(
        detour(&plain, &answers(&["10.0.0.1", "93.184.215.14"])),
        None
    );
    assert_eq!(detour(&plain, &answers(&[])), None);
    let allowed = with("api.example.com:443/private");
    assert_eq!(detour(&allowed, &answers(&["10.0.0.1"])), None);
    assert_eq!(
        detour(&with("localhost:80"), &answers(&["127.0.0.1"])),
        None
    );
}
