use fx_index::{NONE, Tree};
use fx_ntfs::Batch;
use fx_volume::Source;
use fx_volume::mft::{Mft, Options, Scan};
use serde::Serialize;
use std::cmp::Ordering;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

pub fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1e6).round() / 1e3
}

/// The most memory this process has used so far, in bytes.
pub fn peak_memory() -> Option<u64> {
    #[cfg(windows)]
    return fx_volume::win::peak_memory();
    #[cfg(not(windows))]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
        Some(line.trim().strip_suffix(" kB")?.parse::<u64>().ok()? * 1024)
    }
}

/// Timings of one scan, from nothing to a finished tree with folder totals.
#[derive(Debug, Clone, Serialize)]
pub struct Run {
    pub total_ms: f64,
    /// Locating the MFT and reading its bitmap.
    pub open_ms: f64,
    /// Reading and parsing, which overlap.
    pub scan_ms: f64,
    /// Linking the tree and summing folder sizes.
    pub tree_ms: f64,
    /// Time spent waiting for the disk or for Windows, summed over threads.
    pub read_thread_ms: f64,
    /// Time spent parsing, summed over threads.
    pub parse_thread_ms: f64,
    /// Records caught mid-write that were right at a second look.
    pub reread: u64,
    /// Files that a walk had to ask about one by one.
    pub asked: u64,
    /// Time that took, summed over threads. Also part of `read_thread_ms`.
    pub ask_thread_ms: f64,
}

impl Run {
    fn new(start: Instant, open: Duration, scan: &Scan, tree: Duration) -> Self {
        Self {
            total_ms: ms(start.elapsed()),
            open_ms: ms(open),
            scan_ms: ms(scan.elapsed),
            tree_ms: ms(tree),
            read_thread_ms: ms(scan.reading),
            parse_thread_ms: ms(scan.parsing),
            reread: scan.reread,
            asked: scan.asked.files,
            ask_thread_ms: ms(scan.asked.time),
        }
    }
}

fn finish(start: Instant, open: Duration, mut scan: Scan) -> (Run, Tree) {
    let t = Instant::now();
    let tree = Tree::build(std::mem::take(&mut scan.batches));
    (Run::new(start, open, &scan, t.elapsed()), tree)
}

/// Scan by reading the MFT directly.
pub fn raw(source: &Source, options: impl Fn(&Mft) -> Options) -> io::Result<(Run, Tree)> {
    let start = Instant::now();
    let mft = Mft::open(source)?;
    let open = start.elapsed();
    let scan = mft.scan(options(&mft))?;
    Ok(finish(start, open, scan))
}

/// How long the pipes between helper and app take for the results of a scan,
/// if all of them are ready at once.
pub fn hand_over(batches: &[Batch]) -> io::Result<Duration> {
    let batches: std::sync::Arc<[Batch]> = batches.into();
    let all = batches.len();
    let session = fx_ipc::Session::local(move |_: char, sink: fx_volume::Sink<'_>| {
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..std::thread::available_parallelism().map_or(4, usize::from) {
                s.spawn(|| {
                    while let Some((order, batch)) = {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        batches.get(i).map(|b| (i as u32, b.clone()))
                    } {
                        let _ = sink(fx_volume::Piece { order, of: batches.len() as u32, batch });
                    }
                });
            }
        });
        Ok(fx_ipc::Done::default())
    })?;
    let pieces = std::sync::Mutex::new(Vec::with_capacity(all));
    let start = Instant::now();
    session.scan('C', &|piece| {
        pieces.lock().unwrap().push(piece);
        std::ops::ControlFlow::Continue(())
    })?;
    let spent = start.elapsed();
    assert_eq!(pieces.into_inner().unwrap().len(), all);
    Ok(spent)
}

/// Scan by asking Windows for the file layout.
#[cfg(windows)]
pub fn layout(source: &Source, threads: usize) -> io::Result<(Run, Tree)> {
    let start = Instant::now();
    let records = Mft::open(source)?.records();
    let open = start.elapsed();
    let scan = fx_volume::layout::scan(source, records, threads, 4 << 20)?;
    Ok(finish(start, open, scan))
}

/// Scan by listing every folder.
pub fn walk(root: &Path, threads: usize) -> io::Result<(Run, Tree)> {
    let start = Instant::now();
    let scan = fx_volume::walk::walk(root, threads)?;
    Ok(finish(start, Duration::ZERO, scan))
}

impl Run {
    /// Says what asking about single files cost, if there was any.
    pub fn asked(&self) -> Option<String> {
        let share = 100.0 * self.ask_thread_ms / self.read_thread_ms.max(f64::MIN_POSITIVE);
        let files = self.asked;
        (files > 0).then(|| {
            format!("{files} files compressed by Windows had to be asked about one by one: {share:.0}% of the time")
        })
    }
}

