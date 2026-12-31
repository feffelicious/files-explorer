//! Changes a tree that is already built, so that it follows a drive in use.
//!
//! Someone says which records may have changed and what is in them now. That
//! is all: what happened to them does not matter, and neither does it matter
//! if the news is ahead of what is still to come. A file can be read in a
//! folder that is only heard of later. It waits without a place until then.

use crate::build::belongs_to_system;
use crate::{GONE, Lost, NONE, Tree};
use fx_ntfs::{Batch, FILE_ATTRIBUTE_DIRECTORY, FileEntry, ROOT_RECORD};
use std::collections::HashMap;

mod carry;
mod gone;
mod places;

pub use places::Ask;

/// Record number of nodes that stand for nothing. They are used again later.
pub const DEAD: u32 = NONE - 1;

/// Names that are not used any more may take up this much before they are cleared away.
const WASTE: usize = 4 << 20;

/// What has to be known to change a tree, besides the tree itself.
pub struct Live {
    /// The node of each record that carries its size, or [`NONE`].
    nodes: Vec<u32>,
    /// All nodes of files with several names.
    several: HashMap<u32, Vec<u32>>,
    /// Nodes without a place, and the record and sequence number of the folder they wait for.
    lost: HashMap<u32, (u32, u16)>,
    free: Vec<u32>,
    /// The made-up folder for the file system's own files.
    group: Option<u32>,
    /// `Windows\WinSxS`. Found once, as it stays where it is.
    store: Option<u32>,
    /// Files and folders that have no place and wait for nothing. Only on damaged drives.
    misplaced: u64,
    /// Bytes of names that belong to nothing.
    wasted: usize,
    /// If what is deleted is to leave something behind.
    kept: Option<gone::Kept>,
}

/// What is different now. Everything is listed once.
#[derive(Debug, Default)]
pub struct Applied {
    /// Nodes that stand for nothing now.
    pub removed: Vec<u32>,
    pub added: Vec<u32>,
    /// Nodes with another name, place, size, date or attributes.
    pub changed: Vec<u32>,
    /// Files and folders that are in another folder now, or in none, and folders
    /// with another name. All paths below them are different.
    pub moved: Vec<u32>,
    /// Folders that are different themselves or have something different directly
    /// inside, not only further down.
    pub folders: Vec<u32>,
    /// What is gone or in the Recycle Bin, and the node that is in its place now.
    pub replaced: Vec<(u32, u32)>,
}

/// Size, size on disk, and number of files.
type Numbers = (u64, u64, u32);

struct Wanted {
    node: u32,
    folder: u32,
    sequence: u16,
}

/// What one round of changes has to remember until its end.
#[derive(Default)]
struct Round {
    applied: Applied,
    attach: Vec<Wanted>,
    /// Folders that have lost something from their list.
    relink: Vec<u32>,
    /// Files with several names, their sizes, which none of the names carries
    /// right now, and the node that did.
    uncharged: Vec<(u32, u64, u64, u32)>,
    /// Files that find or lose their place without being read again.
    review: Vec<u32>,
    /// Folders that have another place now, perhaps in the component store or
    /// outside it, which matters for files with several names.
    settled: Vec<u32>,
    leaving: Vec<gone::Leaving>,
    /// What was left in folders that are gone, and the folders.
    left: Vec<(u32, u32)>,
}

impl Live {
    pub fn new(tree: &Tree) -> Self {
        let records = tree.record.iter().filter(|&&r| r < GONE).max().map_or(0, |&r| r as usize + 1);
        let mut live = Self {
            nodes: vec![NONE; records],
            several: HashMap::new(),
            lost: tree.lost.iter().map(|l| (l.node, (l.folder, l.sequence))).collect(),
            free: Vec::new(),
            group: None,
            store: None,
            misplaced: 0,
            wasted: 0,
            kept: None,
        };
        for (n, &record) in tree.record.iter().enumerate() {
            let n = n as u32;
            match record {
                NONE => live.group = Some(n),
                DEAD => live.free.push(n),
                GONE => {}
                _ => {
                    let node = &mut live.nodes[record as usize];
                    if *node == NONE {
                        *node = n;
                        continue;
                    }
                    live.several.entry(record).or_insert_with(|| vec![*node]).push(n);
                    if tree.is_extra_link(*node) {
                        *node = n;
                    }
                }
            }
        }
        let used: usize = tree.name_len.iter().map(|&l| usize::from(l)).sum();
        live.wasted = tree.names.len().saturating_sub(used);
        live.store = live.find_store(tree);
        live.misplaced = tree.totals.unplaced.saturating_sub(live.waiting(tree));
        live
    }

