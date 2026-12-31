//! Follows a volume while it is in use, through the journal that NTFS keeps of
//! all changes. The journal only says which files changed, so each of those is
//! then looked at again.
#![cfg_attr(not(windows), allow(dead_code))]

use fx_ntfs::{Batch, u16_at, u32_at, u64_at};
use std::io;

/// Reasons that also change the folder a file is in.
const IN_FOLDER: u32 = 0x100 | 0x200 | 0x1000 | 0x2000 | 0x1_0000;

/// A place in a volume's journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Position {
    /// A journal that is deleted and made anew gets another number.
    pub journal: u64,
    pub next: u64,
}

/// One change to one file.
#[derive(Debug, Clone, Copy)]
struct Entry {
    file: u64,
    folder: u64,
    /// Its place in the journal.
    at: u64,
    time: u64,
    reason: u32,
}

/// Parses what Windows gives for a part of the journal, and says where to go
/// on. `None` means it is malformed.
fn parse(buf: &[u8], mut each: impl FnMut(Entry)) -> Option<u64> {
    let next = u64_at(buf, 0)?;
    let mut rest = buf.get(8..)?;
    while !rest.is_empty() {
        let len = u32_at(rest, 0)? as usize;
        let e = rest.get(..len).filter(|_| len >= 60)?;
        // A later version may have longer numbers for files, in other places.
        if u16_at(e, 4)? == 2 {
            each(Entry {
                file: u64_at(e, 8)?,
                folder: u64_at(e, 16)?,
                at: u64_at(e, 24)?,
                time: u64_at(e, 32)?,
                reason: u32_at(e, 40)?,
            });
        }
        rest = &rest[len..];
    }
    Some(next)
}

/// The files that an entry is about: the one that changed, and perhaps the folder it is in.
fn concerned(e: Entry) -> impl Iterator<Item = u32> {
    let folder = (e.reason & IN_FOLDER != 0).then_some(e.folder);
    [Some(e.file), folder].into_iter().flatten().filter_map(record)
}

fn record(reference: u64) -> Option<u32> {
    fx_ntfs::reference(reference).map(|(record, _)| record)
}

/// Files that may have changed.
#[derive(Debug, Default, Clone)]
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

/// Reasons why a volume cannot be followed, which more trying does not change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// Windows does not keep a journal of this volume.
    NoJournal,
    /// The journal is not the one it was, or no longer goes back that far.
    TooOld,
    /// The drive was about to be taken out, or is gone.
    Removed,
}

const ERROR_JOURNAL_DELETE_IN_PROGRESS: i32 = 1178;
const ERROR_JOURNAL_NOT_ACTIVE: i32 = 1179;
const ERROR_JOURNAL_ENTRY_DELETED: i32 = 1181;
const ERROR_DEVICE_REMOVED: i32 = 1617;

impl Problem {
    pub fn of(e: &io::Error) -> Option<Self> {
        match e.raw_os_error()? {
            ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS => Some(Self::NoJournal),
            ERROR_JOURNAL_ENTRY_DELETED => Some(Self::TooOld),
            ERROR_DEVICE_REMOVED => Some(Self::Removed),
            _ => None,
        }
    }
}

impl From<Problem> for io::Error {
    fn from(problem: Problem) -> Self {
        Self::from_raw_os_error(match problem {
            Problem::NoJournal => ERROR_JOURNAL_NOT_ACTIVE,
            Problem::TooOld => ERROR_JOURNAL_ENTRY_DELETED,
            Problem::Removed => ERROR_DEVICE_REMOVED,
        })
    }
}

#[cfg(windows)]
pub use live::{Follower, start};

#[cfg(windows)]
mod live {
    use super::{Changes, Entry, Position, Problem, concerned, parse};
    use crate::source::{AlignedBuf, Reader, Source};
    use crate::win::{ioctl, removal::Removal};
    use crate::{layout, mft, now};
    use fx_ntfs::{
        ATTR_ATTRIBUTE_LIST, AttrBody, Attributes, Batch, FILE_ATTRIBUTE_COMPRESSED,
        FILE_ATTRIBUTE_SPARSE_FILE, FIRST_USER_RECORD, Geometry, apply_fixups, parse_fixed, reference,
        u16_at, u32_at, u64_at,
    };
    use std::collections::{HashMap, HashSet};
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00F4;
    const FSCTL_READ_USN_JOURNAL: u32 = 0x0009_00BB;
    const FSCTL_GET_NTFS_FILE_RECORD: u32 = 0x0009_0068;

