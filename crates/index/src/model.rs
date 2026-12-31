//! A made-up file system that changes at random and keeps a journal, for tests
//! and demonstrations of [`Live`](crate::Live).

use crate::Tree;
use fx_ntfs::{Batch, FIRST_USER_RECORD, FileEntry, Heard, Part, ROOT_RECORD, Seen};
use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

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

/// What someone who listens is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Telling {
    All,
    /// Nothing about a folder when something in it changes.
    OnlyNames,
    /// Nothing when a folder is deleted, only that the one it was in has changed.
    /// (The real one tells even that only once someone opens it.)
    LikeRefs,
}

/// A file system in memory, with a journal.
pub struct Model {
    records: Vec<Record>,
    /// Numbers of the records that changed, in order.
    journal: Vec<u32>,
    /// The same by path, if anyone listens.
    heard: Option<Vec<Heard>>,
    telling: Telling,
    /// The folder that is being deleted, if nobody is told about it.
    silent: Option<u32>,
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
        Self {
            records,
            journal: Vec::new(),
            heard: None,
            telling: Telling::All,
            silent: None,
            rng: Rng(seed),
            clock: 1,
            named: 0,
            store,
        }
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
        let mut model = Self { records, clock: now, ..Self::new(seed) };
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

    /// What a scan gives that goes through all folders.
    pub fn walk(&self, numbers: bool, next: &AtomicU32) -> Tree {
        let mut all = Batch::default();
        all.files.push(FileEntry { record: ROOT_RECORD, is_dir: true, ..Default::default() });
        all.push_link(ROOT_RECORD, ROOT_RECORD, 0, b".\0");
        let mut known = BTreeSet::new();
        let mut todo = vec![(ROOT_RECORD, (ROOT_RECORD, 0))];
        while let Some((folder, (parent, parent_sequence))) = todo.pop() {
            let mut seen = Seen::default();
            let mut folders = self.look(folder, numbers, &mut seen).into_iter();
            for (i, entry) in seen.entries.iter().enumerate() {
                let mut file = entry.file;
                if !numbers {
                    file.record = next.fetch_add(1, Relaxed);
                }
                if file.is_dir {
                    todo.push((folders.next().expect("one for each"), (file.record, file.sequence)));
                }
                let name = String::from_utf8_lossy(seen.name(i));
                let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
                all.push_link(file.record, parent, parent_sequence, &utf16);
                if known.insert(file.record) {
                    all.files.push(file);
                }
            }
        }
        Tree::build(vec![all])
    }

    /// The folder with this path, as in [`fx_ntfs::SeenFolder`]. No listing
    /// shows the file system's own.
    pub fn at(&self, path: &str) -> Option<u32> {
        let names = path.split('/').filter(|name| !name.is_empty());
        let folder = |&r: &u32| self.records[r as usize].dir && r >= FIRST_USER_RECORD;
        names.into_iter().try_fold(ROOT_RECORD, |at, name| self.find(at, name).filter(folder))
    }

    /// The path of a folder, unless it is gone.
    pub fn path(&self, mut folder: u32) -> Option<String> {
        let mut names = Vec::new();
        while folder != ROOT_RECORD {
            let there = |r: &&Record| r.in_use && r.dir && folder >= FIRST_USER_RECORD;
            let r = self.records.get(folder as usize).filter(there)?;
            names.push(&r.names[0].1[..]);
            folder = r.names[0].0;
        }
        names.reverse();
        Some(names.join("/"))
    }

    /// Folders with something different in them, according to a part of the journal.
    pub fn changed_folders(&self, part: Range<usize>) -> BTreeSet<u32> {
        let folders = self.journal[part].iter().map(|&r| (r, &self.records[r as usize]));
        let folders = folders.filter(|(_, r)| r.in_use && r.dir);
        // That a folder has changed itself is seen in the one it is in.
        folders.flat_map(|(n, r)| [n, r.names[0].0]).collect()
    }

