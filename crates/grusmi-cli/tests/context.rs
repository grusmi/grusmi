use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::Parser;
use grusmi_abi::control::SYSTEM_SOCKET;
use grusmi_cli::{Cli, Display, Environment, ErrorCode, Reach, Size, discover, reach, socket_for};
use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, bind, connect, listen, socket_with,
};
use tempfile::TempDir;

fn environment() -> Environment {
    Environment {
        socket: None,
        runtime_dir: Some(PathBuf::from("/run/user/1000")),
        data_home: None,
        home: Some(PathBuf::from("/home/ana")),
        system_socket: Some(PathBuf::from(SYSTEM_SOCKET)),
        ..Environment::default()
    }
}

const SIZE: Size = Size {
    width: 120,
    height: 40,
};

const USER_SOCKET: &str = "/run/user/1000/grusmi/grusmi.sock";

fn never(_: &Path) -> Reach {
    Reach::Missing
}

fn always(_: &Path) -> Reach {
    Reach::Answers
}

fn reaches(user: Reach, system: Reach) -> impl Fn(&Path) -> Reach {
    move |path| {
        if path == Path::new(SYSTEM_SOCKET) {
            system
        } else {
            user
        }
    }
}

#[test]
fn the_flag_wins_over_everything() {
    let environment = Environment {
        socket: Some(PathBuf::from("/env.sock")),
        ..environment()
    };
    let found = discover(Some(PathBuf::from("/flag.sock")), &environment, always).unwrap();
    assert_eq!(found, PathBuf::from("/flag.sock"));
}

#[test]
fn grusmi_socket_wins_over_the_xdg_paths() {
    let environment = Environment {
        socket: Some(PathBuf::from("/env.sock")),
        ..environment()
    };
    let found = discover(None, &environment, always).unwrap();
    assert_eq!(found, PathBuf::from("/env.sock"));
}

#[test]
fn an_explicit_socket_is_used_even_if_missing() {
    let found = discover(Some(PathBuf::from("/flag.sock")), &environment(), never).unwrap();
    assert_eq!(found, PathBuf::from("/flag.sock"));
    let environment = Environment {
        socket: Some(PathBuf::from("/env.sock")),
        ..environment()
    };
    let found = discover(None, &environment, never).unwrap();
    assert_eq!(found, PathBuf::from("/env.sock"));
}

#[test]
fn the_runtime_dir_socket_comes_before_the_system_socket() {
    let found = discover(None, &environment(), always).unwrap();
    assert_eq!(found, PathBuf::from(USER_SOCKET));
}

#[test]
fn the_system_socket_is_the_last_resort() {
    let found = discover(
        None,
        &environment(),
        reaches(Reach::Missing, Reach::Answers),
    )
    .unwrap();
    assert_eq!(found, PathBuf::from(SYSTEM_SOCKET));
    assert_eq!(SYSTEM_SOCKET, "/run/grusmi/grusmi.sock");
}

#[test]
fn without_any_socket_the_failure_lists_what_was_tried() {
    let failure = discover(None, &environment(), never).unwrap_err();
    assert_eq!(failure.code, ErrorCode::NoDaemon);
    assert_eq!(failure.code.exit(), 4);
    assert!(failure.message.contains(USER_SOCKET), "{}", failure.message);
    assert!(
        failure.message.contains(SYSTEM_SOCKET),
        "{}",
        failure.message
    );
    assert!(
        failure
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("GRUSMI_SOCKET")),
        "{failure:?}"
    );
}

#[test]
fn the_display_follows_the_terminals_json_term_and_no_color() {
    let both = Display::new([true, true], false, Some("xterm"), None, SIZE);
    assert_eq!(
        both,
        Display {
            terminal: true,
            stdout: true,
            stderr: true,
            color: true,
            size: SIZE,
        }
    );
    let piped = Display::new([false, true], false, Some("xterm"), None, SIZE);
    assert!(!piped.stdout && piped.stderr && piped.color);
    let json = Display::new([true, true], true, Some("xterm"), None, SIZE);
    assert!(!json.stdout && !json.stderr && !json.color);
    let dumb = Display::new([true, true], false, Some("dumb"), None, SIZE);
    assert!(!dumb.stdout && !dumb.stderr && !dumb.color);
    assert!(dumb.terminal && !piped.terminal);
    let no_color = Display::new([true, true], false, Some("xterm"), Some("1"), SIZE);
    assert!(no_color.stdout && !no_color.color);
    let empty_no_color = Display::new([true, true], false, Some("xterm"), Some(""), SIZE);
    assert!(empty_no_color.color);
    assert_eq!(
        Display::default().size,
        Size {
            width: 80,
            height: 24
        }
    );
    assert!(!Display::default().stdout && !Display::default().color);
}

