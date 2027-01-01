use http::HeaderMap;
use http::header::WWW_AUTHENTICATE;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Challenge {
    pub(crate) metadata: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) error: Option<String>,
}

fn quoted(text: &str) -> (String, &str) {
    let mut value = String::new();
    let mut letters = text.char_indices();
    while let Some((at, letter)) = letters.next() {
        match letter {
            '"' => return (value, &text[at + 1..]),
            '\\' => value.extend(letters.next().map(|(_, letter)| letter)),
            letter => value.push(letter),
        }
    }
    (value, "")
}

fn parameters(mut text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    while let Some((before, after)) = text.split_once('=') {
        let name = before.rsplit([' ', ',', '\t']).next().unwrap_or_default();
        let (value, rest) = match after.strip_prefix('"') {
            Some(inner) => quoted(inner),
            None => {
                let end = after.find([' ', ',']).unwrap_or(after.len());
                (after[..end].to_owned(), &after[end..])
            }
        };
        if !name.is_empty() {
            found.push((name.to_ascii_lowercase(), value));
        }
        text = rest;
    }
    found
}

pub(crate) fn challenge(headers: &HeaderMap) -> Challenge {
    let texts = headers.get_all(WWW_AUTHENTICATE).iter();
    let parameters: Vec<(String, String)> = texts
        .filter_map(|text| text.to_str().ok())
        .flat_map(parameters)
        .collect();
    let first = |name: &str| {
        let mut named = parameters.iter().filter(|(known, _)| known == name);
        named.next().map(|(_, value)| value.clone())
    };
    Challenge {
        metadata: first("resource_metadata"),
        scope: first("scope"),
        error: first("error"),
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    fn read(texts: &[&'static str]) -> Challenge {
        let mut headers = HeaderMap::new();
        for text in texts {
            headers.append(WWW_AUTHENTICATE, HeaderValue::from_static(text));
        }
        challenge(&headers)
    }

    #[test]
    fn a_challenge_is_read_whatever_its_order_and_its_quotes() {
        let some = |text: &str| Some(text.to_owned());
        let whole = Challenge {
            metadata: some("https://a.example/.well-known/x"),
            scope: some("a b"),
            error: some("invalid_token"),
        };
        for texts in [
            &[
                "Bearer resource_metadata=\"https://a.example/.well-known/x\", scope=\"a b\", error=\"invalid_token\"",
            ][..],
            &[
                "Bearer error=invalid_token,scope=\"a b\",  resource_metadata=\"https://a.example/.well-known/x\"",
            ],
            &[
                "Basic realm=\"x, scope=no\"",
                "Bearer Error=\"invalid_token\", SCOPE=\"a b\", resource_metadata=https://a.example/.well-known/x",
            ],
        ] {
            assert_eq!(read(texts), whole, "{texts:?}");
        }
        assert_eq!(
            read(&["Bearer scope=\"a \\\"b\\\"\""]).scope,
            some("a \"b\"")
        );
        for text in [
            "",
            "Bearer",
            "Bearer scope",
            "=",
            "Bearer \"",
            "Bearer scope=\"cut",
        ] {
            let _ = read(&[text]);
        }
        assert_eq!(read(&[]), Challenge::default());
    }
}
