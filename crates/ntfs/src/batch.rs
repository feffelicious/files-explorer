/// One file or directory, from its base record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileEntry {
    pub record: u32,
    pub sequence: u16,
    pub is_dir: bool,
    /// Windows `FILE_ATTRIBUTE_*` bits.
    pub attributes: u32,
    /// Last write time, as a Windows FILETIME.
    pub modified: u64,
    /// Length of the unnamed data stream.
    pub size: u64,
    /// Bytes of clusters allocated to all streams.
    pub allocated: u64,
}

/// One name of a file. Hard-linked files have several.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub record: u32,
    pub parent: u32,
    pub parent_sequence: u16,
    pub name_len: u16,
    /// Offset into [`Batch::names`].
    pub name_offset: u32,
}

/// What an extension record adds to its base record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub base: u32,
    pub base_sequence: u16,
    pub size: Option<u64>,
    pub allocated: u64,
}

/// Counts of records that did not parse cleanly, plus those skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stats {
    /// Records examined.
    pub seen: u64,
    /// Records not in use.
    pub free: u64,
    /// Records caught mid-write (fixup mismatch).
    pub torn: u64,
    /// Records with malformed attributes. What could be read is kept.
    pub damaged: u64,
}

impl Stats {
    pub fn add(&mut self, o: &Stats) {
        self.seen += o.seen;
        self.free += o.free;
        self.torn += o.torn;
        self.damaged += o.damaged;
    }
}

/// Parsed output for a range of records.
#[derive(Debug, Clone, Default)]
pub struct Batch {
    pub files: Vec<FileEntry>,
    pub links: Vec<Link>,
    pub parts: Vec<Part>,
    /// File names as WTF-8: UTF-8 that also allows the unpaired surrogates NTFS permits.
    pub names: Vec<u8>,
    /// Records caught mid-write, to be read again.
    pub torn: Vec<u32>,
    /// Folders whose contents could not be read.
    pub unreadable: Vec<u32>,
    pub stats: Stats,
}

impl Batch {
    pub fn with_capacity(records: usize) -> Self {
        Self {
            files: Vec::with_capacity(records),
            links: Vec::with_capacity(records),
            parts: Vec::new(),
            names: Vec::with_capacity(records * 24),
            ..Self::default()
        }
    }

    /// Adds a name given as UTF-16LE bytes. Returns false if the batch is full.
    #[inline]
    pub fn push_link(&mut self, record: u32, parent: u32, parent_sequence: u16, utf16: &[u8]) -> bool {
        let Ok(name_offset) = u32::try_from(self.names.len()) else {
            return false;
        };
        push_name(&mut self.names, utf16);
        let Ok(name_len) = u16::try_from(self.names.len() - name_offset as usize) else {
            self.names.truncate(name_offset as usize);
            return false;
        };
        self.links.push(Link { record, parent, parent_sequence, name_len, name_offset });
        true
    }
}

impl Batch {
    /// Adds the files of another, small batch. Its statistics are not added.
    pub fn append(&mut self, o: &Batch) {
        let base = self.names.len() as u32;
        assert!(self.names.len() + o.names.len() <= u32::MAX as usize, "batch is full");
        self.files.extend_from_slice(&o.files);
        self.links.extend(o.links.iter().map(|l| Link { name_offset: base + l.name_offset, ..*l }));
        self.parts.extend_from_slice(&o.parts);
        self.names.extend_from_slice(&o.names);
    }
}

/// Appends UTF-16LE bytes as WTF-8. A trailing odd byte is ignored.
#[inline]
pub fn push_name(out: &mut Vec<u8>, utf16: &[u8]) {
    let mut units = utf16.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).peekable();
    while let Some(u) = units.next() {
        if u < 0x80 {
            out.push(u as u8);
            continue;
        }
        let mut c = u32::from(u);
        if (0xD800..0xDC00).contains(&u)
            && let Some(low) = units.next_if(|n| (0xDC00..0xE000).contains(n))
        {
            c = 0x10000 + ((c - 0xD800) << 10) + (u32::from(low) - 0xDC00);
        }
        match c {
            0..0x800 => out.extend([0xC0 | (c >> 6) as u8, 0x80 | (c & 0x3F) as u8]),
            0x800..0x10000 => {
                out.extend([0xE0 | (c >> 12) as u8, 0x80 | ((c >> 6) & 0x3F) as u8, 0x80 | (c & 0x3F) as u8])
            }
            _ => out.extend([
                0xF0 | (c >> 18) as u8,
                0x80 | ((c >> 12) & 0x3F) as u8,
                0x80 | ((c >> 6) & 0x3F) as u8,
                0x80 | (c & 0x3F) as u8,
            ]),
        }
    }
}

/// Turns what [`push_name`] has made back into UTF-16.
pub fn wide_name(mut name: &[u8]) -> Vec<u16> {
    let mut out = Vec::with_capacity(name.len());
    loop {
        let valid = name.utf8_chunks().next().map_or("", |part| part.valid());
        out.extend(valid.encode_utf16());
        name = match &name[valid.len()..] {
            [] => return out,
            // One half of a character.
            [0xED, b @ 0xA0..0xC0, c @ 0x80..0xC0, rest @ ..] => {
                out.push(0xD000 | u16::from(b & 0x3F) << 6 | u16::from(c & 0x3F));
                rest
            }
            [_, rest @ ..] => {
                out.push(0xFFFD);
                rest
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(units: &[u16]) -> Vec<u8> {
        let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
        let mut out = Vec::new();
        push_name(&mut out, &bytes);
        out
    }

    #[test]
    fn valid_names_match_std() {
        for s in ["readme.txt", "Räksmörgås", "日本語", "🎬 film.mkv", "", "aé漢🎬z"] {
            assert_eq!(convert(&s.encode_utf16().collect::<Vec<_>>()), s.as_bytes());
        }
    }

    #[test]
    fn appending_moves_names_along() {
        let file = |record| FileEntry { record, ..Default::default() };
        let mut a = Batch { files: vec![file(1)], ..Default::default() };
        a.push_link(1, 5, 1, b"a\0b\0");
        let mut b = Batch { files: vec![file(2)], ..Default::default() };
        b.push_link(2, 5, 1, b"c\0");
        a.append(&b);
        assert_eq!(a.files.iter().map(|f| f.record).collect::<Vec<_>>(), [1, 2]);
        let l = a.links[1];
        assert_eq!((l.record, &a.names[l.name_offset as usize..]), (2, &b"c"[..]));
    }

    #[test]
    fn names_come_back_as_they_were() {
        let film: Vec<u16> = "aé漢🎬z".encode_utf16().collect();
        for units in
            [&film[..], &[], &[0xD800, 0x41], &[0xDC00], &[0xD83C, 0xD83C, 0xDFAC, 0xDFFF], &[0xD7FF, 0xE000]]
        {
            assert_eq!(wide_name(&convert(units)), units);
        }
        assert_eq!(wide_name(b"a\xFF\xEDb"), [0x61, 0xFFFD, 0xFFFD, 0x62]);
    }

    #[test]
    fn unpaired_surrogates_survive() {
        assert_eq!(convert(&[0xD800, 0x41]), [0xED, 0xA0, 0x80, 0x41]);
        assert_eq!(convert(&[0xDC00]), [0xED, 0xB0, 0x80]);
        assert_eq!(convert(&[0xD83C, 0xD83C, 0xDFAC]), [0xED, 0xA0, 0xBC, 0xF0, 0x9F, 0x8E, 0xAC]);
    }
}
