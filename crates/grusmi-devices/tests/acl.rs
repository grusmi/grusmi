use std::collections::BTreeMap;

use grusmi_devices::{Acl, Ids};

const ANA: Ids = Ids {
    uid: 1001,
    gid: 1001,
};
const DAEMON: Ids = Ids { uid: 990, gid: 990 };
const TEAM: u32 = 1500;

fn entries(list: &[(u32, u16)]) -> BTreeMap<u32, u16> {
    list.iter().copied().collect()
}

#[test]
fn an_acl_survives_its_bytes() {
    let acl = Acl {
        owner: 6,
        users: entries(&[(990, 6), (1001, 7)]),
        group: 4,
        groups: entries(&[(TEAM, 5)]),
        mask: Some(6),
        others: 0,
    };
    assert_eq!(Acl::from_bytes(&acl.to_bytes()).unwrap(), acl);
    let plain = Acl::from_mode(0o100_640);
    assert_eq!((plain.owner, plain.group, plain.others), (6, 4, 0));
    assert_eq!(plain.mask, None);
    for broken in [&b""[..], b"\x02\0", b"\x03\0\0\0", b"\x02\0\0\0\x01"] {
        assert!(Acl::from_bytes(broken).is_err(), "{broken:?}");
    }
}

#[test]
fn the_same_owner_keeps_the_same_acl() {
    let acl = Acl {
        users: entries(&[(4242, 6)]),
        mask: Some(0),
        ..Acl::from_mode(0o600)
    };
    assert_eq!(acl.clone().handed_over(ANA, ANA), acl);
}

#[test]
fn a_private_file_stays_private_and_editable_by_who_had_it() {
    let given = Acl::from_mode(0o600).handed_over(ANA, DAEMON);
    assert_eq!(given.users, entries(&[(1001, 6)]));
    assert_eq!(given.groups, entries(&[]));
    assert_eq!((given.owner, given.group, given.others), (6, 0, 0));
    assert_eq!(given.mask, Some(6));
}

#[test]
fn what_the_mask_took_away_does_not_come_back() {
    let shared = Acl {
        users: entries(&[(990, 6), (1002, 6)]),
        group: 5,
        mask: Some(0),
        ..Acl::from_mode(0o600)
    };
    let given = shared.handed_over(ANA, DAEMON);
    assert_eq!(given.users, entries(&[(1001, 6)]));
    assert_eq!(given.group, 0);
}

#[test]
fn the_group_of_the_folder_does_not_take_the_place_of_the_group_of_the_file() {
    let to = Ids {
        gid: TEAM,
        ..DAEMON
    };
    let given = Acl::from_mode(0o640).handed_over(ANA, to);
    assert_eq!(given.group, 0);
    assert_eq!(given.groups, entries(&[(1001, 4)]));
    let open = Acl::from_mode(0o604).handed_over(ANA, to);
    assert_eq!(open.group, 4);
    assert_eq!(open.groups, entries(&[(1001, 0)]));
}

#[test]
fn a_read_only_file_stays_read_only() {
    let given = Acl::from_mode(0o400).handed_over(ANA, DAEMON);
    assert_eq!(given.owner, 4);
    assert_eq!(given.users, entries(&[(1001, 4)]));
    assert_eq!(given.mask, Some(4));
}
