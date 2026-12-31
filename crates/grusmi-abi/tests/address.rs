use std::net::{IpAddr, Ipv6Addr};

use grusmi_abi::network::{is_public, is_routable};

fn address(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn assert_private(text: &str) {
    assert!(!is_public(address(text)), "{text} is not public");
}

fn assert_public(text: &str) {
    assert!(is_public(address(text)), "{text} is public");
}

#[test]
fn every_reserved_range_is_not_public() {
    let ranges = [
        ("0.0.0.0", "0.255.255.255", None, Some("1.0.0.0")),
        (
            "10.0.0.0",
            "10.255.255.255",
            Some("9.255.255.255"),
            Some("11.0.0.0"),
        ),
        (
            "100.64.0.0",
            "100.127.255.255",
            Some("100.63.255.255"),
            Some("100.128.0.0"),
        ),
        (
            "127.0.0.0",
            "127.255.255.255",
            Some("126.255.255.255"),
            Some("128.0.0.0"),
        ),
        (
            "169.254.0.0",
            "169.254.255.255",
            Some("169.253.255.255"),
            Some("169.255.0.0"),
        ),
        (
            "172.16.0.0",
            "172.31.255.255",
            Some("172.15.255.255"),
            Some("172.32.0.0"),
        ),
        (
            "192.0.0.0",
            "192.0.0.255",
            Some("191.255.255.255"),
            Some("192.0.1.0"),
        ),
        (
            "192.0.2.0",
            "192.0.2.255",
            Some("192.0.1.255"),
            Some("192.0.3.0"),
        ),
        (
            "192.88.99.0",
            "192.88.99.255",
            Some("192.88.98.255"),
            Some("192.88.100.0"),
        ),
        (
            "192.168.0.0",
            "192.168.255.255",
            Some("192.167.255.255"),
            Some("192.169.0.0"),
        ),
        (
            "198.18.0.0",
            "198.19.255.255",
            Some("198.17.255.255"),
            Some("198.20.0.0"),
        ),
        (
            "198.51.100.0",
            "198.51.100.255",
            Some("198.51.99.255"),
            Some("198.51.101.0"),
        ),
        (
            "203.0.113.0",
            "203.0.113.255",
            Some("203.0.112.255"),
            Some("203.0.114.0"),
        ),
        (
            "224.0.0.0",
            "255.255.255.255",
            Some("223.255.255.255"),
            None,
        ),
        (
            "::",
            "1fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            None,
            Some("2000::"),
        ),
        (
            "2001::",
            "2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff",
            Some("2000:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            Some("2001:200::"),
        ),
        (
            "2001:db8::",
            "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff",
            Some("2001:db7:ffff:ffff:ffff:ffff:ffff:ffff"),
            Some("2001:db9::"),
        ),
        (
            "3fff::",
            "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff",
            Some("3ffe:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            Some("3fff:1000::"),
        ),
        (
            "4000::",
            "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            Some("3fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            None,
        ),
    ];
    for (first, last, before, after) in ranges {
        assert_private(first);
        assert_private(last);
        before.into_iter().chain(after).for_each(assert_public);
    }
    for text in ["240.0.0.0", "::1", "fc00::1", "fe80::1", "ff02::1"] {
        assert_private(text);
    }
}

#[test]
fn embedded_addresses_are_judged_by_their_ipv4() {
    let embeddings: [fn([u8; 4]) -> Ipv6Addr; 3] = [
        |[a, b, c, d]| Ipv6Addr::from([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, a, b, c, d]),
        |[a, b, c, d]| Ipv6Addr::from([0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0, a, b, c, d]),
        |[a, b, c, d]| Ipv6Addr::from([0x20, 0x02, a, b, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
    ];
    for embed in embeddings {
        for private in [[127, 0, 0, 1], [10, 0, 0, 1], [169, 254, 169, 254]] {
            assert_private(&embed(private).to_string());
        }
        assert_public(&embed([8, 8, 8, 8]).to_string());
    }
    assert_private("64:ff9b::7f00:1");
    assert_private("64:ff9b:1::808:808");
    assert_private("::127.0.0.1");
    assert_private("::8.8.8.8");
}

#[test]
fn a_private_network_is_routable() {
    for text in [
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.7",
        "100.64.0.1",
        "fd12:3456::1",
        "fc00::1",
        "::ffff:10.0.0.1",
        "64:ff9b::a00:1",
        "2002:a00:1::1",
        "8.8.8.8",
        "2606:4700::1111",
    ] {
        assert!(is_routable(address(text)), "{text} is routable");
    }
}

#[test]
fn what_only_this_host_can_see_is_never_routable() {
    for text in [
        "0.0.0.0",
        "0.1.2.3",
        "127.0.0.1",
        "127.9.9.9",
        "169.254.169.254",
        "169.254.170.2",
        "100.100.100.200",
        "168.63.129.16",
        "192.0.0.192",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.251",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::127.0.0.1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        "fd00:ec2::254",
        "fd00:ec2::23",
        "fd20:ce::254",
        "2001:db8::1",
        "2001::1",
        "100::1",
        "64:ff9b:1::a00:1",
        "::ffff:127.0.0.1",
        "::ffff:0.0.0.0",
        "::ffff:169.254.169.254",
        "::ffff:224.0.0.1",
        "64:ff9b::7f00:1",
        "64:ff9b::a9fe:a9fe",
        "64:ff9b::",
        "2002:7f00:1::1",
        "2002:a9fe:a9fe::1",
        "2002:e000:1::1",
    ] {
        assert!(!is_routable(address(text)), "{text} is not routable");
        assert_private(text);
    }
}

#[test]
fn a_private_network_ends_where_it_should() {
    for text in ["172.15.255.255", "172.32.0.0", "100.63.255.255", "11.0.0.0"] {
        assert_public(text);
    }
    assert_private("fbff::1");
    assert!(!is_routable(address("fbff::1")));
    assert!(!is_routable(address("fe00::1")));
}
