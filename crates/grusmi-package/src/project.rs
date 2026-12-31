use grusmi_abi::{owner_and_name, with_the_misleading};
use serde::Deserialize;

const LONGEST_SUMMARY: usize = 120;
const LONGEST_LICENSE: usize = 100;
const LONGEST_ADDRESS: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    pub version: u32,
    pub summary: String,
    pub license: String,
    #[serde(default)]
    pub repository: Option<String>,
}

fn is_visible(text: &str) -> bool {
    !with_the_misleading(text).any(|(_, misleads)| misleads)
}

fn check_summary(summary: &str) -> Result<(), String> {
    let is_one_line = !summary.is_empty() && summary.trim() == summary && is_visible(summary);
    if is_one_line && summary.chars().count() <= LONGEST_SUMMARY {
        return Ok(());
    }
    Err(format!(
        "`summary` must be one line of at most {LONGEST_SUMMARY} characters, all of them visible"
    ))
}

fn check_license(license: &str) -> Result<(), String> {
    let known = |byte: u8| byte.is_ascii_alphanumeric() || b" .-+()".contains(&byte);
    let is_an_expression = license.bytes().all(known)
        && license.trim() == license
        && license.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '(');
    if is_an_expression && license.len() <= LONGEST_LICENSE {
        return Ok(());
    }
    Err("`license` must be an SPDX expression, such as Apache-2.0 or MIT OR Apache-2.0".to_owned())
}

fn check_repository(repository: &str) -> Result<(), String> {
    let is_plain = repository
        .strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_graphic()));
    if is_plain && repository.len() <= LONGEST_ADDRESS {
        return Ok(());
    }
    Err("`repository` must be an address that starts with https://".to_owned())
}

impl Project {
    pub fn read(text: &str) -> Result<Project, String> {
        let project: Project = toml::from_str(text).map_err(|error| error.to_string())?;
        project.check()?;
        Ok(project)
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        if owner_and_name(&self.name).is_none() {
            return Err(format!(
                "`{}` is not a name with an owner, such as ana/slack, in lowercase letters, digits, `-` and `_`",
                self.name.escape_debug()
            ));
        }
        if self.version == 0 {
            return Err("`version` must be a whole number from 1".to_owned());
        }
        check_summary(&self.summary)?;
        check_license(&self.license)?;
        self.repository.as_deref().map_or(Ok(()), check_repository)
    }
}
