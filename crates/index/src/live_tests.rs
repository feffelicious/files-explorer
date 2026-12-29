//! Thousands of random file operations, after which the tree must be the same
//! as a new one.

use super::*;
use crate::Totals;
use fx_ntfs::Part;
use std::collections::{BTreeMap, BTreeSet};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<T: Copy>(&mut self, all: &[T]) -> Option<T> {
        (!all.is_empty()).then(|| all[self.below(all.len())])
    }
}

#[derive(Clone, Default)]
struct Record {
    sequence: u16,
    in_use: bool,
    dir: bool,
    size: u64,
    allocated: u64,
    modified: u64,
    names: Vec<(u32, String)>,
}

/// A file system in memory, with a journal.
struct Model {
    records: Vec<Record>,
    /// Numbers of the records that changed, in order.
    journal: Vec<u32>,
    rng: Rng,
    clock: u64,
    named: u32,
}

const WINDOWS: u32 = 24;
const STORE: u32 = 25;

impl Model {
    fn new(seed: u64) -> Self {
        let mut records = vec![Record::default(); 26];
        let dir = |parent, name: &str| Record {
            sequence: 1,
            in_use: true,
            dir: true,
            allocated: 4096,
            names: vec![(parent, name.to_owned())],
            ..Default::default()
        };
        records[0] = Record { dir: false, size: 9000, allocated: 12288, ..dir(ROOT_RECORD, "$MFT") };
        records[ROOT_RECORD as usize] = Record { sequence: 5, ..dir(ROOT_RECORD, ".") };
        records[11] = dir(ROOT_RECORD, "$Extend");
        records[WINDOWS as usize] = dir(ROOT_RECORD, "Windows");
        records[STORE as usize] = dir(WINDOWS, "WinSxS");
        Self { records, journal: Vec::new(), rng: Rng(seed), clock: 1, named: 0 }
    }

    fn all(&self, dir: bool) -> Vec<u32> {
        let is = |&r: &u32| self.records[r as usize].in_use && self.records[r as usize].dir == dir;
        (0..self.records.len() as u32).filter(is).collect()
    }

    /// Folders and files that the operations leave alone are the first ones.
    fn movable(&self, dir: bool) -> Vec<u32> {
        self.all(dir).into_iter().filter(|&r| r > STORE).collect()
    }

    fn name(&mut self) -> String {
        self.named += 1;
        let n = self.named;
        match self.rng.below(4) {
            0 => format!("{n}"),
            1 => format!("a much longer name than the others have, so that it needs a new place {n}"),
            _ => format!("Räksmörgås {n}.txt"),
        }
    }

    /// Notes that a record and the folders its names are in have changed.
    fn changed(&mut self, record: u32) {
        self.clock += 1;
        self.records[record as usize].modified = self.clock;
        self.journal.push(record);
        for (parent, _) in self.records[record as usize].names.clone() {
            self.touch(parent);
        }
    }

    fn touch(&mut self, folder: u32) {
        let r = &mut self.records[folder as usize];
        r.modified = self.clock;
        r.allocated = 4096 * (1 + self.clock % 3);
        self.journal.push(folder);
    }

    fn create(&mut self, dir: bool) {
        let free: Vec<u32> =
            (STORE + 1..self.records.len() as u32).filter(|&r| !self.records[r as usize].in_use).collect();
        // Nearly always the first free one, as on a real drive.
        let record = free.first().copied().filter(|_| self.rng.below(10) > 0).unwrap_or_else(|| {
            self.records.push(Record::default());
            self.records.len() as u32 - 1
        });
        self.create_in(record, dir);
    }

    fn create_in(&mut self, record: u32, dir: bool) {
        let parent = self.folder();
        let name = self.name();
        let size = self.rng.next() % 100_000;
        let r = &mut self.records[record as usize];
        *r = Record {
            sequence: r.sequence.wrapping_add(1).max(1),
            in_use: true,
            dir,
            size: if dir { 0 } else { size },
            allocated: if dir { 4096 } else { size.next_multiple_of(4096) },
            modified: 0,
            names: vec![(parent, name)],
        };
        self.changed(record);
    }

