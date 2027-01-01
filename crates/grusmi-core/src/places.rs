use grusmi_abi::exe::{Capability, Scope};

fn place(capability: &Capability) -> Option<String> {
    let scope = capability.scope.as_ref()?;
    capability.copy().is_none().then(|| match scope {
        Scope::Path(path) => path.clone(),
        Scope::Host(host) => format!("https://{host}"),
        Scope::Address(address) => address.clone(),
        Scope::Resource(_) => scope.to_string(),
    })
}

pub(crate) fn places(can: &[Capability]) -> String {
    let mut places: Vec<(String, Vec<&str>)> = Vec::new();
    for capability in can {
        let Some(place) = place(capability) else {
            continue;
        };
        let op = capability.op.as_str();
        match places.iter_mut().find(|(known, _)| *known == place) {
            Some((_, ops)) if ops.contains(&op) => {}
            Some((_, ops)) => ops.push(op),
            None => places.push((place, vec![op])),
        }
    }
    if places.is_empty() {
        return String::new();
    }
    let lines = places
        .iter()
        .map(|(place, ops)| format!("\n- {place}: {}", ops.join(", ")));
    format!("\nWhere each tool works:{}", lines.collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(can: &[&str]) -> String {
        let can: Vec<Capability> = can.iter().map(|text| text.parse().unwrap()).collect();
        places(&can)
    }

    #[test]
    fn each_place_is_told_once_with_its_tools() {
        let can = [
            "fs.read in notes/",
            "web.get on api.example.com",
            "fs.write in notes/",
            "fs.read in notes/",
            "work.send to team@example.com",
            "vault.read in notes/",
        ];
        assert_eq!(
            told(&can),
            "\nWhere each tool works:\n- notes/: fs.read, fs.write, vault.read\n- https://api.example.com: web.get\n- team@example.com: work.send"
        );
    }

    #[test]
    fn a_tool_without_places_is_not_told() {
        assert_eq!(
            told(&["game.play", "fs.read in notes/a.txt"]),
            "\nWhere each tool works:\n- notes/a.txt: fs.read"
        );
        assert_eq!(told(&["game.play"]), "");
        assert_eq!(told(&[]), "");
    }
}
