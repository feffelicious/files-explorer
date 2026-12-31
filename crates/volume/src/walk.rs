//! Scan by listing every folder. Needs no administrator rights and works on
//! any file system, but Windows does not always keep the sizes in folder
//! listings current, so the result is an estimate.
//!
//! The output has the same form as an MFT scan's, with the starting folder in
//! the place of the volume's root.

use crate::mft::{Asked, Scan};
use crate::{Piece, Sink};
use fx_ntfs::{Batch, FILE_ATTRIBUTE_DIRECTORY, FIRST_USER_RECORD, FileEntry, ROOT_RECORD};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// One line of a folder listing.
pub(crate) struct Entry<'a> {
    /// UTF-16LE.
    pub name: &'a [u8],
    pub attributes: u32,
    pub modified: u64,
    pub size: u64,
    /// Missing if the listing gives nothing although the file has contents. Then it is
    /// either empty space throughout, or compressed by Windows and kept out of sight.
    pub allocated: Option<u64>,
    /// Identifies the file within its volume. Missing if the file cannot have other names.
    pub id: Option<u128>,
    /// A folder that is really there, and not a reference to another place.
    pub enter: bool,
}

/// What the walk has to know about the volume.
#[derive(Debug)]
pub(crate) struct Volume {
    /// The low 32 bits of file IDs are MFT record numbers.
    pub ntfs: bool,
    /// Smaller "allocations" are contents kept inside the MFT.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub cluster_size: u64,
    /// ID of the starting folder.
    pub root: Option<u128>,
}

#[cfg(target_os = "macos")]
pub(crate) use crate::mac::{Lister, real_path, size_on_disk, volume};
#[cfg(windows)]
pub(crate) use crate::win::{Lister, real_path, size_on_disk, volume};
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) use unix::{Lister, real_path, size_on_disk, volume};

struct Job {
    path: PathBuf,
    record: u32,
    sequence: u16,
}

/// What a walk leaves for listing some of its folders again.
#[derive(Debug)]
pub struct Known {
    pub(crate) root: PathBuf,
    pub(crate) volume: Volume,
    pub(crate) numbers: Numbers,
}

impl Known {
    /// Whether files have the same numbers in the next walk.
    pub fn lasts(&self) -> bool {
        matches!(self.numbers, Numbers::Ntfs { .. })
    }
}

/// Gives every file a number: its record number on NTFS, where files can have
/// several names all over the place, or else just the next one.
#[derive(Debug)]
pub(crate) enum Numbers {
    /// A bit for every record seen, in blocks of 2^20 that are made when needed.
    Ntfs {
        root: u32,
        seen: Vec<OnceLock<Vec<AtomicU64>>>,
    },
    Own {
        next: Arc<AtomicU32>,
        linked: Vec<Mutex<HashMap<u128, u32>>>,
    },
}

const BLOCK: usize = 1 << 20;
const SHARDS: usize = 64;

impl Numbers {
    fn new(volume: &Volume) -> io::Result<Self> {
        Ok(if let (true, Some(root)) = (volume.ntfs, volume.root) {
            Self::Ntfs {
                root: record_of(root)?,
                seen: (0..(1usize << 32) / BLOCK).map(|_| OnceLock::new()).collect(),
            }
        } else {
            let linked = (0..SHARDS).map(|_| Mutex::default()).collect();
            Self::Own { next: Arc::new(AtomicU32::new(FIRST_USER_RECORD)), linked }
        })
    }