    /// With everything inside, one after the other, the way Explorer does it.
    fn delete(&mut self, record: u32) {
        let inside: Vec<u32> = (0..self.records.len() as u32)
            .filter(|&r| self.records[r as usize].names.iter().any(|(p, _)| *p == record) && r != record)
            .collect();
        for r in inside {
            self.unlink(r, record);
        }
        for (parent, _) in std::mem::take(&mut self.records[record as usize].names) {
            self.touch(parent);
        }
        self.records[record as usize].in_use = false;
        self.journal.push(record);
    }

    /// Removes the names in one folder.
    fn unlink(&mut self, record: u32, folder: u32) {
        let r = &mut self.records[record as usize];
        if r.dir || r.names.iter().all(|(p, _)| *p == folder) {
            return self.delete(record);
        }
        r.names.retain(|(p, _)| *p != folder);
        self.touch(folder);
        self.changed(record);
    }

    fn is_inside(&self, mut folder: u32, of: u32) -> bool {
        while folder != of && folder != ROOT_RECORD {
            folder = self.records[folder as usize].names[0].0;
        }
        folder == of
    }

    fn folder(&mut self) -> u32 {
        let all = self.all(true);
        // Many files have a second name in the component store.
        if self.rng.below(4) == 0 {
            let store: Vec<u32> = all.iter().copied().filter(|&f| self.is_inside(f, STORE)).collect();
            return self.rng.pick(&store).unwrap();
        }
        self.rng.pick(&all).unwrap()
    }

    fn put(&mut self, record: u32, folder: u32) {
        let from = std::mem::replace(&mut self.records[record as usize].names[0].0, folder);
        self.touch(from);
        self.changed(record);
    }

    /// Two folders, one in the other, change places.
    fn swap(&mut self) {
        let inner = self.movable(true).into_iter().filter(|&f| self.records[f as usize].names[0].0 > STORE);
        let Some(inner) = self.rng.pick(&inner.collect::<Vec<_>>()) else { return };
        let outer = self.records[inner as usize].names[0].0;
        let above = self.records[outer as usize].names[0].0;
        self.put(inner, above);
        self.put(outer, inner);
    }

    /// A new folder takes the record of an old one, and something moves in at once.
    fn replace(&mut self) {
        let (Some(old), Some(file)) =
            (self.rng.pick(&self.movable(true)), self.rng.pick(&self.movable(false)))
        else {
            return;
        };
        // Has news of its own already, so it may be read before the folder is.
        self.changed(file);
        self.delete(old);
        self.create_in(old, true);
        if self.records[file as usize].in_use {
            self.put(file, old);
        }
    }

    fn step(&mut self) {
        let (files, folders) = (self.movable(false), self.movable(true));
        let any = if self.rng.below(3) == 0 { &folders } else { &files };
        let Some(record) = self.rng.pick(any) else { return self.create(true) };
        let r = record as usize;
        match self.rng.below(14) {
            12 => self.swap(),
            13 => self.replace(),
            0..=2 => self.create(false),
            3 => self.create(true),
            4 | 5 => self.delete(record),
            // Move, and often under another name.
            6 | 7 => {
                let to = self.folder();
                if self.records[r].dir && self.is_inside(to, record) {
                    return;
                }
                let which = self.rng.below(self.records[r].names.len());
                let from = self.records[r].names[which].0;
                self.records[r].names[which].0 = to;
                if self.rng.below(2) == 0 {
                    self.records[r].names[which].1 = self.name();
                }
                self.touch(from);
                self.changed(record);
            }
            // Another name, sometimes in the same folder.
            8 | 9 if !self.records[r].dir => {
                let same = self.records[r].names[0].0;
                let to = if self.rng.below(3) == 0 { same } else { self.folder() };
                let name = self.name();
                self.records[r].names.push((to, name));
                self.changed(record);
            }
            10 if self.records[r].names.len() > 1 => {
                let which = self.rng.below(self.records[r].names.len());
                let (folder, _) = self.records[r].names.remove(which);
                self.touch(folder);
                self.changed(record);
            }
            _ if !self.records[r].dir => {
                let size = self.rng.next() % 100_000;
                self.records[r].size = size;
                self.records[r].allocated = size.next_multiple_of(4096);
                self.changed(record);
            }
            _ => self.changed(record),
        }
    }

