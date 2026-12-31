//! Takes apart what macOS says about everything in a folder at once
//! (`getattrlistbulk`). No calls to the system here, so it can be tested anywhere.

/// What is asked for. Only what an entry really has comes back, in the order of
/// these numbers, except that the first two come before all others.
pub const RETURNED: u32 = 0x8000_0000;
pub const ERROR: u32 = 0x2000_0000;
pub const NAME: u32 = 0x1;
pub const DEVICE: u32 = 0x2;
pub const KIND: u32 = 0x8;
pub const MODIFIED: u32 = 0x400;
pub const FLAGS: u32 = 0x4_0000;
pub const ID: u32 = 0x200_0000;
/// Only folders have this.
pub const MOUNTED: u32 = 0x4;
/// And only files these. The first one is how many names it has.
pub const NAMES: u32 = 0x1;
pub const ALLOCATED: u32 = 0x4;
pub const LENGTH: u32 = 0x200;

pub const COMMON: u32 = RETURNED | ERROR | NAME | DEVICE | KIND | MODIFIED | FLAGS | ID;
pub const FOLDER: u32 = MOUNTED;
pub const FILE: u32 = NAMES | ALLOCATED | LENGTH;

/// Kinds of entries.
pub const IS_FOLDER: u32 = 2;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const IS_LINK: u32 = 5;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Entry<'a> {
    /// UTF-8.
    pub name: &'a [u8],
    /// If not 0, nothing but the name is known.
    pub error: u32,
    pub device: u32,
    pub kind: u32,
    /// Seconds since 1970, and billionths of a second.
    pub modified: (i64, i64),
    pub flags: u32,
    pub id: u64,
    pub mounted: u32,
    pub names: u32,
    pub length: u64,
    pub allocated: u64,
}

struct Fields<'a> {
    all: &'a [u8],
    at: usize,
}

impl<'a> Fields<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let field = self.all.get(self.at..)?.first_chunk()?;
        self.at += N;
        Some(*field)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_ne_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_ne_bytes)
    }

    /// The name is elsewhere. Here is only how far away and how long it is,
    /// with a zero at the end.
    fn name(&mut self) -> Option<&'a [u8]> {
        let here = self.at;
        let from = here.checked_add_signed(self.u32()?.cast_signed() as isize)?;
        let length = self.u32()? as usize;
        self.all.get(from..from.checked_add(length)?)?.split(|&b| b == 0).next()
    }
}

/// Goes through `count` entries. `None` means that the buffer is malformed.
pub fn parse<'a>(mut buffer: &'a [u8], count: usize, each: &mut dyn FnMut(&Entry<'a>)) -> Option<()> {
    for _ in 0..count {
        let length = Fields { all: buffer, at: 0 }.u32()? as usize;
        let (all, rest) = buffer.split_at_checked(length)?;
        buffer = rest;
        let mut f = Fields { all, at: 4 };
        let [common, _, folder, file, _] = [f.u32()?, f.u32()?, f.u32()?, f.u32()?, f.u32()?];
        let mut e = Entry::default();
        if common & ERROR != 0 {
            e.error = f.u32()?;
        }
        if common & NAME != 0 {
            e.name = f.name()?;
        }
        if common & DEVICE != 0 {
            e.device = f.u32()?;
        }
        if common & KIND != 0 {
            e.kind = f.u32()?;
        }
        if common & MODIFIED != 0 {
            e.modified = (f.u64()?.cast_signed(), f.u64()?.cast_signed());
        }
        if common & FLAGS != 0 {
            e.flags = f.u32()?;
        }
        if common & ID != 0 {
            e.id = f.u64()?;
        }
        if folder & MOUNTED != 0 {
            e.mounted = f.u32()?;
        }
        if file & NAMES != 0 {
            e.names = f.u32()?;
        }
        if file & ALLOCATED != 0 {
            e.allocated = f.u64()?;
        }
        if file & LENGTH != 0 {
            e.length = f.u64()?;
        }
        each(&e);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, groups: [u32; 3], fields: &[&[u8]]) -> Vec<u8> {
        let [common, folder, file] = groups;
        let mut e = Vec::new();
        for n in [0, common, 0, folder, file, 0] {
            e.extend(n.to_ne_bytes());
        }
        let after: usize = fields.iter().map(|f| f.len()).sum();
        if common & NAME != 0 {
            let error = if common & ERROR != 0 { 4 } else { 0 };
            e.extend_from_slice(&fields.concat()[..error]);
            e.extend(((8 + after - error) as u32).to_ne_bytes());
            e.extend((name.len() as u32 + 1).to_ne_bytes());
            e.extend_from_slice(&fields.concat()[error..]);
        }
        e.extend(name.bytes().chain([0]));
        e.resize(e.len().next_multiple_of(8), 0);
        let length = e.len() as u32;
        e[..4].copy_from_slice(&length.to_ne_bytes());
        e
    }

    #[test]
    fn listings_of_macos() {
        let u32 = |n: u32| n.to_ne_bytes();
        let u64 = |n: u64| n.to_ne_bytes();
        let common = COMMON & !ERROR;
        let start = |kind| [&u32(7)[..], &u32(kind), &u64(1000), &u64(500), &u32(9), &u64(42)].concat();
        let file = [start(1), [&u32(2)[..], &u64(8192), &u64(5000)].concat()].concat();
        let folder = [start(IS_FOLDER), u32(1).to_vec()].concat();
        let buffer = [
            entry("år.txt", [common, 0, FILE], &[&file]),
            entry("folder", [common, FOLDER, 0], &[&folder]),
            entry("locked", [RETURNED | ERROR | NAME, 0, 0], &[&u32(13)]),
        ]
        .concat();
        let read = |buffer: &[u8]| {
            let mut all = Vec::new();
            parse(buffer, 3, &mut |e| {
                all.push((String::from_utf8(e.name.to_vec()).unwrap(), Entry { name: b"", ..*e }))
            })
            .map(|()| all)
        };
        let known = Entry { device: 7, modified: (1000, 500), flags: 9, id: 42, ..Entry::default() };
        let expected = [
            ("år.txt".to_owned(), Entry { kind: 1, names: 2, allocated: 8192, length: 5000, ..known }),
            ("folder".to_owned(), Entry { kind: IS_FOLDER, mounted: 1, ..known }),
            ("locked".to_owned(), Entry { error: 13, ..Entry::default() }),
        ];
        assert_eq!(read(&buffer).unwrap(), expected);
        for length in 0..buffer.len() {
            assert!(read(&buffer[..length]).is_none(), "length {length}");
        }
    }
}