    /// The file's record and sequence number, and whether this is the first time it is seen.
    fn number(&self, id: Option<u128>) -> io::Result<(u32, u16, bool)> {
        match self {
            Self::Ntfs { root, seen } => {
                let id = id.ok_or_else(|| io::Error::other("a file without an ID on an NTFS volume"))?;
                let record = record_of(id)?;
                let block = seen[record as usize / BLOCK]
                    .get_or_init(|| (0..BLOCK / 64).map(|_| AtomicU64::new(0)).collect());
                let (word, bit) = (record as usize % BLOCK / 64, 1u64 << (record % 64));
                let new = block[word].fetch_or(bit, Relaxed) & bit == 0;
                Ok(if record == *root { (ROOT_RECORD, 0, new) } else { (record, sequence_of(id), new) })
            }
            Self::Own { next, linked } => {
                let take = || {
                    let n = next.fetch_add(1, Relaxed);
                    if n < u32::MAX - 100_000 { Ok(n) } else { Err(io::Error::other("too many files")) }
                };
                let Some(id) = id else { return Ok((take()?, 0, true)) };
                let mut known = linked[(id ^ (id >> 64)) as usize % SHARDS].lock().unwrap();
                if let Some(&n) = known.get(&id) {
                    return Ok((n, 0, false));
                }
                let n = take()?;
                known.insert(id, n);
                Ok((n, 0, true))
            }
        }
    }

    /// The same for a file that is listed again. Nothing if only its name tells it apart.
    pub(crate) fn again(&self, id: Option<u128>) -> io::Result<Option<(u32, u16)>> {
        if let (Self::Own { .. }, None) = (self, id) {
            return Ok(None);
        }
        self.number(id).map(|(record, sequence, _)| Some((record, sequence)))
    }

    /// Where to take numbers from for files without any.
    pub(crate) fn next(&self) -> Arc<AtomicU32> {
        match self {
            Self::Own { next, .. } => next.clone(),
            Self::Ntfs { .. } => Arc::default(),
        }
    }
}

/// The high 16 bits of an NTFS file ID count how often the record was used.
fn sequence_of(id: u128) -> u16 {
    (id >> 48) as u16
}

/// The low 48 bits of an NTFS file ID are the record number.
fn record_of(id: u128) -> io::Result<u32> {
    u32::try_from(id as u64 & 0xFFFF_FFFF_FFFF).map_err(|_| io::Error::other("file ID out of range"))
}

/// Folders waiting for a thread without work.
#[derive(Default)]
struct Queue {
    jobs: Mutex<(Vec<Job>, usize)>,
    more: Condvar,
    hungry: AtomicUsize,
    failed: AtomicBool,
}

impl Queue {
    /// Waits for work. Gives nothing when all threads have run out of it.
    fn take(&self, threads: usize) -> Option<Job> {
        let mut state = self.jobs.lock().unwrap();
        state.1 += 1;
        self.hungry.store(state.1, Relaxed);
        loop {
            if self.failed.load(Relaxed) {
                return None;
            }
            if let Some(job) = state.0.pop() {
                state.1 -= 1;
                self.hungry.store(state.1, Relaxed);
                return Some(job);
            }
            if state.1 == threads {
                // Everyone waits, so nobody will bring more.
                self.more.notify_all();
                return None;
            }
            state = self.more.wait(state).unwrap();
            if state.1 == threads && state.0.is_empty() {
                return None;
            }
        }
    }

    /// Hands over half of `own`, the oldest, which tend to hold the most.
    fn share(&self, own: &mut Vec<Job>) {
        let half = own.len().div_ceil(2);
        let mut state = self.jobs.lock().unwrap();
        state.0.extend(own.drain(..half));
        drop(state);
        self.more.notify_all();
    }

    fn fail(&self) {
        // Holding the lock makes sure that nobody is between checking and waiting.
        let _state = self.jobs.lock().unwrap();
        self.failed.store(true, Relaxed);
        self.more.notify_all();
    }
}

/// How many files a thread collects before handing them over, and for how long at most.
const PIECE: usize = 4096;
const PIECE_TIME: Duration = Duration::from_millis(200);

/// Lists `root` and everything below it, without following links to other places.
pub fn walk(root: &Path, threads: usize) -> io::Result<Scan> {
    crate::collect(|sink| walk_into(root, threads, sink))
}