    /// What is in these records now. Some files are described in two parts.
    fn read(&self, records: impl IntoIterator<Item = u32>) -> Batch {
        let mut b = Batch::default();
        for record in records {
            let r = &self.records[record as usize];
            if !r.in_use {
                continue;
            }
            let split = record % 7 == 3 && !r.dir;
            b.files.push(FileEntry {
                record,
                sequence: r.sequence,
                is_dir: r.dir,
                attributes: 0x20,
                modified: r.modified,
                size: if split { 0 } else { r.size },
                allocated: if split { 0 } else { r.allocated },
            });
            if split {
                let part = Part {
                    base: record,
                    base_sequence: r.sequence,
                    size: Some(r.size),
                    allocated: r.allocated,
                };
                b.parts.push(part);
            }
            for (parent, name) in &r.names {
                let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
                b.push_link(record, *parent, self.records[*parent as usize].sequence, &utf16);
            }
        }
        b
    }

    fn tree(&self) -> Tree {
        Tree::build(vec![self.read(0..self.records.len() as u32)])
    }
}

type Facts = (u32, u16, u32, u64, u64, u64, u32);

fn facts(t: &Tree, node: u32) -> Facts {
    let n = node as usize;
    (t.record[n], t.sequence[n], t.attributes[n], t.modified[n], t.size[n], t.allocated[n], t.files[n])
}

/// Everything that can be reached from the root, by path.
fn contents(t: &Tree) -> BTreeMap<String, Facts> {
    let mut all = BTreeMap::new();
    let mut todo = vec![(t.root, String::new())];
    while let Some((n, path)) = todo.pop() {
        for c in t.children(n) {
            assert_eq!(t.parent[c as usize], n);
            todo.push((c, format!("{path}/{}", String::from_utf8_lossy(t.name(c)))));
        }
        assert!(all.insert(path, facts(t, n)).is_none(), "two of the same name");
    }
    all
}

/// Every folder must add up, also those without a place.
fn check(t: &Tree) {
    let mut listed = vec![false; t.len()];
    for n in 0..t.len() as u32 {
        if t.record[n as usize] == DEAD {
            assert!(
                t.name(n).is_empty() && t.parent[n as usize] == NONE && t.first_child[n as usize] == NONE
            );
            continue;
        }
        let mut inside = (0u64, 0u32);
        for c in t.children(n) {
            assert!(!std::mem::replace(&mut listed[c as usize], true), "listed twice");
            assert!(t.is_dir(n) && t.parent[c as usize] == n);
            inside = (inside.0 + t.allocated[c as usize], inside.1 + t.files[c as usize]);
        }
        assert!(t.allocated[n as usize] >= inside.0);
        assert!(!t.is_dir(n) || t.files[n as usize] == inside.1);
    }
    for (n, listed) in listed.iter().enumerate() {
        assert_eq!(*listed, t.parent[n] != NONE, "in the list of its folder");
    }
    assert_eq!(t.dead as usize, t.record.iter().filter(|&&r| r == DEAD).count());
}

