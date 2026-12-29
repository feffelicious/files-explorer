//! Whole-volume scan through `FSCTL_QUERY_FILE_LAYOUT`, a documented call that
//! returns names and stream sizes for every file.

use fx_ntfs::{
    ATTR_DATA, Batch, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_REPARSE_POINT, FileEntry, reference, u32_at, u64_at,
};

const NAME_PRIMARY: u32 = 1;
const NAME_DOS: u32 = 2;
const ATTR_INDEX_ROOT: u32 = 0x90;
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;

/// Parses one output buffer into `out`. `None` means it is malformed.
pub fn parse(buf: &[u8], out: &mut Batch) -> Option<()> {
    let count = u32_at(buf, 0)?;
    let mut at = u32_at(buf, 4)? as usize;
    for i in 0..count {
        let entry = buf.get(at..)?;
        file(entry, out)?;
        let next = u32_at(entry, 4)? as usize;
        if next == 0 {
            return (i + 1 == count).then_some(());
        }
        at = at.checked_add(next)?;
    }
    Some(())
}

fn file(entry: &[u8], out: &mut Batch) -> Option<()> {
    out.stats.seen += 1;
    let mut attributes = u32_at(entry, 12)?;
    let (record, sequence) = reference(u64_at(entry, 16)?)?;

    each(entry, u32_at(entry, 24)?, 0, |name| {
        // Windows gives a file a separate short DOS name; that is not a link.
        if u32_at(name, 4)? & (NAME_PRIMARY | NAME_DOS) != NAME_DOS {
            let (parent, parent_sequence) = reference(u64_at(name, 8)?)?;
            let len = u32_at(name, 16)? as usize;
            let text = name.get(24..24usize.checked_add(len)?)?;
            out.push_link(record, parent, parent_sequence, text).then_some(())?;
        }
        Some(())
    })?;

    let (mut size, mut allocated) = (0, 0u64);
    // Compressed with "compact", which also leaves the main stream empty.
    let mut compact = false;
    each(entry, u32_at(entry, 28)?, 4, |stream| {
        const RESIDENT_OR_EMPTY: u32 = 0x4 | 0x8;
        let kind = u32_at(stream, 36)?;
        let len = u32_at(stream, 44)? as usize;
        let id = stream.get(48..48usize.checked_add(len)?)?;
        if u32_at(stream, 8)? & RESIDENT_OR_EMPTY == 0 {
            allocated = allocated.saturating_add(u64_at(stream, 16)?);
        }
        // Identifiers look like ":name:$TYPE"; the unnamed stream is "::$DATA".
        if kind == ATTR_DATA && (id.is_empty() || id.starts_with(b":\0:\0")) {
            size = u64_at(stream, 24)?;
        }
        compact |= kind == ATTR_DATA && id.windows(12).any(|w| w == b"W\0o\0f\0C\0o\0m\0");
        if kind == ATTR_INDEX_ROOT && id.windows(8).any(|w| w == b"$\0I\x003\x000\0") {
            attributes |= FILE_ATTRIBUTE_DIRECTORY;
        }
        Some(())
    })?;

    let info = u32_at(entry, 32)? as usize;
    let modified = if info == 0 { 0 } else { u64_at(entry, info.checked_add(16)?)? };
    let is_dir = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    // Windows does not say here which service a reparse point belongs to.
    let elsewhere = attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) != 0;
    if !is_dir && elsewhere && allocated == 0 && size > 0 && !compact {
        attributes |= FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    }
    out.files.push(FileEntry { record, sequence, is_dir, attributes, modified, size, allocated });
    Some(())
}

/// Walks a chain of sub-entries. `next_at` is where each stores the offset to the next.
fn each(entry: &[u8], first: u32, next_at: usize, mut f: impl FnMut(&[u8]) -> Option<()>) -> Option<()> {
    if first == 0 {
        return Some(());
    }
    let mut at = first as usize;
    loop {
        let item = entry.get(at..)?;
        f(item)?;
        match u32_at(item, next_at)? {
            0 => return Some(()),
            next => at = at.checked_add(next as usize)?,
        }
    }
}

#[cfg(windows)]
pub(crate) use live::one;
#[cfg(windows)]
pub use live::scan;

