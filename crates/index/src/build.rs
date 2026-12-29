//! Turns batches of records into a [`Tree`], on several threads.
//!
//! Records refer to each other by number, and can come in any order. So first
//! every name gets a node and every file is noted under its number. Then the
//! nodes can be filled in, linked to their folders, and summed.

use crate::{Lost, NONE, SYSTEM_GROUP, Steps, Totals, Tree};
use fx_ntfs::{Batch, FILE_ATTRIBUTE_DIRECTORY, FIRST_USER_RECORD, FileEntry, ROOT_RECORD};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::thread::scope;
use std::time::Instant;

/// Fewer names than this are not worth starting threads for.
const WORTH_THREADS: usize = 20_000;

/// Hidden, system, folder.
const GROUP_ATTRIBUTES: u32 = 0x2 | 0x4 | FILE_ATTRIBUTE_DIRECTORY;

/// Numbers by record. Zero means none, so that new memory needs no filling in.
struct Lookup(Vec<AtomicU32>);

impl Lookup {
    fn new(records: usize) -> Self {
        Self(shared(vec![0; records]))
    }

    fn get(&self, record: u32) -> Option<u32> {
        self.0.get(record as usize)?.load(Relaxed).checked_sub(1)
    }

    /// Returns what was there before. The record must be one that exists.
    fn set(&self, record: u32, value: u32) -> Option<u32> {
        self.0[record as usize].swap(value + 1, Relaxed).checked_sub(1)
    }
}

/// The same memory, for use by several threads.
fn shared(all: Vec<u32>) -> Vec<AtomicU32> {
    all.into_iter().map(AtomicU32::new).collect()
}

/// All files of all batches, numbered through.
struct Files {
    batches: Vec<Vec<FileEntry>>,
    /// Number of the first file in each batch.
    first: Vec<u32>,
    by_record: Lookup,
}

impl Files {
    /// Neighbouring files are nearly always in the same batch, which `near` remembers.
    fn get(&self, record: u32, near: &mut usize) -> Option<&FileEntry> {
        let n = self.by_record.get(record)?;
        let inside = |b: usize| n.checked_sub(self.first[b]).and_then(|i| self.batches[b].get(i as usize));
        inside(*near).or_else(|| {
            *near = self.first.partition_point(|&f| f <= n) - 1;
            inside(*near)
        })
    }
}

/// The nodes that one thread fills in.
struct Part<'a> {
    first_node: u32,
    first_name: u32,
    parent: &'a mut [u32],
    parent_sequence: &'a mut [u16],
    sequence: &'a mut [u16],
    name_offset: &'a mut [u32],
    name_len: &'a mut [u16],
    record: &'a mut [u32],
    attributes: &'a mut [u32],
    modified: &'a mut [u64],
    size: &'a mut [u64],
    allocated: &'a mut [u64],
    files: &'a mut [u32],
    names: &'a mut [u8],
}

/// Notes how long each step takes.
struct Clock(Instant, Steps);

impl Clock {
    fn lap(&mut self, step: &'static str) {
        self.1.push((step, self.0.elapsed()));
        self.0 = Instant::now();
    }
}