    /// Bytes of memory this takes.
    pub fn bytes(&self) -> usize {
        let several: usize = self.several.values().map(|v| 48 + v.len() * 4).sum();
        self.nodes.len() * 4 + self.free.len() * 4 + self.lost.len() * 16 + several
    }

    /// The node that carries the size of a record.
    pub fn node(&self, record: u32) -> Option<u32> {
        self.nodes.get(record as usize).copied().filter(|&n| n != NONE)
    }

    /// How much would be free without these files and folders, and how many of
    /// the files stay, as they have another name elsewhere. None of them may be
    /// inside another one.
    pub fn freed(&self, tree: &Tree, nodes: &[u32]) -> (u64, u32) {
        let mut bytes: u64 = nodes.iter().map(|&n| tree.allocated[n as usize]).sum();
        let mut stay = 0;
        let inside = |n: &u32| above(tree, *n).any(|f| nodes.contains(&f));
        for (&record, names) in &self.several {
            let count = names.iter().filter(|n| inside(n)).count();
            if count == 0 || count == names.len() {
                continue;
            }
            stay += 1;
            let carrier = self.nodes[record as usize];
            if inside(&carrier) {
                bytes -= tree.allocated[carrier as usize];
            }
        }
        (bytes, stay)
    }

    /// Brings the tree up to date. `now` has everything about each of the
    /// `records` that is in use, and nothing about the others.
    pub fn apply(&mut self, tree: &mut Tree, records: &[u32], now: &Batch) -> Applied {
        let mut files: HashMap<u32, FileEntry> = now.files.iter().map(|f| (f.record, *f)).collect();
        for part in &now.parts {
            if let Some(f) = files.get_mut(&part.base).filter(|f| f.sequence == part.base_sequence) {
                f.allocated = f.allocated.saturating_add(part.allocated);
                f.size = part.size.unwrap_or(f.size);
            }
        }
        let mut links: Vec<_> = now.links.iter().collect();
        links.sort_by_key(|l| l.record);
        let mut records = records.to_vec();
        records.sort_unstable();
        records.dedup();

        let mut round = Round::default();
        for &record in records.iter().filter(|&&r| r < GONE) {
            let first = links.partition_point(|l| l.record < record);
            let names = links[first..].iter().take_while(|l| l.record == record);
            let name = |l: &&&fx_ntfs::Link| {
                (l.parent, l.parent_sequence, &now.names[l.name_offset as usize..][..l.name_len.into()])
            };
            let names: Vec<_> = names.map(|l| name(&l)).collect();
            self.record(tree, record, files.get(&record), names, &mut round);
        }

        // What is left in a folder that is gone is either gone too or somewhere
        // else, but the news of that is still to come.
        for i in 0..round.applied.removed.len() {
            let folder = round.applied.removed[i];
            let mut next = std::mem::replace(&mut tree.first_child[folder as usize], NONE);
            while next != NONE {
                let node = next;
                next = tree.next_sibling[node as usize];
                if tree.is_gone(node) {
                    self.go_along(tree, node, folder, &mut round);
                } else if tree.parent[node as usize] == folder {
                    // The record number is already forgotten, but nothing can ever appear in that folder again.
                    self.detach(tree, node, &mut round);
                    round.applied.moved.push(node);
                    round.review.push(node);
                    self.lost.insert(node, (DEAD, 0));
                    round.left.push((node, folder));
                }
            }
        }
        round.relink.sort_unstable();
        round.relink.dedup();
        for &folder in &round.relink {
            unlink(tree, folder);
        }
        for wanted in std::mem::take(&mut round.attach) {
            self.attach(tree, wanted, &mut round);
        }
        if !self.lost.is_empty() {
            let mut waiting: Vec<_> = self.lost.iter().map(|(&n, &(f, s))| (n, f, s)).collect();
            waiting.sort_unstable();
            for (node, folder, sequence) in waiting {
                self.attach(tree, Wanted { node, folder, sequence }, &mut round);
                if tree.is_dir(node) {
                    round.settled.push(node);
                } else {
                    round.review.push(node);
                }
            }
        }
        self.charge(tree, &mut round);
        self.leave_behind(tree, &mut round);
        self.finish(tree, round)
    }

