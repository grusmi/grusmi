use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use grusmi_runtime::OperatorsFile;
use grusmid::{Accounts, Doorway, Operators, Refusals, SocketAccess, bind, members};
use tempfile::TempDir;

const GROUP: &str = "root:x:0:\nana:x:21001:\ngrusmi-operators:x:970:ana,ghost\nbroken\n";
const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\nana:x:21001:21001::/home/ana:/bin/sh\nbea:x:21003:970::/home/bea:/bin/sh\nagent:x:21002:21002::/home/agent:/bin/sh\nbroken:x\nodd:x:+7:970::/:/bin/sh\n";

fn accounts(dir: &Path) -> Accounts {
    let accounts = Accounts {
        group: dir.join("group"),
        passwd: dir.join("passwd"),
    };
    fs::write(&accounts.group, GROUP).unwrap();
    fs::write(&accounts.passwd, PASSWD).unwrap();
    accounts
}

fn file(uids: &[u32], group: Option<&str>) -> OperatorsFile {
    OperatorsFile {
        uids: uids.to_vec(),
        group: group.map(str::to_owned),
    }
}

fn own_ids() -> (u32, u32) {
    let metadata = fs::metadata("/proc/self").unwrap();
    (metadata.uid(), metadata.gid())
}

#[test]
fn members_joins_listed_and_primary_users() {
    let found = members(GROUP, PASSWD, "grusmi-operators").unwrap();
    assert_eq!(found.into_iter().collect::<Vec<_>>(), [21001, 21003]);
    let nobody = members("empty:x:971:\n", ":x:21009:21009::/:/bin/sh\n", "empty");
    assert_eq!(nobody, Some(BTreeSet::new()));
    assert_eq!(members(GROUP, PASSWD, "missing"), None);
    assert_eq!(members(GROUP, PASSWD, "broken"), None);
}

#[test]
fn a_missing_group_stops_the_start() {
    let dir = TempDir::new().unwrap();
    let error = Operators::listed(&file(&[21001], Some("missing")), accounts(dir.path()))
        .err()
        .unwrap();
    assert!(error.contains("`missing`"), "{error}");
    let nowhere = Accounts {
        group: dir.path().join("nowhere"),
        passwd: dir.path().join("passwd"),
    };
    let error = Operators::listed(&file(&[], Some("grusmi-operators")), nowhere)
        .err()
        .unwrap();
    assert!(error.contains("nowhere"), "{error}");
}

#[test]
fn root_is_always_admitted() {
    let dir = TempDir::new().unwrap();
    let listed = Operators::listed(&file(&[21001], None), accounts(dir.path())).unwrap();
    assert!(listed.admits(0));
    assert!(Operators::own(1000).admits(0));
}

#[test]
fn the_uid_of_the_daemon_is_not_an_operator_when_there_is_a_list() {
    let dir = TempDir::new().unwrap();
    let (uid, _) = own_ids();
    let listed = Operators::listed(&file(&[uid + 1], None), accounts(dir.path())).unwrap();
    assert!(!listed.admits(uid));
    assert!(listed.admits(uid + 1));
    let own = Operators::own(uid);
    assert!(own.admits(uid));
    assert!(!own.admits(uid + 1));
}

#[test]
fn the_uid_of_the_daemon_is_not_an_operator_through_the_group() {
    let dir = TempDir::new().unwrap();
    let accounts = accounts(dir.path());
    let (uid, _) = own_ids();
    fs::write(&accounts.group, "grusmi-operators:x:970:grusmi,ana\n").unwrap();
    fs::write(
        &accounts.passwd,
        format!("grusmi:x:{uid}:990::/:/bin/sh\nana:x:21001:21001::/:/bin/sh\n"),
    )
    .unwrap();
    let group = Operators::listed(&file(&[], Some("grusmi-operators")), accounts.clone()).unwrap();
    assert!(!group.admits(uid));
    assert!(group.admits(21001) || uid == 21001);
    let named = Operators::listed(&file(&[uid], Some("grusmi-operators")), accounts).unwrap();
    assert!(named.admits(uid));
}

#[test]
fn a_uid_that_cannot_be_translated_is_never_an_operator() {
    let dir = TempDir::new().unwrap();
    let accounts = accounts(dir.path());
    fs::write(&accounts.group, "grusmi-operators:x:970:nobody\n").unwrap();
    fs::write(
        &accounts.passwd,
        "nobody:x:65534:65534::/:/sbin/nologin\nodd:x:4294967295:970::/:/bin/sh\n",
    )
    .unwrap();
    let listed = Operators::listed(&file(&[65_534], Some("grusmi-operators")), accounts).unwrap();
    assert!(!listed.admits(65_534));
    assert!(!listed.admits(u32::MAX));
    assert!(!Operators::own(65_534).admits(65_534));
}

