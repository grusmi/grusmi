use grusmi_abi::exe::lists_a_folder;
use grusmi_abi::network::split_authority;
use grusmi_abi::{ToolCall, normalize_path};
use serde_json::{Map, Value};
use url::Url;

const ROOT: &str = ".";
const URL_MARK: &str = ":/";
const URL_SCHEMES: [&str; 2] = ["http://", "https://"];

pub(crate) fn lexical_host(text: &str) -> Option<String> {
    let prefixed = URL_SCHEMES.iter().any(|scheme| {
        text.get(..scheme.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    });
    if !prefixed {
        return None;
    }
    let url = Url::parse(text).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.host_str().map(str::to_lowercase)
}

pub fn clean_target(is_a_host: bool, target: &str) -> String {
    let shown = if is_a_host {
        split_authority(target).is_ok()
    } else {
        !target.contains(URL_MARK)
    };
    if shown {
        target.to_owned()
    } else {
        String::new()
    }
}

pub fn refused_target(
    op: &str,
    is_a_host: bool,
    arguments: &Value,
    resolved: Option<&str>,
) -> String {
    let text = |name: &str| arguments.get(name).and_then(Value::as_str);
    let path = text("path").filter(|_| !is_a_host);
    let target = match (path, text("url")) {
        (Some(path), _) => {
            let inside = resolved.map(str::to_owned).or_else(|| normalize_path(path));
            match inside {
                Some(inside) if inside.is_empty() => ROOT.to_owned(),
                Some(inside) => inside,
                None => path.to_owned(),
            }
        }
        (None, Some(url)) => lexical_host(url).unwrap_or_default(),
        (None, None) if lists_a_folder(op) && arguments.get("path").is_none() => ROOT.to_owned(),
        (None, None) => String::new(),
    };
    clean_target(is_a_host, &target)
}

pub(crate) struct Target {
    pub(crate) shown: String,
    pub(crate) subject: String,
}

impl Target {
    pub(crate) fn plain(text: &str) -> Target {
        Target {
            shown: text.to_owned(),
            subject: text.to_owned(),
        }
    }
}

pub(crate) fn subject(call: &ToolCall, resolved: Option<&str>, target: String) -> String {
    if !target.is_empty() {
        return target;
    }
    match CallIdentity::of(call, resolved).arguments {
        Value::Object(object) if object.is_empty() => String::new(),
        Value::Null => String::new(),
        arguments => arguments.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CallIdentity {
    op: String,
    arguments: Value,
}

impl CallIdentity {
    pub(crate) fn of(call: &ToolCall, resolved: Option<&str>) -> CallIdentity {
        let arguments = match &call.arguments {
            Value::Object(object) => object
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(name, value)| (name.clone(), normalized(name, value, resolved)))
                .collect::<Map<String, Value>>()
                .into(),
            other => other.clone(),
        };
        CallIdentity {
            op: call.name.clone(),
            arguments,
        }
    }
}

fn normalized(name: &str, value: &Value, resolved: Option<&str>) -> Value {
    let Some(text) = value.as_str() else {
        return value.clone();
    };
    let text = match name {
        "path" => resolved.map(str::to_owned).or_else(|| normalize_path(text)),
        "url" => Url::parse(text).ok().map(String::from),
        _ => None,
    };
    text.map_or_else(|| value.clone(), Value::from)
}