    /// Brings the names of one record up to date, and its numbers as far as
    /// they do not depend on where the names are.
    fn record(
        &mut self,
        tree: &mut Tree,
        record: u32,
        file: Option<&FileEntry>,
        mut names: Vec<(u32, u16, &[u8])>,
        round: &mut Round,
    ) {
        if self.nodes.len() <= record as usize {
            self.nodes.resize(record as usize + 1, NONE);
        }
        let file = file.filter(|_| !names.is_empty());
        let carrier = self.nodes[record as usize];
        if carrier == tree.root && carrier != NONE {
            let sequence = tree.sequence[carrier as usize];
            if file.is_none_or(|f| !f.is_dir || f.sequence != sequence) {
                // Cannot be. There must always be a root.
                return;
            }
        }
        if file.is_some_and(|f| f.is_dir) {
            names.truncate(1);
        }
        let mut old = self.several.remove(&record).unwrap_or_default();
        if old.is_empty() && carrier != NONE {
            old.push(carrier);
        }
        let mut before = (0, 0, 0);
        if !old.is_empty() {
            before = own(tree, carrier);
            let totals = &mut tree.totals;
            totals.allocated = totals.allocated.wrapping_sub(before.1);
            totals.extra_links = totals.extra_links.saturating_sub(old.len() as u64 - 1);
            let count = count(tree, tree.is_dir(carrier));
            *count = count.saturating_sub(1);
        }
        if (old.len() > 1 || names.len() > 1 && !old.is_empty()) && !tree.is_dir(carrier) {
            set(tree, carrier, (0, 0, 0));
        }
        if let Some(f) = file {
            tree.totals.allocated = tree.totals.allocated.wrapping_add(f.allocated);
            tree.totals.extra_links += names.len() as u64 - 1;
            *count(tree, f.is_dir) += 1;
        } else {
            names.clear();
        }

        // Another file can have taken the place of one that is gone.
        let same = |tree: &Tree, n: u32| {
            file.is_some_and(|f| f.sequence == tree.sequence[n as usize] && f.is_dir == tree.is_dir(n))
        };
        let mut nodes = Vec::with_capacity(names.len());
        old.retain(|&node| {
            if !same(tree, node) {
                return true;
            }
            let folder = self.folder_of(tree, node);
            let found = names.iter().position(|&(f, s, name)| folder == (f, s) && name == tree.name(node));
            if let Some(i) = found {
                names.swap_remove(i);
                nodes.push(node);
            }
            found.is_none()
        });
        for node in old {
            let renamed = if same(tree, node) { names.pop() } else { None };
            let Some((folder, sequence, name)) = renamed else {
                if self.kept.is_some() {
                    // As long as the file has other names, they take what it holds.
                    let last = node == carrier && !same(tree, node);
                    let numbers = if last { before } else { (0, 0, 0) };
                    round.leaving.push(gone::Leaving::new(tree, node, record, numbers, false));
                }
                self.remove(tree, node, round);
                continue;
            };
            if node != tree.root {
                let moves = self.folder_of(tree, node) != (folder, sequence);
                if moves && self.kept.is_some() {
                    let n = node as usize;
                    let numbers = (tree.size[n], tree.allocated[n], tree.files[n]);
                    round.leaving.push(gone::Leaving::new(tree, node, record, numbers, true));
                }
                self.rename(tree, node, name);
                round.applied.changed.push(node);
                if moves {
                    self.detach(tree, node, round);
                    round.attach.push(Wanted { node, folder, sequence });
                }
                if tree.is_dir(node) {
                    round.applied.moved.push(node);
                }
            }
            nodes.push(node);
        }
        let known = nodes.len();
        for (folder, sequence, name) in names {
            let node = self.create(tree, record, name);
            round.applied.added.push(node);
            round.attach.push(Wanted { node, folder, sequence });
            nodes.push(node);
        }

        self.nodes[record as usize] = nodes.first().copied().unwrap_or(NONE);
        let Some(f) = file else { return };
        let dir = if f.is_dir { FILE_ATTRIBUTE_DIRECTORY } else { 0 };
        let attributes = f.attributes & !FILE_ATTRIBUTE_DIRECTORY | dir;
        for (i, &node) in nodes.iter().enumerate() {
            let n = node as usize;
            let same = (tree.attributes[n], tree.modified[n]) == (attributes, f.modified)
                && (before.0, before.1) == (f.size, f.allocated);
            if i < known && (!same || nodes.len() == 1 && node != carrier) {
                round.applied.changed.push(node);
            }
            tree.attributes[n] = attributes;
            tree.modified[n] = f.modified;
            tree.sequence[n] = f.sequence;
        }
        if let [node] = nodes[..] {
            let own = own(tree, node);
            let n = node as usize;
            let numbers = (
                f.size.wrapping_add(tree.size[n].wrapping_sub(own.0)),
                f.allocated.wrapping_add(tree.allocated[n].wrapping_sub(own.1)),
                if f.is_dir { tree.files[n] } else { 1 },
            );
            set(tree, node, numbers);
        } else {
            self.several.insert(record, nodes);
            round.uncharged.push((record, f.size, f.allocated, carrier));
        }
    }

