const RESERVED_HEADERS: [&str; 12] = [
    "accept",
    "authorization",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "host",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];
const PROTOCOL_HEADERS: &str = "mcp-";

fn is_a_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn header(entry: &str) -> Result<(String, String), String> {
    let refused = |why: &str| format!("the setting `headers` has {entry:?}, {why}");
    let (name, value) = entry
        .split_once(':')
        .ok_or_else(|| refused("which is not <name>: <value>"))?;
    let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
    let is_plain = value
        .bytes()
        .all(|byte| byte == b' ' || byte.is_ascii_graphic());
    if !is_a_header_name(&name) || value.is_empty() || !is_plain {
        return Err(refused("which is not <name>: <value> in plain letters"));
    }
    if RESERVED_HEADERS.contains(&name.as_str()) || name.starts_with(PROTOCOL_HEADERS) {
        return Err(refused("a header that the driver writes itself"));
    }
    Ok((name, value.to_owned()))
}

pub fn fixed_headers(setting: &str) -> Result<Vec<(String, String)>, String> {
    let entries = setting.split(';').map(str::trim);
    entries
        .filter(|entry| !entry.is_empty())
        .map(header)
        .collect()
}
