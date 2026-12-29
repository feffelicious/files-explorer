//! Follows a volume while it is in use, through the journal that NTFS keeps of
//! all changes. The journal only says which files changed, so each of those is
//! then looked at again.

use fx_ntfs::{u16_at, u32_at, u64_at};

/// Reasons that also change the folder a file is in.
const IN_FOLDER: u32 = 0x100 | 0x200 | 0x1000 | 0x2000 | 0x1_0000;

/// A place in a volume's journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Position {
    /// A journal that is deleted and made anew gets another number.
    pub journal: u64,
    pub next: u64,
}

/// What one part of the journal says.
#[derive(Debug, Default)]
pub struct Read {
    /// Where to go on.
    pub next: u64,
    /// Files that changed and the folders this concerns, some of them often.
    pub records: Vec<u32>,
    /// Entries, whether they were of use or not.
    pub entries: usize,
}

/// Parses what Windows gives for a part of the journal, without the entries
/// from before `since`. `None` means it is malformed.
pub fn parse(buf: &[u8], since: u64, out: &mut Read) -> Option<()> {
    out.next = u64_at(buf, 0)?;
    let mut rest = buf.get(8..)?;
    while !rest.is_empty() {
        let len = u32_at(rest, 0)? as usize;
        let entry = rest.get(..len).filter(|_| len >= 60)?;
        // A later version may have longer numbers for files, in other places.
        if u16_at(entry, 4)? == 2 {
            out.entries += 1;
            if u64_at(entry, 32)? >= since {
                let (file, folder) = (u64_at(entry, 8)?, u64_at(entry, 16)?);
                out.records.extend(record(file));
                if u32_at(entry, 40)? & IN_FOLDER != 0 {
                    out.records.extend(record(folder));
                }
            }
        }
        rest = &rest[len..];
    }
    Some(())
}

fn record(reference: u64) -> Option<u32> {
    fx_ntfs::reference(reference).map(|(record, _)| record)
}

#[cfg(windows)]
pub use live::{Changes, Follower, Problem};

#[cfg(windows)]
mod live {
    use super::{Position, Read, parse};
    use crate::source::{AlignedBuf, Reader, Source};
    use crate::win::ioctl;
    use crate::{layout, mft, now};
    use fx_ntfs::{
        ATTR_ATTRIBUTE_LIST, AttrBody, Attributes, Batch, FIRST_USER_RECORD, Geometry, apply_fixups,
        parse_fixed, reference, u16_at, u32_at, u64_at,
    };
    use std::io;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00F4;
    const FSCTL_READ_USN_JOURNAL: u32 = 0x0009_00BB;
    const FSCTL_GET_NTFS_FILE_RECORD: u32 = 0x0009_0068;
    const ERROR_JOURNAL_DELETE_IN_PROGRESS: i32 = 1178;
    const ERROR_JOURNAL_NOT_ACTIVE: i32 = 1179;
    const ERROR_JOURNAL_ENTRY_DELETED: i32 = 1181;

    /// Entries do not cross these, so one always starts here.
    const PAGE: u64 = 4096;
    const BUFFER: usize = 1 << 20;
    /// Files to look at before the first of them are handed over.
    const AT_ONCE: usize = 8192;

    /// A scan reads the disk, but Windows may write to it what it did a while
    /// ago. So the journal is read from this long before the scan, in units of 100 ns ...
    const BEFORE: u64 = 60 * 10_000_000;
    /// ... though not more than so many bytes of it.
    const BEFORE_BYTES: u64 = 16 << 20;

    /// Why a volume can not be followed from a position.
    #[derive(Debug)]
    pub enum Problem {
        /// Windows does not keep a journal of this volume.
        NoJournal,
        /// The journal is not the one it was, or no longer goes back that far.
        TooOld,
        Other(io::Error),
    }

    impl From<io::Error> for Problem {
        fn from(e: io::Error) -> Self {
            match e.raw_os_error() {
                Some(ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS) => Self::NoJournal,
                Some(ERROR_JOURNAL_ENTRY_DELETED) => Self::TooOld,
                _ => Self::Other(e),
            }
        }
    }

    /// Files that may have changed.
    #[derive(Debug, Default)]
    pub struct Changes {
        /// In order, and each once.
        pub records: Vec<u32>,
        /// Those that exist, as they are now.
        pub now: Batch,
        /// Once these and all before them are applied, the journal counts from here.
        pub position: Position,
        /// Nothing more is known at the moment.
        pub up_to_date: bool,
    }

    #[derive(Debug)]
    pub struct Follower {
        source: Source,
        reader: Reader,
        geometry: Geometry,
        buffer: AlignedBuf,
        position: Position,
        /// How far back in time to go, for entries before `position`.
        since: u64,
        /// Known to have changed, but not looked at yet, the first ones last.
        waiting: Vec<u32>,
        /// Where the journal was read up to for these.
        reached: u64,
    }