pub fn build(mut batches: Vec<Batch>, threads: usize) -> (Tree, Steps) {
    let mut clock = Clock(Instant::now(), Vec::new());
    let links: usize = batches.iter().map(|b| b.links.len()).sum();
    let name_bytes: usize = batches.iter().map(|b| b.names.len()).sum();
    // The group of system files is one more.
    let most = NONE as usize - 2;
    assert!(links < most && name_bytes < most - SYSTEM_GROUP.len(), "too many files");
    let threads = if links < WORTH_THREADS { 1 } else { threads };
    let groups = split_evenly(&batches, links, threads);

    let mut t = Tree {
        parent: vec![0; links],
        name_offset: vec![0; links],
        name_len: vec![0; links],
        record: vec![0; links],
        sequence: vec![0; links],
        attributes: vec![0; links],
        modified: vec![0; links],
        size: vec![0; links],
        allocated: vec![0; links],
        files: vec![0; links],
        names: vec![0; name_bytes],
        root: NONE,
        ..Tree::default()
    };
    let mut parent_sequence = vec![0u16; links];
    let mut parts = Vec::with_capacity(threads);
    let mut rest = Part {
        first_node: 0,
        first_name: 0,
        parent: &mut t.parent,
        parent_sequence: &mut parent_sequence,
        sequence: &mut t.sequence,
        name_offset: &mut t.name_offset,
        name_len: &mut t.name_len,
        record: &mut t.record,
        attributes: &mut t.attributes,
        modified: &mut t.modified,
        size: &mut t.size,
        allocated: &mut t.allocated,
        files: &mut t.files,
        names: &mut t.names,
    };
    for g in &groups {
        parts.push(rest.split(&batches[g.clone()]));
    }

    let records = parallel(&groups, |g| highest_record(&batches[g.clone()])).into_iter().max().flatten();
    let records = records.map_or(0, |r| r as usize + 1);
    let mut files = Files { batches: Vec::new(), first: Vec::new(), by_record: Lookup::new(records) };
    let mut count = 0;
    for b in &mut batches {
        files.first.push(count);
        count += u32::try_from(b.files.len()).expect("fewer files than fit in 32 bits");
        files.batches.push(std::mem::take(&mut b.files));
    }
    // There are few of these. Everything else in the batches is freed as soon as it is copied.
    let continued: Vec<_> = batches.iter_mut().flat_map(|b| std::mem::take(&mut b.parts)).collect();
    let unreadable: Vec<_> = batches.iter_mut().flat_map(|b| std::mem::take(&mut b.unreadable)).collect();
    let mut batches = batches.into_iter();
    let totals = scope(|s| {
        let files = &files;
        let jobs = parts.iter_mut().zip(&groups).map(|(part, g)| {
            let batches: Vec<Batch> = batches.by_ref().take(g.len()).collect();
            s.spawn(move || part.copy(files, g.start, batches))
        });
        jobs.collect::<Vec<_>>().into_iter().map(join).collect::<Vec<_>>()
    });
    for part in totals {
        t.totals.add(&part);
    }

    clock.lap("copy");

    let nodes = Lookup::new(records);
    let mut linked = scope(|s| {
        let (files, nodes) = (&files, &nodes);
        let running: Vec<_> = parts.iter_mut().map(|p| s.spawn(move || p.fill(files, nodes))).collect();
        running.into_iter().flat_map(join).collect::<Vec<_>>()
    });
    drop(parts);
    clock.lap("fill");
    linked.sort_unstable();
    linked.dedup();
    charge_links(&mut t, &linked, &nodes);
    t.totals.extra_links = linked.chunk_by(|a, b| a.0 == b.0).map(|names| names.len() as u64 - 1).sum();

    // Records that continue a file described elsewhere.
    let mut near = 0;
    for part in &continued {
        let Some(f) = files.get(part.base, &mut near).filter(|f| f.sequence == part.base_sequence) else {
            continue;
        };
        t.totals.allocated = t.totals.allocated.saturating_add(part.allocated);
        if let Some(n) = nodes.get(f.record) {
            let n = n as usize;
            t.allocated[n] = t.allocated[n].saturating_add(part.allocated);
            t.size[n] = part.size.unwrap_or(t.size[n]);
        }
    }
    t.unreadable = unreadable.iter().filter_map(|&r| nodes.get(r)).collect();
    t.unreadable.sort_unstable();
    clock.lap("hard links");
    // Giving back this much memory takes a while, and nothing depends on it.
    std::thread::spawn(move || drop(files));

    t.root = nodes.get(ROOT_RECORD).unwrap_or(NONE);
    let group = add_system_group(&mut t);
    parent_sequence.resize(t.len(), 0);
    resolve_parents(&mut t, &parent_sequence, &nodes, group, threads);
    drop((parent_sequence, nodes));

    clock.lap("folders");

    let placed = link_and_sum(&mut t, group, threads);
    t.totals.unplaced = (t.totals.files + t.totals.folders).saturating_sub(placed);
    let in_tree = t.allocated.get(t.root as usize).copied().unwrap_or(0);
    t.totals.unplaced_allocated = t.totals.allocated.saturating_sub(in_tree);
    clock.lap("sum");
    (t, clock.1)
}

fn join<T>(thread: std::thread::ScopedJoinHandle<'_, T>) -> T {
    thread.join().expect("building threads do not panic")
}

/// Runs `work` on every range at the same time.
fn parallel<T: Send>(ranges: &[Range<usize>], work: impl Fn(&Range<usize>) -> T + Sync) -> Vec<T> {
    if let [one] = ranges {
        return vec![work(one)];
    }
    scope(|s| {
        let work = &work;
        let running: Vec<_> = ranges.iter().map(|r| s.spawn(move || work(r))).collect();
        running.into_iter().map(join).collect()
    })
}

