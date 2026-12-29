use fx_index::{NONE, Tree};
#[cfg(any(windows, test))]
use fx_ntfs::Batch;
use fx_volume::Source;
use fx_volume::mft::{Mft, Options, Scan};
use serde::Serialize;
use std::io::{self, Write};
use std::time::{Duration, Instant};

pub fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1e6).round() / 1e3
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
        }
    }
}

fn finish(start: Instant, open: Duration, mut scan: Scan) -> (Run, Tree) {
    let t = Instant::now();
    let tree = Tree::build(std::mem::take(&mut scan.batches));
    (Run::new(start, open, &scan, t.elapsed()), tree)
}

/// Scan by reading the MFT directly.
pub fn raw(source: &Source, options: Options) -> io::Result<(Run, Tree)> {
    let start = Instant::now();
    let mft = Mft::open(source)?;
    let open = start.elapsed();
    let scan = mft.scan(options)?;
    Ok(finish(start, open, scan))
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

/// Prints every node, for checking results against another tool.
pub fn list(mft: &Mft) -> io::Result<()> {
    let scan = mft.scan(Options { readers: 4, parsers: 4, chunk: 1 << 20, skip_unused: true })?;
    let tree = Tree::build(scan.batches);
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
    out.flush()?;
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
}