    /// Everything directly in a folder, and the folders among it. Without
    /// `numbers`, only the names tell files apart.
    pub fn look(&self, folder: u32, numbers: bool, out: &mut Seen) -> Vec<u32> {
        let mut folders = Vec::new();
        for (n, r) in self.records.iter().enumerate().skip(FIRST_USER_RECORD as usize) {
            for (_, name) in r.names.iter().filter(|(p, _)| r.in_use && *p == folder) {
                let file = FileEntry {
                    record: if numbers { n as u32 } else { Seen::NO_RECORD },
                    sequence: if numbers { r.sequence } else { 0 },
                    is_dir: r.dir,
                    attributes: 0x20,
                    modified: r.modified,
                    size: r.size,
                    allocated: r.allocated,
                };
                out.push(file, &name.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
                folders.extend(r.dir.then_some(n as u32));
            }
        }
        folders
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

    /// How it goes from now on.
    pub fn tell_only(&mut self, telling: Telling) {
        self.telling = telling;
    }

    /// What has changed since the last time, by path.
    pub fn hear(&mut self) -> Vec<Heard> {
        self.heard.replace(Vec::new()).unwrap_or_default()
    }

    fn name_path(&self, parent: u32, name: &str) -> Option<Vec<u8>> {
        let folder = self.path(parent)?;
        Some(if folder.is_empty() { name.into() } else { format!("{folder}/{name}").into() })
    }

    fn tell(&mut self, parent: u32, name: &str, what: impl FnOnce(Vec<u8>) -> Heard) {
        let path = self.heard.as_ref().and_then(|_| self.name_path(parent, name));
        if let (Some(heard), Some(path)) = (&mut self.heard, path) {
            heard.push(what(path));
        }
    }

    /// Notes that a record and the folders its names are in have changed.
    fn changed(&mut self, record: u32) {
        self.clock += 1;
        self.records[record as usize].modified = self.clock;
        self.journal.push(record);
        for (parent, name) in self.records[record as usize].names.clone() {
            self.tell(parent, &name, Heard::Changed);
            self.touch(parent);
        }
    }

    /// Gives one of a file's names another place, or changes it.
    fn change_name(&mut self, record: u32, which: usize, to: u32, name: String) {
        let (from, before) = self.records[record as usize].names[which].clone();
        if from == to {
            let old = self.name_path(from, &before).unwrap_or_default();
            self.tell(to, &name, |new| Heard::Renamed(old, new));
        } else {
            self.tell(from, &before, Heard::Changed);
        }
        self.records[record as usize].names[which] = (to, name.clone());
        if from != to {
            self.tell(to, &name, Heard::Arrived);
        }
        self.touch(from);
        self.changed(record);
    }

    fn touch(&mut self, folder: u32) {
        let r = &mut self.records[folder as usize];
        r.modified = self.clock;
        r.allocated = 4096 * (1 + self.clock % 3);
        self.journal.push(folder);
        if folder != ROOT_RECORD
            && self.telling != Telling::OnlyNames
            && self.silent != Some(folder)
            && let Some((parent, name)) = self.records[folder as usize].names.first().cloned()
        {
            self.tell(parent, &name, Heard::Changed);
        }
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
        self.change_name(record, 0, folder, name.to_owned());
    }

    /// Gives a file another name.
    pub fn link(&mut self, record: u32, folder: u32, name: &str) {
        self.records[record as usize].names.push((folder, name.to_owned()));
        self.tell(folder, name, Heard::Arrived);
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
            names: vec![(parent, name.clone())],
        };
        self.tell(parent, &name, Heard::Arrived);
        self.changed(record);
    }

    /// With everything inside, one after the other, the way Explorer does it.
    pub fn delete(&mut self, record: u32) {
        let all = if self.records[record as usize].dir { self.records.len() as u32 } else { 0 };
        let inside: Vec<u32> = (0..all)
            .filter(|&r| self.records[r as usize].names.iter().any(|(p, _)| *p == record) && r != record)
            .collect();
        let above = self.silent;
        let silent = self.telling == Telling::LikeRefs && self.records[record as usize].dir;
        for r in inside {
            self.silent = silent.then_some(record);
            self.unlink(r, record);
        }
        self.silent = above;
        self.clock += 1;
        for (parent, name) in std::mem::take(&mut self.records[record as usize].names) {
            if !silent {
                self.tell(parent, &name, Heard::Changed);
            }
            self.touch(parent);
        }
        self.records[record as usize].in_use = false;
        self.journal.push(record);
    }

    /// Removes the names in one folder.
    pub fn unlink(&mut self, record: u32, folder: u32) {
        let r = &mut self.records[record as usize];
        if r.dir || r.names.iter().all(|(p, _)| *p == folder) {
            return self.delete(record);
        }
        let gone: Vec<_> = r.names.extract_if(.., |(p, _)| *p == folder).collect();
        gone.into_iter().for_each(|(_, name)| self.tell(folder, &name, Heard::Changed));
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
        let name = self.records[record as usize].names[0].1.clone();
        self.change_name(record, 0, folder, name);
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
                let which = self.rng.below(self.records[r].names.len());
                let same = self.records[r].names[which].0;
                let to = if self.rng.below(3) == 0 { same } else { self.folder() };
                if self.records[r].dir && self.is_inside(to, record) {
                    return;
                }
                let same = self.records[r].names[which].1.clone();
                let name = if self.rng.below(2) == 0 { self.name() } else { same };
                self.change_name(record, which, to, name);
            }
            // Another name, sometimes in the same folder.
            8 | 9 if !self.records[r].dir => {
                let same = self.records[r].names[0].0;
                let to = if self.rng.below(3) == 0 { same } else { self.folder() };
                let name = self.name();
                self.link(record, to, &name);
            }
            10 if self.records[r].names.len() > 1 => {
                let which = self.rng.below(self.records[r].names.len());
                let (folder, name) = self.records[r].names.remove(which);
                self.tell(folder, &name, Heard::Changed);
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