/// Ranges of neighbouring batches with about the same number of names in each.
fn split_evenly(batches: &[Batch], links: usize, threads: usize) -> Vec<Range<usize>> {
    let mut groups = Vec::with_capacity(threads);
    let (mut from, mut before) = (0, 0);
    for (i, b) in batches.iter().enumerate() {
        before += b.links.len();
        if before * threads >= links * (groups.len() + 1) && groups.len() + 1 < threads {
            groups.push(from..i + 1);
            from = i + 1;
        }
    }
    groups.push(from..batches.len());
    groups
}

fn highest_record(batches: &[Batch]) -> Option<u32> {
    batches.iter().flat_map(|b| &b.files).map(|f| f.record).max()
}

fn cut<'a, T>(rest: &mut &'a mut [T], len: usize) -> &'a mut [T] {
    let (head, tail) = std::mem::take(rest).split_at_mut(len);
    *rest = tail;
    head
}

impl<'a> Part<'a> {
    /// Takes the front off, as large as these batches need.
    fn split(&mut self, batches: &[Batch]) -> Part<'a> {
        let n = batches.iter().map(|b| b.links.len()).sum();
        let bytes = batches.iter().map(|b| b.names.len()).sum();
        let part = Part {
            first_node: self.first_node,
            first_name: self.first_name,
            parent: cut(&mut self.parent, n),
            parent_sequence: cut(&mut self.parent_sequence, n),
            sequence: cut(&mut self.sequence, n),
            name_offset: cut(&mut self.name_offset, n),
            name_len: cut(&mut self.name_len, n),
            record: cut(&mut self.record, n),
            attributes: cut(&mut self.attributes, n),
            modified: cut(&mut self.modified, n),
            size: cut(&mut self.size, n),
            allocated: cut(&mut self.allocated, n),
            files: cut(&mut self.files, n),
            names: cut(&mut self.names, bytes),
        };
        self.first_node += n as u32;
        self.first_name += bytes as u32;
        part
    }

    /// Copies the names and notes every file under its record number. `number` is that of the first batch.
    fn copy(&mut self, files: &Files, number: usize, batches: Vec<Batch>) -> Totals {
        let mut totals = Totals::default();
        let (mut at, mut name_at) = (0, 0);
        for (number, b) in (number..).zip(batches) {
            self.names[name_at..name_at + b.names.len()].copy_from_slice(&b.names);
            let names = self.first_name + name_at as u32;
            name_at += b.names.len();
            for l in &b.links {
                self.name_offset[at] = names + l.name_offset;
                self.name_len[at] = l.name_len;
                self.record[at] = l.record;
                // Record numbers, until all folders are known.
                self.parent[at] = l.parent;
                self.parent_sequence[at] = l.parent_sequence;
                at += 1;
            }
            for (n, f) in (files.first[number]..).zip(&files.batches[number]) {
                files.by_record.set(f.record, n);
                if f.is_dir {
                    totals.folders += 1;
                } else {
                    totals.files += 1;
                }
                totals.allocated = totals.allocated.saturating_add(f.allocated);
            }
            totals.stats.add(&b.stats);
        }
        totals
    }

    /// Fills in what is known about each name's file. Returns (record, node)
    /// for the names of files with several, some of them twice.
    fn fill(&mut self, files: &Files, nodes: &Lookup) -> Vec<(u32, u32)> {
        let mut linked = Vec::new();
        let mut near = 0;
        for i in 0..self.record.len() {
            let record = self.record[i];
            let Some(f) = files.get(record, &mut near) else { continue };
            self.sequence[i] = f.sequence;
            let dir = if f.is_dir { FILE_ATTRIBUTE_DIRECTORY } else { 0 };
            self.attributes[i] = f.attributes & !FILE_ATTRIBUTE_DIRECTORY | dir;
            self.modified[i] = f.modified;
            self.size[i] = f.size;
            self.allocated[i] = f.allocated;
            self.files[i] = u32::from(!f.is_dir);
            let node = self.first_node + i as u32;
            if let Some(other) = nodes.set(record, node) {
                linked.extend([(record, node), (record, other)]);
            }
        }
        linked
    }
}