/// Like [`walk`], but hands over the results as they come. A folder can arrive
/// after what is inside it.
pub fn walk_into(root: &Path, threads: usize, sink: Sink<'_>) -> io::Result<Scan> {
    let start = Instant::now();
    // This also resolves a link given as the starting point.
    let root = std::fs::canonicalize(root)?;
    let volume = volume(&root)?;
    let numbers = Numbers::new(&volume)?;
    let threads = threads.max(1);
    let queue = Queue::default();
    let mut first = Batch::default();
    first.files.push(FileEntry {
        record: ROOT_RECORD,
        is_dir: true,
        attributes: FILE_ATTRIBUTE_DIRECTORY,
        ..Default::default()
    });
    first.push_link(ROOT_RECORD, ROOT_RECORD, 0, b".\0");
    let mut own = Vec::new();
    // Not being able to read the starting folder is an error, unlike for any other.
    let mut lister = Lister::new(&volume);
    let mut asked = Asked::default();
    let job = Job { path: root, record: ROOT_RECORD, sequence: 0 };
    list(&mut lister, &job, &numbers, &mut first, &mut own, &mut asked)??;
    queue.jobs.lock().unwrap().0 = own;

    let error = Mutex::new(None);
    let reading = AtomicU64::new(0);
    let asked = Mutex::new(asked);
    let order = AtomicU32::new(0);
    let hand_over = |batch| {
        let piece = Piece { order: order.fetch_add(1, Relaxed), of: 0, batch };
        if sink(piece).is_break() {
            error.lock().unwrap().get_or_insert(crate::stopped());
            queue.fail();
        }
    };
    hand_over(first);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut lister = Lister::new(&volume);
                let mut batch = Batch::default();
                let mut own: Vec<Job> = Vec::new();
                let mut spent = Duration::ZERO;
                let mut asked_here = Asked::default();
                let mut handed_over = Instant::now();
                while let Some(job) = own.pop().or_else(|| queue.take(threads)) {
                    let t = Instant::now();
                    match list(&mut lister, &job, &numbers, &mut batch, &mut own, &mut asked_here) {
                        // Deleted since its parent was listed.
                        Ok(Err(e)) if e.kind() == io::ErrorKind::NotFound => {}
                        Ok(Err(_)) => batch.unreadable.push(job.record),
                        Ok(Ok(())) => {}
                        Err(e) => {
                            error.lock().unwrap().get_or_insert(e);
                            queue.fail();
                            break;
                        }
                    }
                    spent += t.elapsed();
                    if batch.files.len() >= PIECE
                        || !batch.files.is_empty() && handed_over.elapsed() > PIECE_TIME
                    {
                        hand_over(std::mem::take(&mut batch));
                        handed_over = Instant::now();
                    }
                    if own.len() > 1 && queue.hungry.load(Relaxed) > 0 {
                        queue.share(&mut own);
                    }
                    if queue.failed.load(Relaxed) {
                        break;
                    }
                }
                if !queue.failed.load(Relaxed) {
                    hand_over(batch);
                }
                reading.fetch_add(spent.as_nanos() as u64, Relaxed);
                let mut asked = asked.lock().unwrap();
                asked.files += asked_here.files;
                asked.time += asked_here.time;
            });
        }
    });
    if let Some(e) = error.into_inner().unwrap() {
        return Err(e);
    }
    Ok(Scan {
        elapsed: start.elapsed(),
        reading: Duration::from_nanos(reading.into_inner()),
        asked: asked.into_inner().unwrap(),
        known: Some(Known { root: job.path, volume, numbers }),
        ..Scan::default()
    })
}