    impl Follower {
        /// Goes on from `from`. Without that it starts with what happened just
        /// before, so open it before a scan and apply everything after it.
        pub fn open(source: &Source, from: Option<Position>) -> Result<Self, Problem> {
            let reader = source.open()?;
            let geometry = Geometry::parse(&reader.read_range(0, 512)?)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let mut out = vec![0; 128];
            let len = ioctl(reader.file(), FSCTL_QUERY_USN_JOURNAL, &[], &mut out)?;
            let field = |i| u64_at(&out[..len], i).ok_or_else(malformed);
            let (journal, first, next) = (field(0)?, field(8)?, field(16)?);
            let (start, since) = match from {
                Some(p) if p.journal != journal || p.next < first || p.next > next => {
                    return Err(Problem::TooOld);
                }
                Some(p) => (p.next, 0),
                None => {
                    let back = next.saturating_sub(BEFORE_BYTES) / PAGE * PAGE;
                    (back.max(first), now().saturating_sub(BEFORE))
                }
            };
            Ok(Self {
                source: source.clone(),
                reader,
                geometry,
                buffer: AlignedBuf::new(BUFFER),
                position: Position { journal, next: start },
                since,
                waiting: Vec::new(),
                reached: start,
            })
        }

        /// Looks at what has changed since the last time. Does not wait for
        /// changes: without any the result is empty.
        pub fn read(&mut self) -> Result<Changes, Problem> {
            if self.waiting.is_empty() {
                self.waiting = self.read_journal()?;
            }
            let rest = self.waiting.len().saturating_sub(AT_ONCE);
            let mut records = self.waiting.split_off(rest);
            records.reverse();
            if self.waiting.is_empty() {
                self.position.next = self.reached;
                self.since = 0;
            }
            Ok(Changes {
                now: self.look(&records)?,
                records,
                position: self.position,
                up_to_date: self.waiting.is_empty(),
            })
        }

        /// Reads the journal to its end. Gives each record once, the lowest last.
        fn read_journal(&mut self) -> Result<Vec<u32>, Problem> {
            let mut read = Read { next: self.position.next, ..Read::default() };
            loop {
                let from = read.next;
                let mut input = [0u32; 10];
                for (i, wide) in [(0, from), (8, self.position.journal)] {
                    input[i] = wide as u32;
                    input[i + 1] = (wide >> 32) as u32;
                }
                // Every reason to write an entry.
                input[2] = u32::MAX;
                let len = ioctl(self.reader.file(), FSCTL_READ_USN_JOURNAL, &input, self.buffer.as_mut())
                    .map_err(|e| self.explain(e))?;
                let entries = read.entries;
                parse(&self.buffer.as_mut()[..len], self.since, &mut read).ok_or_else(malformed)?;
                read.records.sort_unstable();
                read.records.dedup();
                if read.entries == entries || read.next <= from {
                    break;
                }
            }
            self.reached = read.next;
            if !read.records.is_empty() {
                // The file system changes its own files without telling. The MFT grows, for example.
                read.records.extend(0..FIRST_USER_RECORD);
                read.records.sort_unstable();
                read.records.dedup();
                read.records.reverse();
            }
            Ok(read.records)
        }

        /// Windows only says that a parameter is wrong if the journal is another one.
        fn explain(&self, e: io::Error) -> Problem {
            const ERROR_INVALID_PARAMETER: i32 = 87;
            if e.raw_os_error() != Some(ERROR_INVALID_PARAMETER) {
                return e.into();
            }
            match Self::open(&self.source, Some(self.position)) {
                Err(problem) => problem,
                Ok(_) => Problem::Other(e),
            }
        }

        /// Asks Windows for everything about the files with these numbers. Unlike the
        /// disk, it knows of changes at once.
        pub fn look(&self, records: &[u32]) -> io::Result<Batch> {
            const EACH: usize = 256;
            let threads = records.len().div_ceil(EACH).clamp(1, 8);
            let next = AtomicUsize::new(0);
            let all = Mutex::new(Ok(Batch::default()));
            let work = |reader: &Reader| -> io::Result<()> {
                let mut mine = Batch::default();
                // Windows wants room for a little more than it says.
                let mut out = vec![0; 64 + self.geometry.record_size as usize];
                while let Some(part) = records.chunks(EACH).nth(next.fetch_add(1, Relaxed)) {
                    for &record in part {
                        self.file(reader, record, &mut out, &mut mine)?;
                    }
                }
                if let Ok(all) = &mut *all.lock().unwrap() {
                    all.append(&mine);
                }
                Ok(())
            };
            std::thread::scope(|s| {
                for _ in 1..threads {
                    s.spawn(|| {
                        // Windows answers the questions on one handle one at a time.
                        if let Err(e) = self.source.open().and_then(|reader| work(&reader)) {
                            *all.lock().unwrap() = Err(e);
                        }
                    });
                }
                if let Err(e) = work(&self.reader) {
                    *all.lock().unwrap() = Err(e);
                }
            });
            all.into_inner().unwrap()
        }