/// Leaves the size of files with several names on just one of them. Best is
/// one outside `Windows\WinSxS`, which holds a second name for most of
/// Windows. After that the lowest folder number decides, so that the choice is
/// the same on every scan.
fn charge_links(t: &mut Tree, linked: &[(u32, u32)], nodes: &Lookup) {
    let store = find_store(t);
    // Whether a folder lies in WinSxS, by record number.
    let mut known: HashMap<u32, bool> = store.into_iter().map(|r| (r, true)).collect();
    let mut path = Vec::new();
    for names in linked.chunk_by(|a, b| a.0 == b.0) {
        let best = names.iter().min_by_key(|&&(_, node)| {
            let folder = t.parent[node as usize];
            let in_store = store.is_some() && in_store(t, nodes, folder, &mut known, &mut path);
            (in_store, folder, t.name(node), node)
        });
        let Some(&(record, best)) = best else { continue };
        for &(_, node) in names.iter().filter(|&&(_, node)| node != best) {
            let n = node as usize;
            (t.size[n], t.allocated[n], t.files[n]) = (0, 0, 0);
        }
        nodes.set(record, best);
    }
}

/// Record number of `Windows\WinSxS` below the root.
fn find_store(t: &Tree) -> Option<u32> {
    let child = |folder: u32, name: &[u8]| {
        let mut found = (0..t.len()).filter(|&n| {
            t.parent[n] == folder
                && usize::from(t.name_len[n]) == name.len()
                && t.is_dir(n as u32)
                && t.name(n as u32).eq_ignore_ascii_case(name)
        });
        found.next().map(|n| t.record[n])
    };
    child(child(ROOT_RECORD, b"Windows")?, b"WinSxS")
}

fn in_store(
    t: &Tree,
    nodes: &Lookup,
    folder: u32,
    known: &mut HashMap<u32, bool>,
    path: &mut Vec<u32>,
) -> bool {
    path.clear();
    let mut at = folder;
    let answer = loop {
        if let Some(&answer) = known.get(&at) {
            break answer;
        }
        // Damaged folders can contain each other. Marking them on the way ends the loop.
        known.insert(at, false);
        path.push(at);
        match nodes.get(at) {
            Some(n) if at != ROOT_RECORD => at = t.parent[n as usize],
            _ => break false,
        }
    };
    for &f in &*path {
        known.insert(f, answer);
    }
    answer
}

/// Adds the made-up folder for `$MFT` and the like, if there are any. Not yet linked to the root.
fn add_system_group(t: &mut Tree) -> Option<u32> {
    let any = (0..t.len()).any(|n| belongs_to_system(t.record[n], t.parent[n]));
    if t.root == NONE || !any {
        return None;
    }
    let node = t.len() as u32;
    t.name_offset.push(t.names.len() as u32);
    t.name_len.push(SYSTEM_GROUP.len() as u16);
    t.names.extend_from_slice(SYSTEM_GROUP.as_bytes());
    t.record.push(NONE);
    t.sequence.push(0);
    t.attributes.push(GROUP_ATTRIBUTES);
    t.parent.push(NONE);
    t.modified.push(0);
    t.size.push(0);
    t.allocated.push(0);
    t.files.push(0);
    Some(node)
}

pub fn belongs_to_system(record: u32, parent_record: u32) -> bool {
    record < FIRST_USER_RECORD && record != ROOT_RECORD && parent_record == ROOT_RECORD
}

/// Replaces record numbers of folders by their nodes.
fn resolve_parents(
    t: &mut Tree,
    parent_sequence: &[u16],
    nodes: &Lookup,
    group: Option<u32>,
    threads: usize,
) {
    let (record, sequence, attributes, root) = (&t.record, &t.sequence, &t.attributes, t.root);
    let resolve = |first: usize, parents: &mut [u32]| {
        let mut lost = Vec::new();
        for (node, parent) in (first..).zip(parents) {
            let folder = match record[node] {
                NONE => Some(root),
                ROOT_RECORD => None,
                r if group.is_some() && belongs_to_system(r, *parent) => group,
                _ => nodes.get(*parent).filter(|&p| {
                    let p = p as usize;
                    attributes[p] & FILE_ATTRIBUTE_DIRECTORY != 0 && sequence[p] == parent_sequence[node]
                }),
            };
            if folder.is_none() && record[node] != ROOT_RECORD {
                lost.push(Lost { node: node as u32, folder: *parent, sequence: parent_sequence[node] });
            }
            *parent = folder.unwrap_or(NONE);
        }
        lost
    };
    let chunk = t.parent.len().div_ceil(threads).max(1);
    if threads == 1 {
        t.lost = resolve(0, &mut t.parent);
        return;
    }
    t.lost = scope(|s| {
        let parts = t.parent.chunks_mut(chunk).enumerate();
        let running: Vec<_> =
            parts.map(|(i, parents)| s.spawn(move || resolve(i * chunk, parents))).collect();
        running.into_iter().flat_map(join).collect()
    });
}

