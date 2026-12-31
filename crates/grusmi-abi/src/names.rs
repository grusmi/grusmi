pub const MAX_NAME_LEN: usize = 64;

pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let first = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first
        && name.len() <= MAX_NAME_LEN
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

pub fn owner_and_name(name: &str) -> Option<(&str, &str)> {
    name.split_once('/')
        .filter(|(owner, name)| valid_name(owner) && valid_name(name))
}