        /// Adds a file to `out`, unless there is none with this number.
        fn file(&self, reader: &Reader, record: u32, buf: &mut [u8], out: &mut Batch) -> io::Result<()> {
            // It may change between two questions about it. If it keeps doing that,
            // there will be more about it in the journal.
            for _ in 0..4 {
                let Some(rec) = get(reader, record, buf)? else { return Ok(()) };
                let mut found = Batch::default();
                parse_fixed(rec, record, &self.geometry, &mut found);
                // What is left is part of another file.
                let Some(file) = found.files.first() else { return Ok(()) };
                let whole = Some((record, file.sequence));
                let list = Attributes::new(rec).flatten().find(|a| a.kind == ATTR_ATTRIBUTE_LIST);
                let others = match list.map(|a| a.body) {
                    None => Vec::new(),
                    Some(AttrBody::Resident(list)) => mft::list_records(list, record, |_| true),
                    Some(AttrBody::NonResident { .. }) => {
                        out.append(&layout::one(reader, record)?);
                        return Ok(());
                    }
                };
                let complete = others.into_iter().try_fold(true, |complete, other| {
                    let rec = get(reader, other, buf)?;
                    let rec = rec.filter(|rec| u64_at(rec, 32).and_then(reference) == whole);
                    if let Some(rec) = rec {
                        parse_fixed(rec, other, &self.geometry, &mut found);
                    }
                    io::Result::Ok(complete && rec.is_some())
                })?;
                if complete {
                    out.append(&found);
                    return Ok(());
                }
            }
            out.append(&layout::one(reader, record)?);
            Ok(())
        }
    }

    /// Gets a record from Windows, or nothing if it is not in use.
    fn get<'a>(reader: &Reader, record: u32, buf: &'a mut [u8]) -> io::Result<Option<&'a [u8]>> {
        let len = ioctl(reader.file(), FSCTL_GET_NTFS_FILE_RECORD, &[record, 0], buf)?;
        // Otherwise this is the closest one before it.
        if u64_at(&buf[..len], 0).and_then(reference).map(|(r, _)| r) != Some(record) {
            return Ok(None);
        }
        let end = 12 + u32_at(&buf[..len], 8).ok_or_else(malformed)? as usize;
        let rec = buf.get_mut(12..end.min(len)).ok_or_else(malformed)?;
        if rec.get(..4) != Some(b"FILE") || u16_at(rec, 22).is_none_or(|flags| flags & 1 == 0) {
            return Ok(None);
        }
        // Windows has done this already, so this finds nothing to do.
        let _ = apply_fixups(rec);
        Ok(Some(rec))
    }

    fn malformed() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, "unexpected answer about changes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(version: u16, file: u64, folder: u64, time: u64, reason: u32, name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (60 + name.len()).next_multiple_of(8);
        let mut e = Vec::new();
        e.extend((len as u32).to_le_bytes());
        e.extend(version.to_le_bytes());
        e.extend([0; 2]);
        for n in [file, folder, 4096, time] {
            e.extend(n.to_le_bytes());
        }
        e.extend(reason.to_le_bytes());
        e.extend([0; 12]);
        e.extend((name.len() as u16).to_le_bytes());
        e.extend(60u16.to_le_bytes());
        e.extend(name);
        e.resize(len, 0);
        e
    }

    fn sample() -> Vec<u8> {
        let mut buf = 8192u64.to_le_bytes().to_vec();
        buf.extend(entry(2, 1 << 48 | 70, 5 << 48 | 5, 10, 0x8000_0002, "grown.txt"));
        buf.extend(entry(2, 3 << 48 | 71, 9 << 48 | 80, 20, 0x100, "new"));
        buf.extend(entry(3, 72, 81, 30, 0x100, "of another version"));
        buf.extend(entry(2, 2 << 48 | 73, 9 << 48 | 82, 30, 0x8000_0200, "deleted"));
        buf
    }

    #[test]
    fn tells_which_files_and_folders_changed() {
        let read = |since| {
            let mut out = Read::default();
            parse(&sample(), since, &mut out).unwrap();
            assert_eq!((out.next, out.entries), (8192, 3));
            out.records
        };
        assert_eq!(read(0), [70, 71, 80, 73, 82]);
        assert_eq!(read(20), [71, 80, 73, 82]);
        assert_eq!(read(31), []);
    }

    #[test]
    fn truncated_buffers_are_rejected_without_panic() {
        let full = sample();
        let whole = full.iter().enumerate().skip(8).scan(8, |end, (at, _)| {
            if at == *end {
                *end += u32_at(&full, at).unwrap() as usize;
                return Some(Some(at));
            }
            Some(None)
        });
        let whole: Vec<usize> = whole.flatten().collect();
        assert_eq!(whole.len(), 4);
        for len in 0..full.len() {
            let result = parse(&full[..len], 0, &mut Read::default());
            assert_eq!(result.is_some(), whole.contains(&len), "length {len}");
        }
    }
}