    /// Record and sequence number of the folder that a node is in or waits for.
    fn folder_of(&self, tree: &Tree, node: u32) -> (u32, u16) {
        match tree.parent[node as usize] {
            NONE if node == tree.root => (ROOT_RECORD, tree.sequence[node as usize]),
            NONE => self.lost.get(&node).copied().unwrap_or((DEAD, 0)),
            p => {
                let p = if Some(p) == self.group { tree.root } else { p };
                (tree.record[p as usize], tree.sequence[p as usize])
            }
        }
    }

    fn create(&mut self, tree: &mut Tree, record: u32, name: &[u8]) -> u32 {
        let node = self.free.pop().unwrap_or_else(|| {
            for all in [&mut tree.parent, &mut tree.first_child, &mut tree.next_sibling] {
                all.push(NONE);
            }
            for all in [&mut tree.name_offset, &mut tree.record, &mut tree.attributes, &mut tree.files] {
                all.push(0);
            }
            for all in [&mut tree.modified, &mut tree.size, &mut tree.allocated] {
                all.push(0);
            }
            tree.name_len.push(0);
            tree.sequence.push(0);
            tree.dead += 1;
            tree.len() as u32 - 1
        });
        tree.dead -= 1;
        tree.record[node as usize] = record;
        self.rename(tree, node, name);
        node
    }

    fn rename(&mut self, tree: &mut Tree, node: u32, name: &[u8]) {
        if tree.name(node) == name {
            return;
        }
        let n = node as usize;
        let before = usize::from(tree.name_len[n]);
        if name.len() <= before {
            let start = tree.name_offset[n] as usize;
            tree.names[start..start + name.len()].copy_from_slice(name);
            self.wasted += before - name.len();
        } else {
            tree.name_offset[n] = u32::try_from(tree.names.len()).expect("fewer names than fit in 4 GB");
            tree.names.extend_from_slice(name);
            self.wasted += before;
        }
        tree.name_len[n] = name.len() as u16;
    }

    fn remove(&mut self, tree: &mut Tree, node: u32, round: &mut Round) {
        self.detach(tree, node, round);
        let n = node as usize;
        self.wasted += usize::from(tree.name_len[n]);
        self.store = self.store.filter(|&s| s != node);
        tree.record[n] = DEAD;
        tree.name_len[n] = 0;
        tree.dead += 1;
        round.applied.removed.push(node);
    }

    /// Takes a node out of its place. It stays in the list of its folder until `unlink`.
    fn detach(&mut self, tree: &mut Tree, node: u32, round: &mut Round) {
        let folder = std::mem::replace(&mut tree.parent[node as usize], NONE);
        if tree.is_dir(node) {
            round.settled.push(node);
        }
        if folder == NONE {
            self.lost.remove(&node);
            return;
        }
        let n = node as usize;
        let less =
            (tree.size[n].wrapping_neg(), tree.allocated[n].wrapping_neg(), tree.files[n].wrapping_neg());
        add(tree, folder, less);
        round.relink.push(folder);
        round.applied.folders.push(folder);
    }

