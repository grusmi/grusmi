use std::collections::BTreeMap;
use std::io;

const VERSION: u32 = 2;
const HEADER_BYTES: usize = 4;
const ENTRY_BYTES: usize = 8;
const NO_ID: u32 = u32::MAX;
const EVERYTHING: u16 = 0o7;

const OWNER: u16 = 0x01;
const USER: u16 = 0x02;
const OWNING_GROUP: u16 = 0x04;
const GROUP: u16 = 0x08;
const MASK: u16 = 0x10;
const OTHERS: u16 = 0x20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ids {
    pub uid: u32,
    pub gid: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Acl {
    pub owner: u16,
    pub users: BTreeMap<u32, u16>,
    pub group: u16,
    pub groups: BTreeMap<u32, u16>,
    pub mask: Option<u16>,
    pub others: u16,
}

impl Acl {
    pub fn from_mode(mode: u32) -> Acl {
        let bits = |shift: u32| u16::try_from(mode >> shift & 0o7).unwrap_or_default();
        Acl {
            owner: bits(6),
            group: bits(3),
            others: bits(0),
            ..Acl::default()
        }
    }

    pub fn from_bytes(bytes: &[u8]) -> io::Result<Acl> {
        let broken = || io::Error::new(io::ErrorKind::InvalidData, "the ACL cannot be read");
        let (header, entries) = bytes.split_at_checked(HEADER_BYTES).ok_or_else(broken)?;
        let (entries, rest) = entries.as_chunks::<ENTRY_BYTES>();
        if header != VERSION.to_le_bytes() || !rest.is_empty() {
            return Err(broken());
        }
        let mut acl = Acl::default();
        for entry in entries {
            let tag = u16::from_le_bytes([entry[0], entry[1]]);
            let rights = u16::from_le_bytes([entry[2], entry[3]]);
            let id = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
            match tag {
                OWNER => acl.owner = rights,
                USER => drop(acl.users.insert(id, rights)),
                OWNING_GROUP => acl.group = rights,
                GROUP => drop(acl.groups.insert(id, rights)),
                MASK => acl.mask = Some(rights),
                OTHERS => acl.others = rights,
                _ => return Err(broken()),
            }
        }
        Ok(acl)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut entries = vec![(OWNER, self.owner, NO_ID)];
        entries.extend(self.users.iter().map(|(id, rights)| (USER, *rights, *id)));
        entries.push((OWNING_GROUP, self.group, NO_ID));
        entries.extend(self.groups.iter().map(|(id, rights)| (GROUP, *rights, *id)));
        entries.extend(self.mask.map(|rights| (MASK, rights, NO_ID)));
        entries.push((OTHERS, self.others, NO_ID));
        let mut bytes = VERSION.to_le_bytes().to_vec();
        for (tag, rights, id) in entries {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(rights.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        bytes
    }

    pub fn handed_over(self, from: Ids, to: Ids) -> Acl {
        if from == to {
            return self;
        }
        let limit = self.mask.unwrap_or(EVERYTHING);
        let limited = |entries: BTreeMap<u32, u16>| -> BTreeMap<u32, u16> {
            let narrow = |(id, rights)| (id, rights & limit);
            entries.into_iter().map(narrow).collect()
        };
        let mut users = limited(self.users);
        let mut groups = limited(self.groups);
        let mut group = self.group & limit;
        if from.uid != to.uid {
            users.remove(&to.uid);
            users.insert(from.uid, self.owner);
        }
        if from.gid != to.gid {
            *groups.entry(from.gid).or_default() |= group;
            group = groups.remove(&to.gid).unwrap_or(self.others);
        }
        let denies = self.others != 0;
        users.retain(|_, rights| denies || *rights != 0);
        groups.retain(|_, rights| denies || *rights != 0);
        let named = users.values().chain(groups.values());
        let widest = named.fold(group, |widest, rights| widest | rights);
        let is_extended = !users.is_empty() || !groups.is_empty();
        Acl {
            mask: is_extended.then_some(widest),
            users,
            group,
            groups,
            ..self
        }
    }
}
