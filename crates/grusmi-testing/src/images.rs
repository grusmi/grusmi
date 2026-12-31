use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use grusmi_abi::ImageRef;

use crate::casefile::Case;

pub(crate) fn decode(path: &str, text: &str) -> Result<Vec<u8>, String> {
    let content = STANDARD
        .decode(text)
        .map_err(|_| format!("\"{path}\" is not base64"))?;
    ImageRef::of(&content).map_err(|problem| format!("\"{path}\" {problem}"))?;
    Ok(content)
}

pub(crate) fn check_images(case: &Case) -> Vec<String> {
    let mut problems = Vec::new();
    for (prefix, images) in &case.images {
        let files = case.files.get(prefix);
        for (path, text) in images {
            problems.extend(decode(path, text).err());
            if files.is_some_and(|files| files.contains_key(path)) {
                problems.push(format!("\"{path}\" is written as a file and as an image"));
            }
        }
    }
    problems
}