/// Adds the contents of one folder to `out` and the folders in it to `todo`.
/// The inner error is about this folder only, the outer one ends the walk.
fn list(
    lister: &mut Lister,
    job: &Job,
    numbers: &Numbers,
    out: &mut Batch,
    todo: &mut Vec<Job>,
    asked: &mut Asked,
) -> io::Result<io::Result<()>> {
    let mut problem = None;
    let result = lister.list(&job.path, &mut |e| {
        if problem.is_some() {
            return;
        }
        let (record, sequence, new) = match numbers.number(e.id) {
            Ok(n) => n,
            Err(e) => {
                problem = Some(e);
                return;
            }
        };
        let is_dir = e.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if is_dir && !new {
            // Moved while the walk went on, and seen in both places.
            return;
        }
        if new {
            out.stats.seen += 1;
            let allocated = e.allocated.unwrap_or_else(|| {
                let start = Instant::now();
                let bytes = size_on_disk(&child(&job.path, e.name));
                asked.files += 1;
                asked.time += start.elapsed();
                bytes
            });
            out.files.push(FileEntry {
                record,
                sequence,
                is_dir,
                attributes: e.attributes,
                modified: e.modified,
                size: if is_dir { 0 } else { e.size },
                allocated,
            });
        }
        out.push_link(record, job.record, job.sequence, e.name);
        if e.enter {
            todo.push(Job { path: child(&job.path, e.name), record, sequence });
        }
    });
    problem.map_or(Ok(result), Err)
}

#[cfg(windows)]
pub(crate) fn child(folder: &Path, name: &[u8]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let units: Vec<u16> = name.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    // Not `join`, which starts over at names like `C:`. Those are not allowed,
    // but a damaged or crafted volume can hold them.
    let mut path = folder.as_os_str().to_owned();
    if !path.as_encoded_bytes().ends_with(b"\\") {
        path.push("\\");
    }
    path.push(std::ffi::OsString::from_wide(&units));
    path.into()
}

/// How many threads suit the drive that holds `path`.
pub fn threads_for(path: &Path) -> usize {
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    #[cfg(windows)]
    match crate::win::drive_kind(path) {
        // More would only make the disk seek back and forth.
        crate::win::DriveKind::HardDisk => return 2,
        crate::win::DriveKind::Network => return 8,
        crate::win::DriveKind::Other => {}
    }
    let _ = path;
    if cfg!(target_os = "macos") {
        // Most of the time goes into waiting for the disk, which can do many things at once.
        return (cores * 2).clamp(12, 24);
    }
    cores.clamp(4, 32)
}

/// Just enough to develop and test the walk without Windows.
#[cfg(all(unix, not(target_os = "macos")))]
mod unix {
    use super::{Entry, Volume};
    use fx_ntfs::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    pub fn volume(_: &Path) -> io::Result<Volume> {
        Ok(Volume { ntfs: false, cluster_size: 512, root: None })
    }

    /// Folder listings always tell.
    pub fn size_on_disk(_: &Path) -> u64 {
        0
    }

    /// The path of a folder as it really is.
    pub fn real_path(folder: &Path) -> io::Result<PathBuf> {
        Ok(folder.to_owned())
    }

    pub struct Lister;

    impl Lister {
        pub fn new(_: &Volume) -> Self {
            Self
        }

        pub fn list(&mut self, folder: &Path, each: &mut dyn FnMut(Entry<'_>)) -> io::Result<()> {
            for entry in std::fs::read_dir(folder)? {
                let entry = entry?;
                let Ok(m) = entry.metadata() else { continue };
                let name: Vec<u8> =
                    entry.file_name().to_string_lossy().encode_utf16().flat_map(u16::to_le_bytes).collect();
                let link = if m.is_symlink() { FILE_ATTRIBUTE_REPARSE_POINT } else { 0 };
                each(Entry {
                    name: &name,
                    attributes: link | if m.is_dir() { FILE_ATTRIBUTE_DIRECTORY } else { 0x20 },
                    modified: (m.mtime() + 11_644_473_600) as u64 * 10_000_000,
                    size: m.size(),
                    allocated: Some(m.blocks() * 512),
                    id: (m.nlink() > 1 && !m.is_dir()).then_some(u128::from(m.ino())),
                    enter: m.is_dir(),
                });
            }
            Ok(())
        }
    }
}

#[cfg(unix)]
pub(crate) fn child(folder: &Path, name: &[u8]) -> PathBuf {
    let units: Vec<u16> = name.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    folder.join(String::from_utf16_lossy(&units))
}

/// The entries of a `FILE_ID_EXTD_DIR_INFO`, `FILE_ID_BOTH_DIR_INFO` or `FILE_FULL_DIR_INFO` buffer.
#[cfg(any(windows, test))]
pub(crate) mod listing {
    use super::Entry;
    use fx_ntfs::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT,
        is_cloud_tag, u32_at, u64_at,
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Form {
        /// 128-bit IDs. Only NTFS and ReFS have it.
        Extended,
        Both,
        /// Without IDs.
        Full,
    }