/// Whatever looks different must have been reported.
fn check_report(before: &[(Facts, u32, Vec<u8>)], t: &Tree, a: &Applied) {
    let told: BTreeSet<u32> = a.removed.iter().chain(&a.added).chain(&a.changed).copied().collect();
    assert_eq!(told.len(), a.removed.len() + a.added.len() + a.changed.len(), "listed twice");
    let mut different: BTreeSet<u32> = BTreeSet::new();
    for &folder in &a.folders {
        assert!(t.is_dir(folder));
        let mut at = folder;
        while at != NONE && different.insert(at) {
            at = t.parent[at as usize];
        }
    }
    for n in 0..t.len() as u32 {
        let new = (facts(t, n), t.parent[n as usize], t.name(n).to_vec());
        let Some(old) = before.get(n as usize) else {
            assert!(told.contains(&n));
            continue;
        };
        // Whoever remembers a node must be able to rely on it being the same file.
        let same = (old.0.0, old.0.1) == (new.0.0, new.0.1);
        assert!(same || a.removed.contains(&n) || a.added.contains(&n), "another file: {n}");
        if *old == new || told.contains(&n) {
            continue;
        }
        assert!(t.is_dir(n) || old.1 != new.1, "unreported: {n}");
        // Only the sums are different, or a folder above has gone.
        if old.1 == new.1 {
            assert!(old.2 == new.2 && different.contains(&n), "unreported: {n}");
        } else {
            assert!(new.1 == NONE || a.folders.contains(&new.1), "unreported: {n}");
        }
    }
}

fn run(seed: u64, steps: usize) {
    let mut model = Model::new(seed);
    for _ in 0..200 {
        model.step();
    }
    let mut tree = model.tree();
    let mut live = Live::new(&tree);
    // Changes from before the scan come again, as on a real drive.
    let mut position = model.journal.len().saturating_sub(20);
    for step in 0..steps {
        // Now and then a lot happens at once.
        for _ in 0..if step % 50 == 0 { 300 } else { model.rng.below(12) } {
            model.step();
        }
        // The news ends anywhere, but records are read as they are now.
        let left = model.journal.len() - position;
        let end = if model.rng.below(4) == 0 { left } else { model.rng.below(left + 1) };
        let records = model.journal[position..position + end].to_vec();
        position += end;
        let unique: BTreeSet<u32> = records.iter().copied().collect();
        let before: Vec<_> = (0..tree.len() as u32)
            .map(|n| (facts(&tree, n), tree.parent[n as usize], tree.name(n).to_vec()))
            .collect();
        let applied = live.apply(&mut tree, &records, &model.read(unique));
        check(&tree);
        for (&record, names) in &live.several {
            assert_eq!(live.best(&tree, record), live.nodes[record as usize], "carries the size");
            assert!(names.iter().all(|&n| tree.record[n as usize] == record));
        }
        check_report(&before, &tree, &applied);
        if position < model.journal.len() {
            continue;
        }
        let fresh = model.tree();
        assert_eq!(contents(&tree), contents(&fresh), "seed {seed}, step {step}");
        assert_eq!(
            (&tree.totals, &tree.lost),
            (&Totals { stats: tree.totals.stats, ..fresh.totals }, &fresh.lost)
        );
        assert_eq!(live.wasted, tree.names.len() - fresh.names.len());
        assert_eq!(tree.len() - tree.dead as usize, fresh.len());
        // It must also be possible to go on from the tree alone.
        let again = Live::new(&tree);
        let used = |l: &Live| l.nodes.iter().rposition(|&n| n != NONE).map(|last| l.nodes[..=last].to_vec());
        assert!(used(&again) == used(&live), "seed {seed}, step {step}");
        assert_eq!((again.wasted, again.misplaced), (live.wasted, 0));
        assert_eq!(again.free.len(), live.free.len());
        let sorted = |all: &HashMap<u32, Vec<u32>>| -> BTreeMap<u32, BTreeSet<u32>> {
            all.iter().map(|(&r, n)| (r, n.iter().copied().collect())).collect()
        };
        assert_eq!(sorted(&again.several), sorted(&live.several));
    }
}

#[test]
fn random_changes_give_the_same_as_a_new_scan() {
    // For a longer run: FX_SEEDS=1000 cargo test --release -p fx-index random
    let seeds = std::env::var("FX_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(8);
    let next = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= seeds {
                        break;
                    }
                    run(seed, 300);
                }
            });
        }
    });
}
