use std::path::PathBuf;

use grusmi_abi::network::{Host, split_authority};
use grusmi_package::RELEASE_FILE;

const SECURE: &str = "https://";
const GITHUB: &str = "github.com";
const GITHUB_FILES: &str = ".githubusercontent.com";
const LONGEST: usize = 4096;
const HTTPS_PORT: u16 = 443;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    pub(crate) host: Host,
    pub(crate) port: u16,
    pub(crate) path: String,
    query: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Web(Address),
    Folder(PathBuf),
}

fn has_a_dot_segment(path: &str) -> bool {
    path.to_ascii_lowercase()
        .replace("%2e", ".")
        .replace("%2f", "/")
        .replace("%5c", "\\")
        .split(['/', '\\'])
        .any(|segment| matches!(segment, "." | ".."))
}

impl Address {
    pub(crate) fn parse(text: &str) -> Result<Address, String> {
        let is_plain = text.bytes().all(|byte| byte.is_ascii_graphic()) && !text.contains('\\');
        if text.len() > LONGEST || !is_plain {
            return Err("it is not an address".to_owned());
        }
        let rest = text
            .strip_prefix(SECURE)
            .ok_or("only https addresses are used")?;
        let rest = rest.split('#').next().unwrap_or_default();
        let (rest, query) = rest
            .split_once('?')
            .map_or((rest, None), |(rest, query)| (rest, Some(query)));
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let (host, port) = split_authority(authority)?;
        let path = if path.is_empty() { "/" } else { path };
        if has_a_dot_segment(path) {
            return Err("its path goes up or stays in place with `..` or `.`".to_owned());
        }
        Ok(Address {
            host,
            port: port.unwrap_or(HTTPS_PORT),
            path: path.to_owned(),
            query: query.map(str::to_owned),
        })
    }

    fn of_a_release(text: &str) -> Result<Address, String> {
        let address = Address::parse(text)?;
        let folder = address.path.strip_suffix(RELEASE_FILE);
        let is_a_file = folder.is_some_and(|folder| folder.ends_with('/'));
        if !is_a_file || address.query.is_some() || text.contains('#') {
            return Err(format!("it must end in /{RELEASE_FILE}"));
        }
        if address.host == github() && address.path.contains("/releases/latest/") {
            return Err(
                "`latest` changes from one day to the next: use the address of one version"
                    .to_owned(),
            );
        }
        Ok(address)
    }

    pub(crate) fn redirected(&self, location: &str) -> Result<Address, String> {
        if location.starts_with('/') && !location.starts_with("//") {
            return Address::parse(&format!("{SECURE}{}{location}", self.authority()));
        }
        Address::parse(location)
    }

    pub(crate) fn beside(&self, file: &str) -> Address {
        let folder = self.path.rsplit_once('/').map_or("", |(folder, _)| folder);
        Address {
            path: format!("{folder}/{file}"),
            query: None,
            ..self.clone()
        }
    }

    pub(crate) fn authority(&self) -> String {
        if self.port == HTTPS_PORT {
            return self.host.to_string();
        }
        format!("{}:{}", self.host, self.port)
    }

    pub(crate) fn target(&self) -> String {
        match &self.query {
            Some(query) => format!("{}?{query}", self.path),
            None => self.path.clone(),
        }
    }

    fn github_owner(&self) -> Option<&str> {
        let is_github = self.host == github() && self.port == HTTPS_PORT;
        self.path
            .strip_prefix('/')
            .filter(|_| is_github)
            .and_then(|path| path.split('/').next())
    }

    fn is_a_github_release(&self) -> bool {
        let segments: Vec<&str> = self.path.split('/').collect();
        matches!(segments.as_slice(), ["", _, _, "releases", "download", rest @ ..] if rest.len() >= 2 && rest.iter().all(|segment| !segment.is_empty()))
    }

    fn is_of_github_files(&self) -> bool {
        matches!(&self.host, Host::Name(name) if name.ends_with(GITHUB_FILES))
    }

    pub(crate) fn proves(&self, owner: &str, hops: &[Address]) -> bool {
        let is_the_owner = |address: &Address| {
            address
                .github_owner()
                .is_some_and(|found| found.eq_ignore_ascii_case(owner))
        };
        self.is_a_github_release()
            && is_the_owner(self)
            && hops
                .iter()
                .all(|hop| is_the_owner(hop) || hop.is_of_github_files())
    }
}

fn github() -> Host {
    Host::Name(GITHUB.to_owned())
}

impl std::fmt::Display for Address {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{SECURE}{}{}", self.authority(), self.path)
    }
}

