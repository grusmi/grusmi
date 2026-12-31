use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use grusmi_abi::control::is_unmapped;
use grusmi_runtime::OperatorsFile;

use crate::room::{Limit, Room, Seat};

const ROOT: u32 = 0;
const PRIVATE: u32 = 0o600;
const GROUP: u32 = 0o660;
const EVERYONE: u32 = 0o666;
const API_CONNECTIONS: usize = 128;
const API_CALLS: usize = 256;
const API_STREAMS: usize = 16;
const CONTROL_CONNECTIONS: usize = 128;
const UNKNOWN_CONNECTIONS: usize = 64;
const REFUSAL_PAUSE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SocketAccess {
    pub mode: u32,
    pub gid: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct Accounts {
    pub group: PathBuf,
    pub passwd: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    file: (u64, u64, u64),
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Accounts {
    pub fn system() -> Accounts {
        Accounts {
            group: PathBuf::from("/etc/group"),
            passwd: PathBuf::from("/etc/passwd"),
        }
    }

    fn stamp(&self) -> Option<[Stamp; 2]> {
        let stamp = |path: &Path| {
            let metadata = fs::metadata(path).ok()?;
            Some(Stamp {
                file: (metadata.dev(), metadata.ino(), metadata.size()),
                modified: (metadata.mtime(), metadata.mtime_nsec()),
                changed: (metadata.ctime(), metadata.ctime_nsec()),
            })
        };
        Some([stamp(&self.group)?, stamp(&self.passwd)?])
    }

    fn read(&self) -> Result<(String, String), String> {
        let read = |path: &Path| {
            fs::read_to_string(path)
                .map_err(|error| format!("cannot read `{}`: {error}", path.display()))
        };
        Ok((read(&self.group)?, read(&self.passwd)?))
    }
}

fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn descriptors() -> usize {
    rustix::process::getrlimit(rustix::process::Resource::Nofile)
        .current
        .and_then(|limit| usize::try_from(limit).ok())
        .unwrap_or(usize::MAX)
}

fn id(text: &str) -> Option<u32> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

fn find_group<'a>(group: &'a str, name: &str) -> Option<(u32, &'a str)> {
    group.lines().find_map(|line| {
        let mut fields = line.split(':');
        let (found, _, gid, listed) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        (found == name).then(|| Some((id(gid)?, listed)))?
    })
}

pub fn members(group: &str, passwd: &str, name: &str) -> Option<BTreeSet<u32>> {
    let (gid, listed) = find_group(group, name)?;
    let listed: BTreeSet<&str> = listed
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    let members = passwd.lines().filter_map(|line| {
        let mut fields = line.split(':');
        let (user, _, uid, primary) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        let uid = id(uid)?;
        (listed.contains(user) || id(primary) == Some(gid)).then_some(uid)
    });
    Some(members.collect())
}

struct Listed {
    own: u32,
    uids: BTreeSet<u32>,
    group: Option<(String, u32)>,
    accounts: Accounts,
    known: Mutex<Option<Known>>,
    expected: Mutex<BTreeSet<u32>>,
}

struct Known {
    stamp: [Stamp; 2],
    members: BTreeSet<u32>,
}

impl Listed {
    fn read_members(&self, name: &str) -> Option<Known> {
        let stamp = self.accounts.stamp()?;
        let (group, passwd) = self.accounts.read().ok()?;
        let members = members(&group, &passwd, name)?;
        Some(Known { stamp, members })
    }

    fn has_member(&self, uid: u32) -> bool {
        uid != self.own && self.finds_member(uid)
    }

    fn expects_member(&self, uid: u32) -> bool {
        let expected = self.expected.lock().unwrap_or_else(PoisonError::into_inner);
        uid != self.own && expected.contains(&uid)
    }

    fn finds_member(&self, uid: u32) -> bool {
        let Some((name, _)) = &self.group else {
            return false;
        };
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let stamp = self.accounts.stamp();
        if stamp.is_none() || known.as_ref().map(|known| known.stamp) != stamp {
            *known = self.read_members(name);
            let members = known.as_ref().map(|known| known.members.clone());
            *self.expected.lock().unwrap_or_else(PoisonError::into_inner) =
                members.unwrap_or_default();
        }
        known
            .as_ref()
            .is_some_and(|known| known.members.contains(&uid))
    }
}

enum Rule {
    Own(u32),
    Listed(Box<Listed>),
}

pub struct Operators(Rule);

impl Operators {
    pub fn own(uid: u32) -> Operators {
        Operators(Rule::Own(uid))
    }

    pub fn listed(file: &OperatorsFile, accounts: Accounts) -> Result<Operators, String> {
        let group = match &file.group {
            None => None,
            Some(name) => {
                let (group, _) = accounts.read()?;
                let (gid, _) = find_group(&group, name).ok_or_else(|| {
                    format!(
                        "the operators group `{name}` is not in `{}`",
                        accounts.group.display()
                    )
                })?;
                Some((name.clone(), gid))
            }
        };
        let listed = Listed {
            own: own_uid(),
            uids: file.uids.iter().copied().collect(),
            group,
            accounts,
            known: Mutex::default(),
            expected: Mutex::default(),
        };
        listed.finds_member(listed.own);
        Ok(Operators(Rule::Listed(Box::new(listed))))
    }

    pub fn configured(file: Option<&OperatorsFile>) -> Result<Operators, String> {
        match file {
            Some(file) => Operators::listed(file, Accounts::system()),
            None => Ok(Operators::own(own_uid())),
        }
    }

    pub fn admits(&self, uid: u32) -> bool {
        if is_unmapped(uid) {
            return false;
        }
        uid == ROOT
            || match &self.0 {
                Rule::Own(own) => uid == *own,
                Rule::Listed(listed) => listed.uids.contains(&uid) || listed.has_member(uid),
            }
    }

    pub fn expects(&self, uid: u32) -> bool {
        if is_unmapped(uid) {
            return false;
        }
        uid == ROOT
            || match &self.0 {
                Rule::Own(own) => uid == *own,
                Rule::Listed(listed) => listed.uids.contains(&uid) || listed.expects_member(uid),
            }
    }

    pub fn socket(&self) -> SocketAccess {
        let (mode, gid) = match &self.0 {
            Rule::Own(_) => (PRIVATE, None),
            Rule::Listed(listed) => match &listed.group {
                Some((_, gid)) if listed.uids.is_empty() => (GROUP, Some(*gid)),
                _ => (EVERYONE, None),
            },
        };
        SocketAccess { mode, gid }
    }

    pub fn api_socket(&self) -> SocketAccess {
        let mode = match &self.0 {
            Rule::Own(_) => PRIVATE,
            Rule::Listed(_) => EVERYONE,
        };
        SocketAccess { mode, gid: None }
    }

    fn limit(&self, each: usize, total: usize) -> Option<Limit> {
        match &self.0 {
            Rule::Own(_) => None,
            Rule::Listed(_) => Some(Limit { each, total }),
        }
    }

    pub fn api_connections(&self) -> Option<Limit> {
        self.limit(API_CONNECTIONS, descriptors() / 2)
    }

    pub fn api_calls(&self) -> Option<Limit> {
        self.limit(API_CALLS, usize::MAX)
    }

    pub fn api_streams(&self) -> Option<Limit> {
        self.limit(API_STREAMS, usize::MAX)
    }

    pub fn control_connections(&self) -> Option<Limit> {
        self.limit(CONTROL_CONNECTIONS, descriptors() / 4)
    }

    fn unknown_connections(&self) -> Option<Limit> {
        self.limit(UNKNOWN_CONNECTIONS, descriptors() / 16)
    }
}

pub struct Doorway {
    operators: Arc<Operators>,
    expected: Room,
    strangers: Room,
}

impl Doorway {
    pub fn new(operators: Arc<Operators>) -> Doorway {
        Doorway {
            expected: Room::new(operators.unknown_connections()),
            strangers: Room::new(operators.unknown_connections()),
            operators,
        }
    }

    pub fn enter(&self, uid: u32) -> Option<Seat> {
        if self.operators.expects(uid) {
            self.expected.take(uid)
        } else {
            self.strangers.take(uid)
        }
    }
}

pub(crate) fn note_refusal(refusals: &Mutex<Refusals>, uid: u32) -> bool {
    refusals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_due(uid, Instant::now())
}

#[derive(Default)]
pub struct Refusals {
    noted: BTreeMap<u32, Instant>,
}

impl Refusals {
    pub fn is_due(&mut self, uid: u32, now: Instant) -> bool {
        self.noted
            .retain(|_, noted| now.duration_since(*noted) < REFUSAL_PAUSE);
        if self.noted.contains_key(&uid) {
            return false;
        }
        self.noted.insert(uid, now);
        true
    }
}