fn chosen(args: &[&str], flag: Option<&str>, environment: &Environment) -> PathBuf {
    let cli = Cli::try_parse_from(std::iter::once("grusmi").chain(args.iter().copied())).unwrap();
    socket_for(
        &cli.command,
        flag.map(PathBuf::from),
        environment,
        reaches(Reach::Missing, Reach::Answers),
    )
    .unwrap()
}

#[test]
fn starting_stopping_and_reading_the_log_never_pick_the_system_socket() {
    let named = Environment {
        socket: Some(PathBuf::from("/env.sock")),
        ..environment()
    };
    for command in ["start", "stop", "logs"] {
        let args = ["daemon", command];
        assert_eq!(
            chosen(&args, None, &environment()),
            PathBuf::from(USER_SOCKET),
            "{command}"
        );
        assert_eq!(chosen(&args, None, &named), PathBuf::from("/env.sock"));
        assert_eq!(
            chosen(&args, Some(SYSTEM_SOCKET), &named),
            PathBuf::from(SYSTEM_SOCKET)
        );
    }
    for args in [&["daemon", "status"][..], &["doctor"], &["ps"]] {
        assert_eq!(
            chosen(args, None, &environment()),
            PathBuf::from(SYSTEM_SOCKET),
            "{args:?}"
        );
    }
}

#[test]
fn a_dead_user_socket_does_not_hide_the_system_one() {
    let system = PathBuf::from(SYSTEM_SOCKET);
    for user in [Reach::Silent, Reach::Missing] {
        for reached in [Reach::Answers, Reach::Denied] {
            let found = discover(None, &environment(), reaches(user, reached));
            assert_eq!(found, Ok(system.clone()), "{user:?} {reached:?}");
        }
    }
    let failure =
        discover(None, &environment(), reaches(Reach::Silent, Reach::Silent)).unwrap_err();
    assert_eq!(failure.code, ErrorCode::NoDaemon);
}

#[test]
fn a_denied_socket_is_found_and_reported() {
    let found = discover(None, &environment(), reaches(Reach::Denied, Reach::Answers));
    assert_eq!(found, Ok(PathBuf::from(USER_SOCKET)));
}

#[test]
fn an_explicit_socket_never_falls_back() {
    let named = Environment {
        socket: Some(PathBuf::from("/env.sock")),
        ..environment()
    };
    let reachable = reaches(Reach::Silent, Reach::Answers);
    let found = discover(None, &named, &reachable);
    assert_eq!(found, Ok(PathBuf::from("/env.sock")));
    let found = discover(Some(PathBuf::from("/flag.sock")), &named, &reachable);
    assert_eq!(found, Ok(PathBuf::from("/flag.sock")));
}

#[test]
fn a_socket_answers_denies_is_silent_or_is_missing() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("a.sock");
    assert_eq!(reach(&socket), Reach::Missing);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    assert_eq!(reach(&socket), Reach::Answers);
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(reach(&socket), Reach::Denied);
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener);
    assert_eq!(reach(&socket), Reach::Silent);
}

#[test]
fn a_socket_with_a_full_queue_is_silent_and_does_not_block() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("a.sock");
    let address = SocketAddrUnix::new(&path).unwrap();
    let open = || {
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap()
    };
    let listener = open();
    bind(&listener, &address).unwrap();
    listen(&listener, 0).unwrap();
    let mut held = Vec::new();
    loop {
        let waiting = open();
        if connect(&waiting, &address).is_err() {
            break;
        }
        held.push(waiting);
    }
    let started = Instant::now();

    assert_eq!(reach(&path), Reach::Silent);

    assert!(started.elapsed() < Duration::from_secs(5));
}