/// Links children to their folders and sums from the bottom up. Returns how
/// many files and folders can be reached from the root.
///
/// First use of new memory costs more than the arithmetic here, so the sums go
/// straight into the final arrays. Shared between threads those have to be
/// atomic, but every folder is written by one thread only.
fn link_and_sum(t: &mut Tree, group: Option<u32>, threads: usize) -> u64 {
    let len = t.len();
    let size: Vec<_> = std::mem::take(&mut t.size).into_iter().map(AtomicU64::new).collect();
    let allocated: Vec<_> = std::mem::take(&mut t.allocated).into_iter().map(AtomicU64::new).collect();
    let files = shared(std::mem::take(&mut t.files));
    let next_sibling = shared(vec![0; len]);
    // For folders: how many of the folders inside are not summed yet.
    let waiting = shared(vec![0; len]);
    let mut first_child = vec![0; len];

    let add = |to: usize, from: usize| {
        let sum = |all: &[AtomicU64]| {
            all[to].store(all[to].load(Relaxed).saturating_add(all[from].load(Relaxed)), Relaxed);
        };
        sum(&size);
        sum(&allocated);
        files[to].store(files[to].load(Relaxed).saturating_add(files[from].load(Relaxed)), Relaxed);
    };
    let is_dir = |n: usize| t.attributes[n] & FILE_ATTRIBUTE_DIRECTORY != 0;
    let link = |from: usize, first: &mut [u32]| {
        first.fill(NONE);
        for (n, &parent) in t.parent.iter().enumerate() {
            let p = (parent as usize).wrapping_sub(from);
            if p < first.len() {
                next_sibling[n].store(first[p], Relaxed);
                first[p] = n as u32;
                if is_dir(n) {
                    waiting[from + p].store(waiting[from + p].load(Relaxed) + 1, Relaxed);
                } else {
                    add(from + p, n);
                }
            } else if parent == NONE && from == 0 {
                next_sibling[n].store(NONE, Relaxed);
            }
        }
        (from..from + first.len()).filter(|&n| is_dir(n)).collect::<Vec<_>>()
    };
    // Each thread looks at everything, but only deals with its own range of folders.
    let chunk = len.div_ceil(threads).max(1);
    let folders = scope(|s| {
        let (link, parts) = (&link, first_child.chunks_mut(chunk).enumerate());
        let running: Vec<_> = parts.map(|(i, first)| s.spawn(move || link(i * chunk, first))).collect();
        running.into_iter().flat_map(join).collect::<Vec<_>>()
    });

    const DONE: u32 = u32::MAX;
    for &folder in &folders {
        // Upwards for as long as nothing is missing. Folders in a loop, which
        // only damage can cause, wait for each other and are never summed.
        let mut n = folder;
        while waiting[n].load(Relaxed) == 0 {
            waiting[n].store(DONE, Relaxed);
            let p = t.parent[n] as usize;
            if p == NONE as usize {
                break;
            }
            add(p, n);
            waiting[p].store(waiting[p].load(Relaxed) - 1, Relaxed);
            n = p;
        }
    }
    t.size = size.into_iter().map(AtomicU64::into_inner).collect();
    t.allocated = allocated.into_iter().map(AtomicU64::into_inner).collect();
    t.files = files.into_iter().map(AtomicU32::into_inner).collect();
    t.first_child = first_child;
    t.next_sibling = next_sibling.into_iter().map(AtomicU32::into_inner).collect();

    // Folders without a way to the root are the ones in loops, plus whatever hangs below those or below nothing.
    let looping = |n: usize| waiting[n].load(Relaxed) != DONE;
    let mut lost = 0;
    let mut todo: Vec<usize> = folders.iter().copied().filter(|&n| looping(n)).collect();
    todo.extend(folders.iter().filter(|&&n| t.parent[n] == NONE && n != t.root as usize));
    while let Some(n) = todo.pop() {
        lost += 1;
        todo.extend(t.children(n as u32).map(|c| c as usize).filter(|&c| t.is_dir(c as u32) && !looping(c)));
    }
    let placed_folders = folders.len() - lost - usize::from(group.is_some());
    u64::from(t.files.get(t.root as usize).copied().unwrap_or(0)) + placed_folders as u64
}