#[test]
fn removing_a_member_applies_to_the_next_connection() {
    let dir = TempDir::new().unwrap();
    let accounts = accounts(dir.path());
    let group = accounts.group.clone();
    let listed = Operators::listed(&file(&[], Some("grusmi-operators")), accounts).unwrap();
    assert!(listed.admits(21001) && listed.admits(21003));
    fs::write(&group, "grusmi-operators:x:970:\n").unwrap();
    assert!(!listed.admits(21001));
    assert!(listed.admits(21003));
    let replaced = dir.path().join("replaced");
    fs::write(&replaced, "grusmi-operators:x:971:\n").unwrap();
    fs::rename(replaced, group).unwrap();
    assert!(!listed.admits(21003));
}

#[test]
fn operators_are_expected_before_their_first_connection() {
    let dir = TempDir::new().unwrap();
    let accounts = accounts(dir.path());
    let group = accounts.group.clone();
    let listed = Operators::listed(&file(&[21005], Some("grusmi-operators")), accounts).unwrap();
    assert!(
        [0, 21001, 21003, 21005]
            .iter()
            .all(|uid| listed.expects(*uid))
    );
    assert!(!listed.expects(21002));
    assert!(!listed.expects(65_534));
    fs::write(&group, "grusmi-operators:x:970:agent\n").unwrap();
    assert!(!listed.admits(21001));
    assert!(!listed.expects(21001));
    assert!(listed.expects(21002));
}

#[test]
fn strangers_cannot_fill_the_place_where_operators_wait() {
    let dir = TempDir::new().unwrap();
    let accounts = accounts(dir.path());
    let listed = Operators::listed(&file(&[], Some("grusmi-operators")), accounts).unwrap();
    let doorway = Doorway::new(Arc::new(listed));
    let strangers: Vec<_> = (5000..)
        .map_while(|uid| {
            let seats: Vec<_> = std::iter::from_fn(|| doorway.enter(uid)).collect();
            (!seats.is_empty()).then_some(seats)
        })
        .collect();
    assert!(!strangers.is_empty());
    assert!(doorway.enter(21002).is_none());
    assert!(doorway.enter(21001).is_some());
    drop(strangers);
    assert!(doorway.enter(21002).is_some());
}

#[test]
fn an_unreadable_group_file_admits_only_the_listed_uids() {
    let dir = TempDir::new().unwrap();
    let accounts = accounts(dir.path());
    let group = accounts.group.clone();
    let listed = Operators::listed(&file(&[21005], Some("grusmi-operators")), accounts).unwrap();
    fs::remove_file(group).unwrap();
    assert!(listed.admits(0) && listed.admits(21005));
    assert!(!listed.admits(21001) && !listed.admits(21003));
}

#[tokio::test]
async fn the_socket_mode_follows_the_configuration() {
    let dir = TempDir::new().unwrap();
    let accounts = || accounts(dir.path());
    let own = Operators::own(1000);
    let group = Operators::listed(&file(&[], Some("grusmi-operators")), accounts()).unwrap();
    let both = Operators::listed(&file(&[21001], Some("grusmi-operators")), accounts()).unwrap();
    let access = |mode, gid| SocketAccess { mode, gid };
    assert_eq!(own.socket(), access(0o600, None));
    assert_eq!(group.socket(), access(0o660, Some(970)));
    assert_eq!(both.socket(), access(0o666, None));
    assert_eq!(own.api_socket(), access(0o600, None));
    assert_eq!(group.api_socket(), access(0o666, None));
    let (_, gid) = own_ids();
    for (name, wanted) in [
        ("own.sock", access(0o600, None)),
        ("group.sock", access(0o660, Some(gid))),
        ("all.sock", access(0o666, None)),
    ] {
        let socket = dir.path().join(name);
        let _listener = bind(&socket, wanted).await.unwrap();
        let metadata = fs::metadata(&socket).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, wanted.mode, "{name}");
    }
}

#[test]
fn a_refusal_is_noted_once_a_minute_for_each_uid() {
    let mut refusals = Refusals::default();
    let start = Instant::now();
    let after = |seconds| start + Duration::from_secs(seconds);
    assert!(refusals.is_due(21002, start));
    assert!(!refusals.is_due(21002, after(59)));
    assert!(refusals.is_due(21003, after(59)));
    assert!(refusals.is_due(21002, after(60)));
}