    /// Marks reparse points that stand for another file or folder.
    const NAME_SURROGATE: u32 = 0x2000_0000;

    /// `None` means the buffer is malformed.
    pub fn parse(
        buf: &[u8],
        form: Form,
        cluster_size: u64,
        want_ids: bool,
        each: &mut dyn FnMut(Entry<'_>),
    ) -> Option<()> {
        let mut at = 0usize;
        loop {
            let e = buf.get(at..)?;
            let (name_at, tag_at) = match form {
                Form::Extended => (88, 68),
                // Without a field of its own, the tag takes the place of the size of extended attributes.
                Form::Both => (104, 64),
                Form::Full => (68, 64),
            };
            let name = e.get(name_at..name_at + u32_at(e, 60)? as usize)?;
            if name != b".\0" && name != b".\0.\0" {
                let mut attributes = u32_at(e, 56)?;
                let (size, allocated) = (u64_at(e, 40)?, u64_at(e, 48)?);
                let is_dir = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                let tag = if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 { u32_at(e, tag_at)? } else { 0 };
                let allocated = match allocated {
                    0 if is_dir || size == 0 => Some(0),
                    0 if is_cloud_tag(tag) => {
                        attributes |= FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
                        Some(0)
                    }
                    0 => None,
                    // Contents kept inside the MFT are given with their length.
                    n if n < cluster_size => Some(0),
                    n => Some(n),
                };
                let id = match form {
                    Form::Extended => Some(u128::from(u64_at(e, 72)?) | u128::from(u64_at(e, 80)?) << 64),
                    Form::Both => Some(u128::from(u64_at(e, 96)?)),
                    Form::Full => None,
                };
                each(Entry {
                    name,
                    attributes,
                    modified: u64_at(e, 24)?,
                    size,
                    allocated,
                    id: id.filter(|&id| want_ids && id != 0),
                    enter: is_dir && tag & NAME_SURROGATE == 0,
                });
            }
            match u32_at(e, 0)? {
                0 => return Some(()),
                next => at = at.checked_add(next as usize)?,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::listing::Form;
    use super::*;
    use std::collections::BTreeMap;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("fx-walk-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Path below the starting folder -> (record, size), from all batches.
    fn paths(scan: &Scan) -> BTreeMap<String, (u32, u64)> {
        let mut size = HashMap::new();
        let mut names = HashMap::new();
        for b in &scan.batches {
            for f in &b.files {
                assert!(size.insert(f.record, f.size).is_none(), "every file comes once");
            }
            for l in &b.links {
                let name = &b.names[l.name_offset as usize..][..usize::from(l.name_len)];
                names
                    .entry(l.record)
                    .or_insert_with(Vec::new)
                    .push((l.parent, str::from_utf8(name).unwrap()));
            }
        }
        let mut out = BTreeMap::new();
        for (&record, links) in &names {
            for &(mut parent, name) in links.iter().filter(|_| record != ROOT_RECORD) {
                let mut path = name.to_owned();
                while parent != ROOT_RECORD {
                    let (up, name) = names[&parent][0];
                    path = format!("{name}/{path}");
                    parent = up;
                }
                out.insert(path, (record, size[&record]));
            }
        }
        out
    }

    #[test]
    fn finds_everything_once() {
        let temp = Temp::new("all");
        let at = |p: &str| temp.0.join(p);
        let mut expected = BTreeMap::new();
        for i in 0..60 {
            let folder = format!("folder {}/sub {i}/år", i % 7);
            std::fs::create_dir_all(at(&folder)).unwrap();
            for part in [&folder[..8], folder.rsplit_once('/').unwrap().0, &folder] {
                expected.insert(part.to_owned(), 0);
            }
            for j in 0..i % 9 {
                std::fs::write(at(&format!("{folder}/file {j}.txt")), vec![b'x'; i * 100 + j]).unwrap();
                expected.insert(format!("{folder}/file {j}.txt"), (i * 100 + j) as u64);
            }
        }
        std::fs::write(at("one"), b"hard link").unwrap();
        std::fs::hard_link(at("one"), at("folder 3/two")).unwrap();
        expected.extend([("one".to_owned(), 9), ("folder 3/two".to_owned(), 9)]);
        // Would go round in circles if followed. Not everyone may create these on Windows.
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&temp.0, at("folder 3/loop"));
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_dir(&temp.0, at("folder 3/loop"));
        let made = at("folder 3/loop").symlink_metadata().is_ok();
        for threads in [1, 2, 16] {
            let scan = walk(&temp.0, threads).unwrap();
            let mut found = paths(&scan);
            assert_eq!(found["one"].0, found["folder 3/two"].0);
            assert_eq!(found.remove("folder 3/loop").is_some(), made);
            let found: BTreeMap<_, _> = found.into_iter().map(|(p, (_, size))| (p, size)).collect();
            assert!(found == expected, "{threads} threads: {found:#?}");
            assert!(scan.batches.iter().all(|b| b.unreadable.is_empty()));
        }
    }

    /// Windows compresses parts of itself like this, and lists those files with nothing on disk.
    #[test]
    #[cfg(windows)]
    fn files_compressed_by_windows_have_a_size() {
        let temp = Temp::new("compact");
        let file = temp.0.join("file.bin");
        std::fs::write(&file, vec![b'x'; 1 << 20]).unwrap();
        let mut compact = std::process::Command::new("compact");
        // Wine does not have it.
        let Ok(out) = compact.args(["/c", "/exe:xpress4k"]).arg(&file).output() else { return };
        let scan = walk(&temp.0, 1).unwrap();
        let found = scan.batches.iter().flat_map(|b| &b.files).find(|f| f.size == 1 << 20).unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            (1..1 << 20).contains(&found.allocated),
            "{} bytes, asked {}: {text}",
            found.allocated,
            scan.asked.files
        );
    }

    #[test]
    #[cfg(windows)]
    fn names_cannot_lead_elsewhere() {
        let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        for (folder, name, expected) in [
            (r"\\?\D:\", "a", r"\\?\D:\a"),
            (r"\\?\D:\a", "b c", r"\\?\D:\a\b c"),
            (r"\\?\D:\a", "C:", r"\\?\D:\a\C:"),
        ] {
            assert_eq!(child(Path::new(folder), &utf16(name)).as_os_str(), expected);
        }
    }

    #[test]
    fn stops_when_told() {
        let temp = Temp::new("stop");
        for i in 0..200 {
            std::fs::create_dir_all(temp.0.join(format!("{i}/a/b"))).unwrap();
        }
        for threads in [1, 8] {
            let pieces = AtomicUsize::new(0);
            let result = walk_into(&temp.0, threads, &|_| {
                pieces.fetch_add(1, Relaxed);
                std::ops::ControlFlow::Break(())
            });
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert_eq!(pieces.into_inner(), 1, "nothing comes after stopping");
        }
    }

    #[test]
    fn a_missing_starting_folder_is_an_error() {
        let temp = Temp::new("missing");
        assert_eq!(walk(&temp.0.join("nothing"), 4).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(walk(&temp.0, 4).unwrap().batches.iter().map(|b| b.files.len()).sum::<usize>() == 1);
        std::fs::write(temp.0.join("file"), b"").unwrap();
        assert!(walk(&temp.0.join("file"), 4).is_err());
    }

    fn entry(
        form: Form,
        last: bool,
        name: &str,
        attributes: u32,
        tag: u32,
        allocated: u64,
        id: u64,
    ) -> Vec<u8> {
        let mut e = vec![0u8; 64];
        e[24..32].copy_from_slice(&77u64.to_le_bytes());
        e[40..48].copy_from_slice(&5000u64.to_le_bytes());
        e[48..56].copy_from_slice(&allocated.to_le_bytes());
        e[56..60].copy_from_slice(&attributes.to_le_bytes());
        e[60..64].copy_from_slice(&(2 * name.len() as u32).to_le_bytes());
        match form {
            Form::Extended => {
                e.extend([0; 4]);
                e.extend(tag.to_le_bytes());
                e.extend(id.to_le_bytes());
                e.extend([0; 8]);
            }
            Form::Both => {
                e.extend(tag.to_le_bytes());
                e.extend([0; 28]);
                e.extend(id.to_le_bytes());
            }
            Form::Full => e.extend(tag.to_le_bytes()),
        }
        e.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
        e.resize(e.len().next_multiple_of(8), 0);
        let next = if last { 0 } else { e.len() as u32 };
        e[0..4].copy_from_slice(&next.to_le_bytes());
        e
    }

    #[test]
    fn listing_buffers() {
        for form in [Form::Extended, Form::Both, Form::Full] {
            let buf = [
                entry(form, false, ".", 0x10, 0, 0, 1),
                entry(form, false, "file", 0x20, 0, 8192, 2),
                entry(form, false, "tiny", 0x20, 0, 504, 3),
                entry(form, false, "packed", 0x20, 0, 0, 7),
                entry(form, false, "junction", 0x410, 0xA000_0003, 0, 4),
                entry(form, false, "onedrv", 0x410, 0x9000_701A, 0, 5),
                entry(form, true, "cloud", 0x420, 0x9000_701A, 0, 6),
            ]
            .concat();
            let read = |buf: &[u8]| {
                let mut out = Vec::new();
                listing::parse(buf, form, 4096, true, &mut |e| {
                    let name: Vec<u16> =
                        e.name.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                    let online = e.attributes & 0x40_0000 != 0;
                    out.push((String::from_utf16(&name).unwrap(), e.allocated, e.enter, online, e.id));
                    assert_eq!((e.size, e.modified), (5000, 77));
                })
                .map(|()| out)
            };
            let id = |n: u128| (form != Form::Full).then_some(n);
            let expected = [
                ("file", Some(8192), false, false, id(2)),
                ("tiny", Some(0), false, false, id(3)),
                ("packed", None, false, false, id(7)),
                ("junction", Some(0), false, false, id(4)),
                ("onedrv", Some(0), true, false, id(5)),
                ("cloud", Some(0), false, true, id(6)),
            ];
            let found = read(&buf).unwrap();
            assert!(found.iter().map(|f| (&f.0[..], f.1, f.2, f.3, f.4)).eq(expected), "{form:?} {found:?}");
            for len in 0..buf.len() - 16 {
                assert!(read(&buf[..len]).is_none(), "{form:?}, length {len}");
            }
        }
    }

    #[test]
    fn numbers_on_ntfs_are_record_numbers() {
        let id = |sequence: u128, record: u128| sequence << 48 | record;
        let v = Volume { ntfs: true, cluster_size: 4096, root: Some(id(3, 900)) };
        let numbers = Numbers::new(&v).unwrap();
        assert_eq!(numbers.number(Some(id(4, 77))).unwrap(), (77, 4, true));
        assert_eq!(numbers.number(Some(id(4, 77))).unwrap(), (77, 4, false));
        assert_eq!(numbers.again(Some(id(5, 77))).unwrap(), Some((77, 5)));
        assert_eq!(numbers.number(Some(id(3, 900))).unwrap(), (ROOT_RECORD, 0, true));
        assert_eq!(numbers.number(Some(id(1, 0xFFFF_FFF0))).unwrap(), (0xFFFF_FFF0, 1, true));
        assert!(numbers.number(Some(id(1, 1 << 40))).is_err());
        assert!(numbers.number(None).is_err());
    }
}