    /// Puts a node where it belongs. If there is no such place yet, it waits.
    fn attach(&mut self, tree: &mut Tree, wanted: Wanted, round: &mut Round) {
        let Wanted { node, folder, sequence } = wanted;
        let n = node as usize;
        let place = if belongs_to_system(tree.record[n], folder) && self.group.is_some() {
            self.group
        } else {
            let right = |&f: &u32| tree.is_dir(f) && tree.sequence[f as usize] == sequence;
            self.node(folder).filter(right)
        };
        // News out of order can put two folders inside each other for a while.
        let place = place.filter(|&p| !tree.is_dir(node) || !above(tree, p).any(|a| a == node));
        let Some(place) = place else {
            if self.lost.insert(node, (folder, sequence)).is_none() {
                round.applied.moved.push(node);
            }
            return;
        };
        self.lost.remove(&node);
        let p = place as usize;
        tree.parent[n] = place;
        tree.next_sibling[n] = std::mem::replace(&mut tree.first_child[p], node);
        add(tree, place, (tree.size[n], tree.allocated[n], tree.files[n]));
        round.applied.folders.push(place);
        round.applied.moved.push(node);
    }

    /// Finds the names that are to carry the sizes of files with several.
    fn charge(&mut self, tree: &mut Tree, round: &mut Round) {
        for (record, size, allocated, before) in std::mem::take(&mut round.uncharged) {
            let best = self.best(tree, record);
            if best != before {
                round.applied.changed.extend([best, before].into_iter().filter(|&n| n != NONE));
            }
            self.nodes[record as usize] = best;
            set(tree, best, (size, allocated, 1));
        }
        for node in std::mem::take(&mut round.review) {
            self.charge_again(tree, node, round);
        }
        if self.store.is_none() || self.several.is_empty() {
            return;
        }
        let mut todo = std::mem::take(&mut round.settled);
        while let Some(node) = todo.pop() {
            todo.extend(tree.children(node));
            self.charge_again(tree, node, round);
        }
    }

    /// Chooses among a file's names again after one of them has moved.
    fn charge_again(&mut self, tree: &mut Tree, node: u32, round: &mut Round) {
        let record = tree.record[node as usize];
        if tree.is_dir(node) || !self.several.contains_key(&record) {
            return;
        }
        let (old, new) = (self.nodes[record as usize], self.best(tree, record));
        if old != new {
            let numbers = own(tree, old);
            set(tree, old, (0, 0, 0));
            set(tree, new, numbers);
            self.nodes[record as usize] = new;
            round.applied.changed.extend([old, new]);
        }
    }

    /// The same choice as when a tree is built.
    fn best(&self, tree: &Tree, record: u32) -> u32 {
        let names = self.several[&record].iter().copied();
        let key = |n: u32| (self.in_store(tree, tree.parent[n as usize]), self.folder_of(tree, n).0);
        let first = names.min_by(|&a, &b| key(a).cmp(&key(b)).then_with(|| tree.name(a).cmp(tree.name(b))));
        first.expect("has several names")
    }

    fn in_store(&self, tree: &Tree, folder: u32) -> bool {
        self.store.is_some() && folder != NONE && above(tree, folder).any(|f| Some(f) == self.store)
    }

    fn find_store(&self, tree: &Tree) -> Option<u32> {
        let child = |folder: u32, name: &[u8]| {
            let is = |&n: &u32| tree.is_dir(n) && tree.name(n).eq_ignore_ascii_case(name);
            tree.children(folder).find(is)
        };
        (tree.root != NONE).then_some(tree.root).and_then(|r| child(child(r, b"Windows")?, b"WinSxS"))
    }

    /// How many files and folders wait for a place, with all they have inside.
    fn waiting(&self, tree: &Tree) -> u64 {
        let mut count = 0;
        for &node in self.lost.keys() {
            count += u64::from(tree.files[node as usize]);
            let mut todo = vec![node];
            while let Some(n) = todo.pop() {
                if tree.is_dir(n) {
                    count += 1;
                    todo.extend(tree.children(n).filter(|&c| tree.is_dir(c)));
                }
            }
        }
        count
    }