/// How far a walk (b) agrees with an MFT scan (a), name by name.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct WalkComparison {
    pub only_in_mft: u64,
    /// Bytes on disk of those, with everything inside them.
    pub only_in_mft_bytes: u64,
    pub only_in_walk: u64,
    pub size_differs: u64,
    pub allocated_differs: u64,
    /// Of files in both: bytes on disk that the walk reports too much, and too little.
    pub allocated_over: u64,
    pub allocated_under: u64,
    /// What the files with too little have in common.
    pub under: Vec<Under>,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Under {
    /// Of the attributes only "sparse", "reparse point" and "compressed".
    pub attributes: u32,
    /// The walk found nothing on disk at all.
    pub nothing: bool,
    pub files: u64,
    pub bytes: u64,
}

pub fn compare_walk(mft: &Tree, walk: &Tree) -> WalkComparison {
    let mut c = WalkComparison::default();
    let sorted = |t: &Tree, n: u32| {
        // What is in the made-up folder of system files, a walk does not see.
        let mut all: Vec<u32> = t.children(n).filter(|&c| !t.is_group(c)).collect();
        all.sort_unstable_by_key(|&c| t.name(c));
        all
    };
    let mut todo = vec![(mft.root, walk.root)];
    while let Some((a, b)) = todo.pop().filter(|&(a, b)| a != NONE && b != NONE) {
        let (left, right) = (sorted(mft, a), sorted(walk, b));
        let (mut l, mut r) = (left.iter().copied().peekable(), right.iter().copied().peekable());
        loop {
            let order = match (l.peek(), r.peek()) {
                (Some(&x), Some(&y)) => mft.name(x).cmp(walk.name(y)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => break,
            };
            let x = if order.is_le() { l.next() } else { None };
            let y = if order.is_ge() { r.next() } else { None };
            match (x, y) {
                (Some(x), Some(y)) if mft.is_dir(x) && walk.is_dir(y) => todo.push((x, y)),
                (Some(x), Some(y)) => {
                    // Which name of a hard-linked file carries its size can differ.
                    if mft.is_extra_link(x) || walk.is_extra_link(y) {
                        continue;
                    }
                    let (p, q) = (mft.allocated[x as usize], walk.allocated[y as usize]);
                    c.size_differs += u64::from(mft.size[x as usize] != walk.size[y as usize]);
                    c.allocated_differs += u64::from(p != q);
                    c.allocated_over += q.saturating_sub(p);
                    c.allocated_under += p.saturating_sub(q);
                    if p > q {
                        let key = (mft.attributes[x as usize] & 0xE00, q == 0);
                        let at = c.under.iter().position(|u| (u.attributes, u.nothing) == key);
                        let at = at.unwrap_or_else(|| {
                            c.under.push(Under { attributes: key.0, nothing: key.1, ..Under::default() });
                            c.under.len() - 1
                        });
                        c.under[at].files += 1;
                        c.under[at].bytes += p - q;
                    }
                }
                (Some(x), None) => {
                    c.only_in_mft += 1;
                    c.only_in_mft_bytes += mft.allocated[x as usize];
                }
                (None, _) => c.only_in_walk += 1,
            }
        }
    }
    c.under.sort_unstable_by_key(|u| std::cmp::Reverse(u.bytes));
    c
}

/// How far two scans of the same volume agree, file by file.
#[derive(Debug, Default, Serialize)]
pub struct Comparison {
    pub files_a: usize,
    pub files_b: usize,
    pub only_in_a: usize,
    pub only_in_b: usize,
    pub size_differs: usize,
    pub allocated_differs: usize,
    pub kind_differs: usize,
    pub links_differ: usize,
    pub allocated_a: u64,
    pub allocated_b: u64,
}

#[cfg(any(windows, test))]
#[derive(Default, Clone, PartialEq)]
struct Facts {
    present: bool,
    dir: bool,
    size: u64,
    allocated: u64,
    /// Order-independent digest of all names and their folders.
    links: u64,
}

#[cfg(any(windows, test))]
fn facts(batches: &[Batch]) -> Vec<Facts> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let len = batches.iter().flat_map(|b| &b.files).map(|f| f.record as usize + 1).max();
    let mut all = vec![Facts::default(); len.unwrap_or(0)];
    for f in batches.iter().flat_map(|b| &b.files) {
        let a = &mut all[f.record as usize];
        (a.present, a.dir, a.size, a.allocated) = (true, f.is_dir, f.size, f.allocated);
    }
    for b in batches {
        for p in &b.parts {
            if let Some(a) = all.get_mut(p.base as usize) {
                a.allocated += p.allocated;
                a.size = p.size.unwrap_or(a.size);
            }
        }
        for l in &b.links {
            if let Some(a) = all.get_mut(l.record as usize) {
                let start = l.name_offset as usize;
                let mut h = DefaultHasher::new();
                (l.parent, &b.names[start..start + usize::from(l.name_len)]).hash(&mut h);
                a.links = a.links.wrapping_add(h.finish());
            }
        }
    }
    all
}

