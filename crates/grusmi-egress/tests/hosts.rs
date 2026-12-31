use std::net::IpAddr;

use grusmi_egress::{Lookup, lookup};

const HOSTS: &str = "\
127.0.0.1 localhost
# 10.0.0.1 commented.test
10.0.0.2\tollama.lan  ollama # ignored.test
10.0.0.3 Mixed.Test
fd00::4 ollama.lan
not-an-address broken.test
fe80::1%eth0 scoped.test
10.0.0.9
";

fn listed(entries: &[&str]) -> Lookup {
    let addresses = entries.iter().map(|entry| entry.parse::<IpAddr>().unwrap());
    Lookup::Listed(addresses.collect())
}

fn asked(name: &str) -> Lookup {
    Lookup::Ask(name.to_owned())
}

#[test]
fn a_name_with_several_labels_is_asked_as_it_is() {
    assert_eq!(lookup("", "api.openai.com"), asked("api.openai.com."));
    assert_eq!(lookup(HOSTS, "a.b"), asked("a.b."));
}

#[test]
fn a_single_label_can_still_use_the_search_domain() {
    assert_eq!(lookup("", "ollama_server"), asked("ollama_server"));
}

#[test]
fn the_hosts_file_answers_a_name_with_several_labels() {
    assert_eq!(
        lookup(HOSTS, "ollama.lan"),
        listed(&["10.0.0.2", "fd00::4"])
    );
    assert_eq!(lookup(HOSTS, "mixed.test"), listed(&["10.0.0.3"]));
}

#[test]
fn what_the_hosts_file_does_not_say_is_asked() {
    for name in [
        "commented.test",
        "ignored.test",
        "broken.test",
        "scoped.test",
        "x.ollama.lan",
    ] {
        assert_eq!(lookup(HOSTS, name), asked(&format!("{name}.")), "{name}");
    }
}