    fn finish(&mut self, tree: &mut Tree, round: Round) -> Applied {
        let mut applied = round.applied;
        for &node in &applied.removed {
            let n = node as usize;
            (tree.size[n], tree.allocated[n], tree.files[n]) = (0, 0, 0);
            (tree.attributes[n], tree.modified[n], tree.sequence[n]) = (0, 0, 0);
            tree.next_sibling[n] = NONE;
        }
        self.free.extend(&applied.removed);
        applied.added.sort_unstable();
        applied.changed.retain(|n| applied.added.binary_search(n).is_err());
        applied.moved.retain(|n| applied.added.binary_search(n).is_err());
        for list in [&mut applied.changed, &mut applied.moved, &mut applied.folders] {
            list.sort_unstable();
            list.dedup();
            list.retain(|&n| tree.record[n as usize] != DEAD);
        }
        // Whatever is different is different for the folder it is in as well.
        let folders = applied.changed.iter().flat_map(|&n| {
            let itself = tree.is_dir(n).then_some(n);
            itself.into_iter().chain(Some(tree.parent[n as usize]).filter(|&p| p != NONE))
        });
        applied.folders = folders.chain(applied.folders.iter().copied()).collect();
        applied.folders.sort_unstable();
        applied.folders.dedup();
        tree.totals.unplaced = self.misplaced + self.waiting(tree);
        let placed = tree.allocated.get(tree.root as usize).copied().unwrap_or(0);
        tree.totals.unplaced_allocated = tree.totals.allocated.saturating_sub(placed);
        let lost = self.lost.iter().map(|(&node, &(folder, sequence))| Lost { node, folder, sequence });
        tree.lost = lost.collect();
        tree.lost.sort_unstable_by_key(|l| l.node);
        if !tree.unreadable.is_empty() {
            tree.unreadable.retain(|&n| tree.record[n as usize] != DEAD);
        }
        if self.wasted > WASTE.max(tree.names.len() / 4) {
            let mut names = Vec::with_capacity(tree.names.len() - self.wasted);
            self.wasted = 0;
            for n in 0..tree.len() {
                let start = names.len() as u32;
                names.extend_from_slice(tree.name(n as u32));
                tree.name_offset[n] = start;
            }
            tree.names = names;
        }
        applied
    }
}

fn count(tree: &mut Tree, folders: bool) -> &mut u64 {
    if folders { &mut tree.totals.folders } else { &mut tree.totals.files }
}

/// A node's numbers without those of what is inside.
fn own(tree: &Tree, node: u32) -> Numbers {
    let n = node as usize;
    let mut own = (tree.size[n], tree.allocated[n], tree.files[n]);
    if tree.is_dir(node) {
        for c in tree.children(node).filter(|&c| tree.parent[c as usize] == node) {
            let c = c as usize;
            own.0 = own.0.wrapping_sub(tree.size[c]);
            own.1 = own.1.wrapping_sub(tree.allocated[c]);
            own.2 = own.2.wrapping_sub(tree.files[c]);
        }
    }
    own
}

/// Gives a node other numbers, and all folders above it.
fn set(tree: &mut Tree, node: u32, numbers: Numbers) {
    let n = node as usize;
    let more = (
        numbers.0.wrapping_sub(tree.size[n]),
        numbers.1.wrapping_sub(tree.allocated[n]),
        numbers.2.wrapping_sub(tree.files[n]),
    );
    if more != (0, 0, 0) {
        add(tree, node, more);
    }
}

/// Adds to a node and all folders above it. What is less wraps around.
fn add(tree: &mut Tree, node: u32, more: Numbers) {
    let mut at = node as usize;
    while at != NONE as usize {
        tree.size[at] = tree.size[at].wrapping_add(more.0);
        tree.allocated[at] = tree.allocated[at].wrapping_add(more.1);
        tree.files[at] = tree.files[at].wrapping_add(more.2);
        at = tree.parent[at] as usize;
    }
}

/// A folder and all those it is in.
fn above(tree: &Tree, folder: u32) -> impl Iterator<Item = u32> + '_ {
    std::iter::successors(Some(folder), |&f| Some(tree.parent[f as usize]).filter(|&p| p != NONE))
}

/// Drops from a folder's list what is not in it any more.
fn unlink(tree: &mut Tree, folder: u32) {
    let mut next = std::mem::replace(&mut tree.first_child[folder as usize], NONE);
    let mut last = None;
    while next != NONE {
        let node = next;
        next = tree.next_sibling[node as usize];
        if tree.parent[node as usize] != folder {
            continue;
        }
        match last.replace(node) {
            None => tree.first_child[folder as usize] = node,
            Some(last) => tree.next_sibling[last as usize] = node,
        }
        tree.next_sibling[node as usize] = NONE;
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
