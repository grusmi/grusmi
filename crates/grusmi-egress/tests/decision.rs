use std::net::SocketAddr;

use grusmi_abi::network::{Host, NetworkRule};
use grusmi_egress::{Refusal, decide, reachable};

const METADATA: &str = "169.254.169.254:80";

fn rules(entries: &[&str]) -> Vec<NetworkRule> {
    entries.iter().map(|entry| entry.parse().unwrap()).collect()
}

fn host(text: &str) -> Host {
    Host::parse(text).unwrap()
}

fn addresses(entries: &[&str]) -> Vec<SocketAddr> {
    entries.iter().map(|entry| entry.parse().unwrap()).collect()
}

#[test]
fn a_listed_host_is_accepted_with_its_rule() {
    let rules = rules(&["a.test", "b.test:8080", "[::1]:80"]);
    assert_eq!(decide(&rules, &host("b.test"), 8080), Ok(&rules[1]));
    assert_eq!(decide(&rules, &host("B.TEST."), 8080), Ok(&rules[1]));
    assert_eq!(decide(&rules, &host("[0:0::1]"), 80), Ok(&rules[2]));
    assert_eq!(decide(&[], &host("a.test"), 443), Err(Refusal::NotListed));
}

#[test]
fn a_listed_host_on_another_port_is_refused() {
    let rules = rules(&["a.test"]);
    for port in [80, 444, 1] {
        assert_eq!(
            decide(&rules, &host("a.test"), port),
            Err(Refusal::NotListed)
        );
    }
}

#[test]
fn a_subdomain_is_not_its_domain() {
    let rules = rules(&["a.test"]);
    for other in ["x.a.test", "test", "a.test.evil.test", "xa.test"] {
        assert_eq!(
            decide(&rules, &host(other), 443),
            Err(Refusal::NotListed),
            "{other}"
        );
    }
}

#[test]
fn a_declared_private_destination_wins_over_its_public_twin() {
    for entries in [["a.test", "a.test/private"], ["a.test/private", "a.test"]] {
        assert!(
            decide(&rules(&entries), &host("a.test"), 443)
                .unwrap()
                .private
        );
    }
}

#[test]
fn mixed_answers_keep_only_the_public_ones() {
    let rule = &rules(&["a.test"])[0];
    let resolved = addresses(&[
        "10.0.0.1:443",
        "8.8.8.8:443",
        "[::1]:443",
        "[::ffff:127.0.0.1]:443",
        "[64:ff9b::7f00:1]:443",
        "[2606:4700::1111]:443",
        "1.1.1.1:443",
    ]);
    assert_eq!(
        reachable(rule, &resolved),
        Ok(addresses(&[
            "8.8.8.8:443",
            "[2606:4700::1111]:443",
            "1.1.1.1:443"
        ]))
    );
}

#[test]
fn only_private_answers_are_refused() {
    let rule = &rules(&["a.test"])[0];
    for private in ["127.0.0.1:443", "192.168.1.1:443", "[fe80::1]:443"] {
        assert_eq!(
            reachable(rule, &addresses(&[private])),
            Err(Refusal::Private)
        );
    }
    assert_eq!(reachable(rule, &[]), Err(Refusal::Unresolved));
}

#[test]
fn a_private_name_reaches_private_networks_and_public_addresses() {
    let rule = &rules(&["a.test/private"])[0];
    let resolved = addresses(&[
        "192.168.1.7:443",
        "8.8.8.8:443",
        "100.64.0.9:443",
        "[fd12::7]:443",
    ]);
    assert_eq!(reachable(rule, &resolved), Ok(resolved.clone()));
    assert_eq!(reachable(rule, &[]), Err(Refusal::Unresolved));
}

#[test]
fn a_private_name_never_reaches_what_needs_a_literal() {
    for special in [
        METADATA,
        "0.0.0.0:80",
        "127.0.0.1:80",
        "169.254.1.1:80",
        "224.0.0.251:80",
        "240.0.0.1:80",
        "[::]:80",
        "[::1]:80",
        "[fe80::1]:80",
        "[ff02::1]:80",
        "[fd00:ec2::254]:80",
        "[::ffff:127.0.0.1]:80",
        "[64:ff9b::a9fe:a9fe]:80",
        "[2002:7f00:1::]:80",
    ] {
        let resolved = addresses(&[special, "10.0.0.1:80"]);
        for entry in ["metadata.test:80", "metadata.test:80/private"] {
            let named = &rules(&[entry])[0];
            assert_eq!(
                reachable(named, &resolved[..1]),
                Err(Refusal::Private),
                "{entry} {special}"
            );
        }
        let named = &rules(&["metadata.test:80/private"])[0];
        assert_eq!(reachable(named, &resolved), Ok(resolved[1..].to_vec()));
    }
}

#[test]
fn localhost_is_loopback_and_nothing_else() {
    let rule = &rules(&["localhost:80"])[0];
    let resolved = addresses(&[
        METADATA,
        "127.0.0.1:80",
        "0.0.0.0:80",
        "10.0.0.1:80",
        "8.8.8.8:80",
        "[::1]:80",
        "[fd00:ec2::254]:80",
    ]);
    assert_eq!(
        reachable(rule, &resolved),
        Ok(addresses(&["127.0.0.1:80", "[::1]:80"]))
    );
    assert_eq!(
        reachable(rule, &addresses(&[METADATA])),
        Err(Refusal::Private)
    );
}

#[test]
fn a_literal_allows_exactly_its_address() {
    for literal in [
        METADATA,
        "0.0.0.0:80",
        "[fd00:ec2::254]:80",
        "127.0.0.1:80",
        "8.8.8.8:80",
    ] {
        let rule = &rules(&[literal])[0];
        let declared = addresses(&[literal]);
        assert_eq!(reachable(rule, &declared), Ok(declared.clone()));
        let others = addresses(&["127.0.0.2:80", "8.8.4.4:80", "[::1]:80", literal]);
        assert_eq!(reachable(rule, &others), Ok(declared));
        assert_eq!(reachable(rule, &others[..3]), Err(Refusal::Private));
    }
}

#[test]
fn every_refusal_has_a_status_and_a_label_that_reads_back() {
    let expected = [
        (Refusal::NotListed, 403, "not listed"),
        (Refusal::Private, 403, "private address"),
        (Refusal::Unresolved, 502, "unresolved name"),
        (Refusal::Unreachable, 502, "unreachable"),
        (Refusal::TooMany, 429, "too many tunnels"),
        (Refusal::Malformed, 400, "malformed request"),
        (Refusal::NoServer, 503, "no local server"),
    ];
    assert_eq!(Refusal::ALL.len(), expected.len());
    for (refusal, status, label) in expected {
        assert!(Refusal::ALL.contains(&refusal));
        assert_eq!(refusal.status(), status);
        assert_eq!(refusal.label(), label);
        assert_eq!(Refusal::from_label(label), Some(refusal));
    }
    assert_eq!(Refusal::from_label("allowed"), None);
}
