use std::net::IpAddr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    Listed(Vec<IpAddr>),
    Ask(String),
}

fn address_of(line: &str, name: &str) -> Option<IpAddr> {
    let entry = line.split('#').next().unwrap_or_default();
    let mut fields = entry.split_whitespace();
    let address = fields.next()?.parse().ok()?;
    fields
        .any(|field| field.eq_ignore_ascii_case(name))
        .then_some(address)
}

pub fn lookup(hosts: &str, name: &str) -> Lookup {
    if !name.contains('.') {
        return Lookup::Ask(name.to_owned());
    }
    let listed: Vec<IpAddr> = hosts
        .lines()
        .filter_map(|line| address_of(line, name))
        .collect();
    if listed.is_empty() {
        Lookup::Ask(format!("{name}."))
    } else {
        Lookup::Listed(listed)
    }
}