#[cfg(windows)]
mod live {
    use super::parse;
    use crate::mft::Scan;
    use crate::source::{AlignedBuf, Reader, Source};
    use crate::win::ioctl;
    use fx_ntfs::Batch;
    use std::io;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    const FSCTL_QUERY_FILE_LAYOUT: u32 = 0x0009_0277;
    const ERROR_HANDLE_EOF: i32 = 38;
    const RESTART: u32 = 0x01;
    // Names, streams, extra info, and streams without clusters.
    const INCLUDE: u32 = 0x02 | 0x04 | 0x10 | 0x20;
    const FILTER_FILE_ID: u32 = 2;

    /// Asks about a single file. Gives an empty batch if there is none with this number.
    pub fn one(reader: &Reader, record: u32) -> io::Result<Batch> {
        const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
        const ERROR_MORE_DATA: i32 = 234;
        let mut size = 1 << 16;
        loop {
            let mut batch = Batch::default();
            match ask(reader, Some([record.into(); 2]), &mut AlignedBuf::new(size), &mut batch, |_, _| {}) {
                Ok(()) => return Ok(batch),
                // It has a lot of names or pieces.
                Err(e)
                    if matches!(e.raw_os_error(), Some(ERROR_INSUFFICIENT_BUFFER | ERROR_MORE_DATA))
                        && size < 1 << 26 =>
                {
                    size *= 4;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Asks about all files, or those with numbers in a range, both ends included.
    /// Tells `spent` how long Windows took for each answer, and how long it took to parse.
    fn ask(
        reader: &Reader,
        range: Option<[u64; 2]>,
        out: &mut AlignedBuf,
        batch: &mut Batch,
        mut spent: impl FnMut(Duration, Duration),
    ) -> io::Result<()> {
        let mut input = [0u32; 8];
        input[1] = INCLUDE | RESTART;
        if let Some(bounds) = range {
            input[0] = 1;
            input[2] = FILTER_FILE_ID;
            for (i, b) in bounds.into_iter().enumerate() {
                input[4 + 2 * i] = b as u32;
                input[5 + 2 * i] = (b >> 32) as u32;
            }
        }
        loop {
            let t = Instant::now();
            let len = match ioctl(reader.file(), FSCTL_QUERY_FILE_LAYOUT, &input, out.as_mut()) {
                Ok(n) => n,
                Err(e) if e.raw_os_error() == Some(ERROR_HANDLE_EOF) => return Ok(()),
                Err(e) => return Err(e),
            };
            let asked = t.elapsed();
            parse(&out.as_mut()[..len], batch)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unexpected file layout data"))?;
            spent(asked, t.elapsed() - asked);
            input[1] &= !RESTART;
        }
    }

    /// Scans with `threads` threads, each asking for its own ranges of file IDs.
    /// One thread asks for everything at once, without a filter.
    pub fn scan(source: &Source, records: u64, threads: usize, buffer: usize) -> io::Result<Scan> {
        let start = Instant::now();
        let ranges = if threads <= 1 { 1 } else { (threads as u64 * 8).min(records.max(1)) };
        let next = AtomicU64::new(0);
        let (asking, parsing) = (AtomicU64::new(0), AtomicU64::new(0));
        let done = Mutex::new(Vec::new());
        let error = Mutex::new(None);

        std::thread::scope(|s| {
            for _ in 0..threads.max(1) {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    let (mut asked, mut parsed) = (Duration::ZERO, Duration::ZERO);
                    let result = (|| -> io::Result<()> {
                        let mut out = AlignedBuf::new(buffer);
                        loop {
                            let r = next.fetch_add(1, Relaxed);
                            if r >= ranges {
                                return Ok(());
                            }
                            // A handle carries the position of its enumeration.
                            let reader = source.open()?;
                            let range =
                                (ranges > 1).then(|| [records * r / ranges, records * (r + 1) / ranges - 1]);
                            let mut batch = Batch::default();
                            ask(&reader, range, &mut out, &mut batch, |a, p| {
                                asked += a;
                                parsed += p;
                            })?;
                            mine.push((r, batch));
                        }
                    })();
                    if let Err(e) = result {
                        next.store(ranges, Relaxed);
                        error.lock().unwrap().get_or_insert(e);
                    }
                    done.lock().unwrap().extend(mine);
                    asking.fetch_add(asked.as_nanos() as u64, Relaxed);
                    parsing.fetch_add(parsed.as_nanos() as u64, Relaxed);
                });
            }
        });

        if let Some(e) = error.into_inner().unwrap() {
            return Err(e);
        }
        let mut done = done.into_inner().unwrap();
        done.sort_unstable_by_key(|(r, _)| *r);
        Ok(Scan {
            batches: done.into_iter().map(|(_, b)| b).collect(),
            bytes_read: 0,
            reread: 0,
            elapsed: start.elapsed(),
            reading: Duration::from_nanos(asking.into_inner()),
            parsing: Duration::from_nanos(parsing.into_inner()),
            ..Scan::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Buf(Vec<u8>);
    impl Buf {
        fn u32(&mut self, v: u32) -> &mut Self {
            self.0.extend(v.to_le_bytes());
            self
        }
        fn u64(&mut self, v: u64) -> &mut Self {
            self.0.extend(v.to_le_bytes());
            self
        }
        fn text(&mut self, s: &str) -> &mut Self {
            self.0.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
            self.0.resize(self.0.len().next_multiple_of(8), 0);
            self
        }
    }

    fn name(next: u32, flags: u32, parent: u64, s: &str) -> Vec<u8> {
        let mut b = Buf(vec![]);
        b.u32(next).u32(flags).u64(parent).u32(2 * s.len() as u32).u32(0).text(s);
        b.0
    }

    fn stream(next: u32, flags: u32, kind: u32, alloc: u64, eof: u64, id: &str) -> Vec<u8> {
        let mut b = Buf(vec![]);
        b.u32(2).u32(next).u32(flags).u32(0).u64(alloc).u64(eof);
        b.u32(0).u32(kind).u32(0).u32(2 * id.len() as u32).text(id);
        b.0
    }

    fn sample() -> Vec<u8> {
        let names = [name(40, 1, (2 << 48) | 5, "long name.txt"), name(0, 2, (2 << 48) | 5, "LONGNA~1.TXT")];
        assert_eq!(names[0].len(), 56);
        let mut names = names;
        names[0][0..4].copy_from_slice(&56u32.to_le_bytes());
        let streams = [
            stream(64, 0, 0x80, 8192, 5000, "::$DATA"),
            stream(72, 0, 0x80, 4096, 10, ":extra:$DATA"),
            stream(0, 4, 0xC0, 24, 24, "::$REPARSE_POINT"),
        ];
        assert_eq!((streams[0].len(), streams[1].len()), (64, 72));
        let first_stream = 40 + names.iter().map(Vec::len).sum::<usize>();
        let info = first_stream + streams.iter().map(Vec::len).sum::<usize>();

        let mut b = Buf(vec![]);
        b.u32(1).u32(16).u32(0).u32(0);
        b.u32(1).u32(0).u32(0).u32(0x20).u64((3 << 48) | 77);
        b.u32(40).u32(first_stream as u32).u32(info as u32).u32(0);
        b.0.extend(names.concat());
        b.0.extend(streams.concat());
        b.u64(1).u64(2).u64(3).u64(4).u64(0x20);
        b.0
    }

    #[test]
    fn parses_names_and_streams() {
        let mut out = Batch::default();
        parse(&sample(), &mut out).unwrap();
        assert_eq!(out.files.len(), 1);
        let f = out.files[0];
        assert_eq!((f.record, f.sequence, f.is_dir), (77, 3, false));
        assert_eq!((f.size, f.allocated, f.modified), (5000, 12288, 3));
        assert_eq!(out.links.len(), 1, "the DOS alias is not a link");
        assert_eq!(out.names, b"long name.txt");
    }

    #[test]
    fn online_only_files_are_marked() {
        let online = |attributes: u32, streams: &[Vec<u8>]| {
            let mut b = Buf(vec![]);
            b.u32(1).u32(16).u32(0).u32(0);
            b.u32(1).u32(0).u32(0).u32(attributes).u64((3 << 48) | 77);
            b.u32(0).u32(40).u32(0).u32(0);
            b.0.extend(streams.concat());
            let mut out = Batch::default();
            parse(&b.0, &mut out).unwrap();
            out.files[0].attributes & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS != 0
        };
        let empty = |next| stream(next, 0, 0x80, 0, 5000, "::$DATA");
        assert!(online(0x420, &[empty(0)]));
        assert!(!online(0x20, &[empty(0)]), "just a sparse file");
        assert!(!online(0x420, &[stream(0, 0, 0x80, 8192, 5000, "::$DATA")]));
        let small = stream(0, 4, 0x80, 0, 300, ":WofCompressedData:$DATA");
        assert!(!online(0x420, &[empty(64), small]), "compressed into the MFT record");
    }

    #[test]
    fn truncated_buffers_are_rejected_without_panic() {
        let full = sample();
        for len in 0..full.len() - 40 {
            assert!(parse(&full[..len], &mut Batch::default()).is_none(), "length {len}");
        }
    }
}
