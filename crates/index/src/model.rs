//! A made-up file system that changes at random and keeps a journal, for tests
//! and demonstrations of [`Live`](crate::Live).

use crate::Tree;
use fx_ntfs::{Batch, FileEntry, Part, ROOT_RECORD};
use std::collections::BTreeSet;
use std::ops::Range;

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
pub struct Model {
    records: Vec<Record>,
    /// Numbers of the records that changed, in order.
    journal: Vec<u32>,
    rng: Rng,
    clock: u64,
    named: u32,
    /// `Windows\WinSxS`, where many files have a second name.
    store: u32,
}

const WINDOWS: u32 = 24;

impl Model {
    /// Nearly empty.
    pub fn new(seed: u64) -> Self {
        let store = WINDOWS + 1;
        let mut records = vec![Record::default(); store as usize + 1];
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
        records[store as usize] = dir(WINDOWS, "WinSxS");
        Self { records, journal: Vec::new(), rng: Rng(seed), clock: 1, named: 0, store }
    }

    /// With the files and folders of a drive. `now` is the date for all changes.
    pub fn of(drive: &Batch, now: u64, seed: u64) -> Self {
        let last = drive.files.iter().map(|f| f.record).max().unwrap_or(0);
        let mut records = vec![Record::default(); last as usize + 1];
        for f in &drive.files {
            records[f.record as usize] = Record {
                sequence: f.sequence,
                in_use: true,
                dir: f.is_dir,
                size: f.size,
                allocated: f.allocated,
                modified: f.modified,
                names: Vec::new(),
            };
        }
        for l in &drive.links {
            let name = &drive.names[l.name_offset as usize..][..l.name_len.into()];
            let name = String::from_utf8_lossy(name).into_owned();
            records[l.record as usize].names.push((l.parent, name));
        }
        let mut model = Self { records, journal: Vec::new(), rng: Rng(seed), clock: now, named: 0, store: 0 };
        model.store = model.find(WINDOWS, "WinSxS").unwrap_or(WINDOWS);
        model
    }

    /// Where the journal ends now.
    pub fn end(&self) -> usize {
        self.journal.len()
    }

    /// The records in a part of the journal, and what is in them by now.
    pub fn changes(&self, part: Range<usize>) -> (Vec<u32>, Batch) {
        let records = self.journal[part].to_vec();
        let now = self.read(records.iter().copied().collect::<BTreeSet<_>>());
        (records, now)
    }

    /// A random number below `n`.
    pub fn below(&mut self, n: usize) -> usize {
        self.rng.below(n)
    }

    /// The file or folder with this name in a folder.
    pub fn find(&self, folder: u32, name: &str) -> Option<u32> {
        let is = |r: &Record| r.in_use && r.names.iter().any(|(p, n)| *p == folder && n == name);
        self.records.iter().position(is).map(|r| r as u32)
    }

    fn all(&self, dir: bool) -> Vec<u32> {
        let is = |&r: &u32| self.records[r as usize].in_use && self.records[r as usize].dir == dir;
        (0..self.records.len() as u32).filter(is).collect()
    }

    /// Folders and files that the operations leave alone are the first ones.
    fn movable(&self, dir: bool) -> Vec<u32> {
        let own = |r: u32| r <= WINDOWS || r == self.store;
        self.all(dir).into_iter().filter(|&r| !own(r)).collect()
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

    fn create_any(&mut self, dir: bool) {
        // Nearly always the first free one, as on a real drive.
        let free = (WINDOWS + 1..self.records.len() as u32).find(|&r| !self.records[r as usize].in_use);
        let record = free.filter(|_| self.rng.below(10) > 0).unwrap_or_else(|| self.new_record());
        self.create_at(record, dir);
    }

    fn new_record(&mut self) -> u32 {
        self.records.push(Record::default());
        self.records.len() as u32 - 1
    }

    fn create_at(&mut self, record: u32, dir: bool) {
        let parent = self.folder();
        let name = self.name();
        let size = self.rng.next() % 100_000;
        self.fill(record, parent, name, dir, size);
    }

    /// Gives the number of the new record.
    pub fn create(&mut self, folder: u32, name: &str, dir: bool, size: u64) -> u32 {
        let record = self.new_record();
        self.fill(record, folder, name.to_owned(), dir, size);
        record
    }

    pub fn resize(&mut self, record: u32, size: u64) {
        let r = &mut self.records[record as usize];
        r.size = size;
        r.allocated = size.next_multiple_of(4096);
        self.changed(record);
    }

    /// For a file with one name.
    pub fn rename(&mut self, record: u32, folder: u32, name: &str) {
        name.clone_into(&mut self.records[record as usize].names[0].1);
        self.put(record, folder);
    }

    /// Gives a file another name.
    pub fn link(&mut self, record: u32, folder: u32, name: &str) {
        self.records[record as usize].names.push((folder, name.to_owned()));
        self.changed(record);
    }

    fn fill(&mut self, record: u32, parent: u32, name: String, dir: bool, size: u64) {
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
    pub fn delete(&mut self, record: u32) {
        let all = if self.records[record as usize].dir { self.records.len() as u32 } else { 0 };
        let inside: Vec<u32> = (0..all)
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
            let store: Vec<u32> = all.iter().copied().filter(|&f| self.is_inside(f, self.store)).collect();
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
        let folders = self.movable(true);
        let inner =
            folders.iter().copied().filter(|&f| folders.contains(&self.records[f as usize].names[0].0));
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
        self.create_at(old, true);
        if self.records[file as usize].in_use {
            self.put(file, old);
        }
    }

    /// Does anything that can happen to files and folders.
    pub fn step(&mut self) {
        let (files, folders) = (self.movable(false), self.movable(true));
        let any = if self.rng.below(3) == 0 { &folders } else { &files };
        let Some(record) = self.rng.pick(any) else { return self.create_any(true) };
        let r = record as usize;
        match self.rng.below(14) {
            12 => self.swap(),
            13 => self.replace(),
            0..=2 => self.create_any(false),
            3 => self.create_any(true),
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
                self.resize(record, size);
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

    /// What a new scan would give.
    pub fn tree(&self) -> Tree {
        Tree::build(vec![self.read(0..self.records.len() as u32)])
    }
}