impl Source {
    pub(crate) fn parse(text: &str) -> Result<Source, String> {
        if text.contains("://") {
            return Address::of_a_release(text).map(Source::Web);
        }
        if text.is_empty() {
            return Err("it is empty".to_owned());
        }
        Ok(Source::Folder(PathBuf::from(text)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = "https://github.com/ana/slack-driver/releases/download/v3/release.json";

    fn web(text: &str) -> Result<Address, String> {
        match Source::parse(text)? {
            Source::Web(address) => Ok(address),
            Source::Folder(folder) => panic!("{} is a folder", folder.display()),
        }
    }

    #[test]
    fn only_a_plain_https_address_of_a_release_is_accepted() {
        assert_eq!(web(RELEASE).unwrap().to_string(), RELEASE);
        assert!(web("https://example.com:8443/a/release.json").is_ok());
        for wrong in [
            "http://github.com/ana/x/releases/download/v3/release.json",
            "HTTPS://github.com/ana/x/release.json",
            "file:///etc/release.json",
            "ftp://a.com/release.json",
            "https://ana@github.com/x/release.json",
            "https://github.com\\@evil.com/release.json",
            "https:///release.json",
            "https://a.com/other.json",
            "https://a.com/xrelease.json",
            "https://a.com/release.json?token=1",
            "https://a.com/release.json#x",
            "https://a.com/a/../release.json",
            "https://a.com/%2E%2e/release.json",
            "https://a.com/./release.json",
            "https://github.com/ana/x/releases/download/..%2f..%2f..%2f..%2fleo/y/release.json",
            "https://github.com/ana/x/releases/download/v1%2F..%2F..%2Fy/release.json",
            "https://a.com/a%2F%2E%2e/release.json",
            "https://a.com/a%2f./release.json",
            "https://a.com/..%5cleo/release.json",
            "https://a.com/a%5C%2E%2E%5Cleo/release.json",
            "https://a.com/a b/release.json",
            "https://a.com/\u{202e}/release.json",
            "https://a.com:0/release.json",
            "https://github.com/ana/x/releases/latest/download/release.json",
        ] {
            assert!(web(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_name_is_proved_only_by_a_release_of_its_owner() {
        let proves = |text: &str| web(text).unwrap().proves("ana", &[]);
        assert!(proves(RELEASE));
        assert!(proves(&RELEASE.replace("/ana/", "/Ana/")));
        assert!(proves(&RELEASE.replace("/v3/", "/slack%2Fv3/")));
        assert!(proves(&RELEASE.replace("/v3/", "/slack%2fv3..1/")));
        for climbing in [
            "..%2f..%2f..%2f..%2fleo/y",
            "v3%2F%2E%2E",
            "..%5C..%5cleo",
            "%2e%2F",
        ] {
            let address = RELEASE.replace("/v3/", &format!("/{climbing}/"));
            let is_proved = web(&address).is_ok_and(|address| address.proves("ana", &[]));
            assert!(!is_proved, "{address}");
        }
        for other in [
            "https://github.com/leo/slack-driver/releases/download/v3/release.json",
            "https://github.com/ana-/x/releases/download/v3/release.json",
            "https://github.com:8443/ana/x/releases/download/v3/release.json",
            "https://github.com.evil.com/ana/x/releases/download/v3/release.json",
            "https://example.com/ana/x/releases/download/v3/release.json",
            "https://github.com/ana/x/raw/3f2a/release.json",
            "https://github.com/ana/x/blob/main/releases/download/release.json",
            "https://github.com/ana/releases/download/v3/release.json",
            "https://github.com//ana/x/releases/download/v3/release.json",
        ] {
            assert!(!proves(other), "{other}");
        }
    }

    #[test]
    fn a_repository_that_moved_to_someone_else_proves_nothing() {
        let address = web(RELEASE).unwrap();
        let hop = |text: &str| address.redirected(text).unwrap();
        let files = hop("https://release-assets.githubusercontent.com/x?sig=1");
        assert_eq!(files.target(), "/x?sig=1");
        assert_eq!(
            files.to_string(),
            "https://release-assets.githubusercontent.com/x"
        );
        assert!(address.proves("ana", std::slice::from_ref(&files)));
        assert!(address.proves(
            "ana",
            &[hop("/ana/renamed/releases/download/v3/release.json")]
        ));
        assert!(!address.proves(
            "ana",
            &[hop("/leo/slack/releases/download/v3/release.json")]
        ));
        assert!(!address.proves("ana", &[files, hop("https://evil.com/release.json")]));
        assert!(!address.proves("ana", &[hop("https://evilgithubusercontent.com/x")]));
    }

    #[test]
    fn a_redirection_never_leaves_https() {
        let address = web(RELEASE).unwrap();
        for wrong in [
            "http://github.com/x",
            "//evil.com/x",
            "x/y",
            "file:///x",
            "",
        ] {
            assert!(address.redirected(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_files_are_next_to_the_release() {
        let address = web(RELEASE).unwrap();
        assert_eq!(
            address.beside("ab.gz").to_string(),
            "https://github.com/ana/slack-driver/releases/download/v3/ab.gz"
        );
    }
}