    /// Entries do not cross these, so one always starts here.
    const PAGE: u64 = 4096;
    const BUFFER: usize = 1 << 20;
    /// Files to look at before the first of them are handed over.
    const AT_ONCE: usize = 4096;

    /// A scan reads the disk, but Windows may write to it what it did a while
    /// ago. So the journal is read from this long before the scan, in units of 100 ns ...
    const BEFORE: u64 = 60 * 10_000_000;
    /// ... though not more than so many bytes of it.
    const BEFORE_BYTES: u64 = 16 << 20;

    /// Files that get their size on disk only when Windows writes what is in
    /// them from memory to the disk. The journal does not mention that, so they
    /// are looked at once more after so long.
    const WRITTEN_LATER: u32 = FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE;
    const LATER: Duration = Duration::from_secs(15);

    /// Windows' journal of a volume.
    #[derive(Debug)]
    struct Journal {
        reader: Reader,
        id: u64,
        /// The first entry that is still there, and where the next one will be.
        ends: [u64; 2],
        buffer: AlignedBuf,
    }

    impl Journal {
        fn open(source: &Source) -> io::Result<Self> {
            let reader = source.open()?;
            let mut out = vec![0; 128];
            let len = ioctl(reader.file(), FSCTL_QUERY_USN_JOURNAL, &[], &mut out)?;
            let field = |i| u64_at(&out[..len], i).ok_or_else(malformed);
            let (id, ends) = (field(0)?, [field(8)?, field(16)?]);
            Ok(Self { reader, id, ends, buffer: AlignedBuf::new(BUFFER) })
        }

        /// Goes through all entries from a position on, as long as `each` wants
        /// more. Says where to go on.
        fn read(&mut self, mut from: u64, mut each: impl FnMut(Entry) -> bool) -> io::Result<u64> {
            loop {
                let mut input = [0u32; 10];
                for (i, wide) in [(0, from), (8, self.id)] {
                    input[i] = wide as u32;
                    input[i + 1] = (wide >> 32) as u32;
                }
                // Every reason to write an entry.
                input[2] = u32::MAX;
                let len = ioctl(self.reader.file(), FSCTL_READ_USN_JOURNAL, &input, self.buffer.as_mut())?;
                let mut more = false;
                let next = parse(&self.buffer.as_mut()[..len], |entry| more = each(entry));
                let next = next.ok_or_else(malformed)?;
                if !more || next <= from {
                    return Ok(next.max(from));
                }
                from = next;
            }
        }
    }

    /// Where to follow from after a scan that starts now.
    pub fn start(source: &Source) -> io::Result<Position> {
        let mut journal = Journal::open(source)?;
        let [first, end] = journal.ends;
        let since = now().saturating_sub(BEFORE);
        let mut next = None;
        journal.read((end.saturating_sub(BEFORE_BYTES) / PAGE * PAGE).max(first), |entry| {
            if entry.time >= since {
                next.get_or_insert(entry.at);
            }
            next.is_none()
        })?;
        Ok(Position { journal: journal.id, next: next.unwrap_or(end) })
    }

    /// Tells what changes on a volume, until the drive is to be taken out.
    pub struct Follower {
        _removal: Option<Removal>,
        /// Closed by then.
        open: Arc<Mutex<Option<Open>>>,
    }

    impl Follower {
        /// Goes on from a position that [`start`] or an earlier [`Changes`] gave.
        pub fn open(source: &Source, from: Position) -> io::Result<Self> {
            let open = Arc::new(Mutex::new(Some(Open::new(source, from)?)));
            let to_close = open.clone();
            // This waits until nobody reads.
            let close = move || drop(lock(&to_close).take());
            let removal = lock(&open).as_ref().map(|o| Removal::of(o.journal.reader.file(), close));
            Ok(Self { _removal: removal.and_then(Result::ok), open })
        }