#[cfg(any(windows, test))]
pub fn compare(a: &[Batch], b: &[Batch]) -> Comparison {
    let (mut a, mut b) = (facts(a), facts(b));
    let len = a.len().max(b.len());
    a.resize(len, Facts::default());
    b.resize(len, Facts::default());
    let mut c = Comparison::default();
    for (x, y) in a.iter().zip(&b) {
        c.files_a += usize::from(x.present);
        c.files_b += usize::from(y.present);
        c.allocated_a += x.allocated;
        c.allocated_b += y.allocated;
        match (x.present, y.present) {
            (true, false) => c.only_in_a += 1,
            (false, true) => c.only_in_b += 1,
            (true, true) => {
                c.size_differs += usize::from(x.size != y.size);
                c.allocated_differs += usize::from(x.allocated != y.allocated);
                c.kind_differs += usize::from(x.dir != y.dir);
                c.links_differ += usize::from(x.links != y.links);
            }
            _ => {}
        }
    }
    c
}

/// Prints everything on a volume, for checking results against another tool.
pub fn list(mft: &Mft) -> io::Result<()> {
    let scan = mft.scan(Options::suggested(mft))?;
    let tree = Tree::build(scan.batches);
    print(&tree)?;
    let t = &tree.totals;
    eprintln!(
        "mft_pieces {} files {} folders {} links {} allocated {} unplaced {} ({} bytes) torn {} damaged {} used {}",
        mft.fragments(),
        t.files,
        t.folders,
        t.extra_links,
        t.allocated,
        t.unplaced,
        t.unplaced_allocated,
        t.stats.torn,
        t.stats.damaged,
        mft.used_bytes()?
    );
    Ok(())
}

/// Prints every node.
pub fn print(tree: &Tree) -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut stack = vec![(tree.root, Vec::new())];
    while let Some((node, path)) = stack.pop() {
        if node == NONE {
            break;
        }
        let i = node as usize;
        if !tree.is_group(node) {
            let kind = if tree.is_dir(node) { "d" } else { "f" };
            write!(out, "{kind}\t{}\t{}\t", tree.size[i], tree.allocated[i])?;
            out.write_all(if path.is_empty() { b"/" } else { &path })?;
            out.write_all(b"\n")?;
        }
        for c in tree.children(node) {
            let mut p = path.clone();
            if !tree.is_group(c) {
                p.push(b'/');
                p.extend_from_slice(tree.name(c));
            }
            stack.push((c, p));
        }
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_ntfs::{FileEntry, Part};

    #[test]
    fn comparison_finds_each_kind_of_difference() {
        let file = |record, size, allocated| FileEntry { record, size, allocated, ..Default::default() };
        let mut a =
            Batch { files: vec![file(1, 5, 10), file(2, 5, 10), file(3, 5, 10)], ..Default::default() };
        let mut b = Batch { files: vec![file(3, 6, 10), file(1, 5, 4), file(4, 1, 1)], ..Default::default() };
        a.push_link(1, 5, 1, b"a\0");
        b.push_link(1, 5, 1, b"b\0");
        // Split over an extension record, but the same in total.
        b.parts.push(Part { base: 1, base_sequence: 0, size: None, allocated: 6 });
        let c = compare(&[a], &[b]);
        assert_eq!((c.files_a, c.files_b, c.only_in_a, c.only_in_b), (3, 3, 1, 1));
        assert_eq!((c.size_differs, c.allocated_differs, c.links_differ), (1, 0, 1));
    }

    #[test]
    fn walk_comparison_pairs_names() {
        let tree = |files: &[(u32, u32, &str, u64)]| {
            let mut b = Batch::default();
            for &(record, parent, name, allocated) in files {
                let is_dir = name.ends_with('/');
                b.files.push(FileEntry { record, is_dir, allocated, size: 7, ..Default::default() });
                let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
                b.push_link(record, parent, 0, &name);
            }
            Tree::build(vec![b])
        };
        let a = tree(&[
            (0, 5, "$MFT", 1000),
            (5, 5, "/", 0),
            (30, 5, "both/", 0),
            (31, 30, "same", 10),
            (32, 30, "differs", 50),
            (33, 5, "hidden/", 4),
            (34, 33, "inside", 6),
        ]);
        let b = tree(&[
            (5, 5, "/", 0),
            (60, 5, "both/", 0),
            (61, 60, "same", 10),
            (62, 60, "differs", 20),
            (63, 60, "new", 1),
        ]);
        let expected = WalkComparison {
            only_in_mft: 1,
            only_in_mft_bytes: 10,
            only_in_walk: 1,
            allocated_differs: 1,
            allocated_under: 30,
            under: vec![Under { attributes: 0, nothing: false, files: 1, bytes: 30 }],
            ..Default::default()
        };
        assert_eq!(compare_walk(&a, &b), expected);
    }
}