        /// Looks at what has changed since the last time. Does not wait for
        /// changes: without any the result is empty.
        pub fn read(&mut self) -> io::Result<Changes> {
            lock(&self.open).as_mut().ok_or(Problem::Removed)?.read()
        }
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[derive(Debug)]
    struct Open {
        source: Source,
        journal: Journal,
        geometry: Geometry,
        position: Position,
        /// Known to have changed, but not looked at yet, the first ones last.
        waiting: Vec<u32>,
        /// Where the journal was read up to for these.
        reached: u64,
        /// Those among them that did not change, but are looked at for the second time.
        second: HashSet<u32>,
        /// When to look at which files once more.
        later: HashMap<u32, Instant>,
    }

    impl Open {
        fn new(source: &Source, from: Position) -> io::Result<Self> {
            let journal = Journal::open(source)?;
            let [first, end] = journal.ends;
            if from.journal != journal.id || !(first..=end).contains(&from.next) {
                return Err(Problem::TooOld.into());
            }
            let geometry = Geometry::parse(&journal.reader.read_range(0, 512)?)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(Self {
                source: source.clone(),
                journal,
                geometry,
                position: from,
                waiting: Vec::new(),
                reached: from.next,
                second: HashSet::new(),
                later: HashMap::new(),
            })
        }

        fn read(&mut self) -> io::Result<Changes> {
            if self.waiting.is_empty() {
                self.waiting = self.read_journal().map_err(|e| self.explain(e))?;
                self.look_again();
            }
            let rest = self.waiting.len().saturating_sub(AT_ONCE);
            let mut records = self.waiting.split_off(rest);
            records.reverse();
            if self.waiting.is_empty() {
                self.position.next = self.reached;
            }
            let now = self.look(&records)?;
            let at = Instant::now() + LATER;
            for file in now.files.iter().filter(|f| f.attributes & WRITTEN_LATER != 0) {
                if !self.second.contains(&file.record) {
                    self.later.insert(file.record, at);
                }
            }
            Ok(Changes { now, records, position: self.position, up_to_date: self.waiting.is_empty() })
        }

        /// Adds the files whose time has come to those that have changed.
        fn look_again(&mut self) {
            let now = Instant::now();
            let changed: HashSet<u32> = self.waiting.iter().copied().collect();
            let due = self.later.extract_if(|_, at| *at <= now).map(|(record, _)| record);
            self.second = due.filter(|record| !changed.contains(record)).collect();
            self.waiting.extend(&self.second);
            self.waiting.sort_unstable_by(|a, b| b.cmp(a));
        }

        /// Reads the journal to its end. Gives each record once, the lowest last.
        fn read_journal(&mut self) -> io::Result<Vec<u32>> {
            let mut records = Vec::new();
            let mut most = 1 << 20;
            self.reached = self.journal.read(self.position.next, |entry| {
                records.extend(concerned(entry));
                // The same files come up again and again.
                if records.len() > most {
                    records.sort_unstable();
                    records.dedup();
                    most = records.len() * 2 + (1 << 20);
                }
                true
            })?;
            if !records.is_empty() {
                // The file system changes its own files without telling. The MFT grows, for example.
                records.extend(0..FIRST_USER_RECORD);
            }
            records.sort_unstable_by(|a, b| b.cmp(a));
            records.dedup();
            Ok(records)
        }

        /// Windows only says that a parameter is wrong if the journal is another one.
        fn explain(&self, e: io::Error) -> io::Error {
            match Journal::open(&self.source) {
                Ok(now) if now.id != self.position.journal || now.ends[0] > self.position.next => {
                    Problem::TooOld.into()
                }
                Err(new) if Problem::of(&new).is_some() => new,
                _ => e,
            }
        }

        /// Asks Windows for everything about the files with these numbers. Unlike the
        /// disk, it knows of changes at once.
        fn look(&self, records: &[u32]) -> io::Result<Batch> {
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
                if let Err(e) = work(&self.journal.reader) {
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
        let (mut times, mut records) = (Vec::new(), Vec::new());
        let next = parse(&sample(), |entry| {
            times.push((entry.at, entry.time));
            records.extend(concerned(entry));
        });
        assert_eq!(next, Some(8192));
        assert_eq!(times, [(4096, 10), (4096, 20), (4096, 30)]);
        assert_eq!(records, [70, 71, 80, 73, 82]);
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
            let result = parse(&full[..len], |_| {});
            assert_eq!(result.is_some(), whole.contains(&len), "length {len}");
        }
    }
}
