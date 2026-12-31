//! Keeps the place of what is deleted while someone looks at the drive.
//!
//! What is gone leaves a node behind that has its name and stays in its folder,
//! but holds nothing and counts for nothing. [`Tree::gone`] tells what it was.
//! A folder takes everything in it along, so it leaves only one such node.

use super::{Applied, DEAD, Live, NONE, Numbers, Round, above, unlink};
use crate::{GONE, Gone, Tree};
use fx_ntfs::{Batch, FILE_ATTRIBUTE_DIRECTORY, FileEntry, Link, ROOT_RECORD};
use std::collections::{HashMap, HashSet};

/// Files smaller than this leave nothing behind if they have come only since.
/// Programs make small files and delete them again all the time.
pub(super) const LARGE: u64 = if cfg!(test) { 50_000 } else { 10_000_000 };
/// If there are more than this, the smallest are forgotten.
pub(super) const MOST: usize = if cfg!(test) { 60 } else { 20_000 };

/// What has to be known besides [`Tree::gone`].
#[derive(Default)]
pub struct Kept {
    /// Nodes for what has come since the beginning.
    pub(super) new: HashSet<u32>,
    /// For each folder, what is gone from it, by name in lower case.
    pub(super) places: HashMap<u32, HashMap<Vec<u8>, u32>>,
    /// For files and folders in the Recycle Bin, by record, the node in their old place.
    pub(super) recycled: HashMap<u32, u32>,
    /// What was left in a folder that is gone, as the news of it is still to
    /// come, and the node in the place of the folder.
    pub(super) left: HashMap<u32, u32>,
    /// What was forgotten of each folder, as there was too much. It counts
    /// again when the folder itself is gone.
    pub(super) rest: HashMap<u32, Numbers>,
}

impl Kept {
    /// Forgets something that is gone from a folder.
    pub(super) fn leave_out(&mut self, folder: u32, was: &Gone) {
        plus(self.rest.entry(folder).or_default(), (was.size, was.allocated, was.files));
    }
}

/// Something that is gone, or has gone to another folder.
pub struct Leaving {
    pub node: u32,
    pub record: u32,
    pub folder: u32,
    pub name: Vec<u8>,
    /// Of a folder that is gone, only its own.
    pub numbers: Numbers,
    pub attributes: u32,
    pub modified: u64,
    pub moved: bool,
}

impl Leaving {
    pub fn new(tree: &Tree, node: u32, record: u32, numbers: Numbers, moved: bool) -> Self {
        let n = node as usize;
        Self {
            node,
            record,
            folder: tree.parent[n],
            name: tree.name(node).to_owned(),
            numbers,
            attributes: tree.attributes[n],
            modified: tree.modified[n],
            moved,
        }
    }
}

pub(super) fn plus(a: &mut Numbers, b: Numbers) {
    *a = (a.0.wrapping_add(b.0), a.1.wrapping_add(b.1), a.2.wrapping_add(b.2));
}

pub(super) fn lower(name: &[u8]) -> Vec<u8> {
    match std::str::from_utf8(name) {
        Ok(name) => name.to_lowercase().into_bytes(),
        Err(_) => name.to_ascii_lowercase(),
    }
}

/// Every user of a Mac has one in their folder, and so does every other disk.
fn is_trash(name: &[u8]) -> bool {
    cfg!(target_os = "macos") && (name == b".Trash" || name == b".Trashes")
}

impl Live {
    /// From now on, what is deleted leaves something behind.
    pub fn keep_gone(&mut self) {
        self.kept.get_or_insert_default();
    }

    /// Goes with a folder that is gone.
    pub(super) fn go_along(&mut self, tree: &mut Tree, node: u32, folder: u32, round: &mut Round) {
        let was = tree.gone.get(&node).copied();
        self.forget(tree, node, &mut round.applied);
        if let (Some(was), Some(l)) = (was, round.leaving.iter_mut().find(|l| l.node == folder)) {
            plus(&mut l.numbers, (was.size, was.allocated, was.files));
        }
    }

    /// Takes away what keeps a place. The folder still lists it.
    fn forget(&mut self, tree: &mut Tree, node: u32, applied: &mut Applied) {
        let n = node as usize;
        let folder = std::mem::replace(&mut tree.parent[n], NONE);
        let was = tree.gone.remove(&node);
        if let Some(kept) = &mut self.kept {
            if let Some(places) = kept.places.get_mut(&folder) {
                places.retain(|_, n| *n != node);
                if places.is_empty() {
                    kept.places.remove(&folder);
                }
            }
            if let Some(was) = was.filter(|w| kept.recycled.get(&w.record) == Some(&node)) {
                kept.recycled.remove(&was.record);
            }
            kept.left.retain(|_, n| *n != node);
        }
        self.wasted += usize::from(tree.name_len[n]);
        tree.name_len[n] = 0;
        tree.record[n] = DEAD;
        tree.dead += 1;
        applied.removed.push(node);
        applied.changed.retain(|&c| c != node);
    }

    /// Leaves something in place of all that has gone in this round.
    pub(super) fn leave_behind(&mut self, tree: &mut Tree, round: &mut Round) {
        let Some(mut kept) = self.kept.take() else { return };
        let mut leaving = std::mem::take(&mut round.leaving);
        let bin = tree.children(tree.root).find(|&n| tree.name(n).eq_ignore_ascii_case(b"$Recycle.Bin"));
        let in_bin = |tree: &Tree, n: u32| {
            n != NONE
                && (bin.is_some() || cfg!(target_os = "macos"))
                && above(tree, n).any(|a| Some(a) == bin || is_trash(tree.name(a)))
        };
        // Folders that list something that has lost its place.
        let mut relink = Vec::new();
        let mut drop = Vec::new();

        let mut top: HashMap<u32, usize> = HashMap::new();
        for (i, l) in leaving.iter_mut().enumerate() {
            if !l.moved {
                top.insert(l.node, i);
                if let Some(rest) = kept.rest.remove(&l.node) {
                    plus(&mut l.numbers, rest);
                }
            }
            let Some(&place) = kept.recycled.get(&l.record) else { continue };
            if !l.moved {
                // The Recycle Bin was emptied.
                kept.recycled.remove(&l.record);
                if let Some(gone) = tree.gone.get_mut(&place) {
                    gone.recycled = false;
                    round.applied.changed.push(place);
                }
            } else if !in_bin(tree, l.node) {
                drop.push(place);
            }
        }
        // Everything goes with the outermost folder that is gone as well.
        let outermost = |mut i: usize| {
            while let Some(&above) = top.get(&leaving[i].folder) {
                i = above;
            }
            i
        };
        let with: Vec<usize> = (0..leaving.len()).map(outermost).collect();
        for i in 0..leaving.len() {
            if with[i] != i && !leaving[i].moved {
                let numbers = leaving[i].numbers;
                plus(&mut leaving[with[i]].numbers, numbers);
            }
        }

        let mut places: HashMap<u32, HashMap<Vec<u8>, usize>> = HashMap::new();
        for (i, l) in leaving.iter().enumerate() {
            let new = if l.moved { kept.new.contains(&l.node) } else { kept.new.remove(&l.node) };
            if let Some(place) = kept.left.remove(&l.node).filter(|_| !l.moved && with[i] == i)
                && let Some(gone) = tree.gone.get_mut(&place)
            {
                let mut all = (gone.size, gone.allocated, gone.files);
                plus(&mut all, l.numbers);
                (gone.size, gone.allocated, gone.files) = all;
                round.applied.changed.push(place);
                continue;
            }
            let there = |f: u32| above(tree, f).last() == Some(tree.root) && !in_bin(tree, f);
            let leaves = if l.moved { in_bin(tree, l.node) } else { with[i] == i };
            if leaves
                && l.folder != NONE
                && tree.record[l.folder as usize] < GONE
                && there(l.folder)
                && (!new || l.numbers.1 >= LARGE)
            {
                places.entry(l.folder).or_default().insert(lower(&l.name), i);
            }
        }
        // Another file with the same name takes the place. That is how most programs save.
        for (&folder, names) in &mut places {
            for n in tree.children(folder).filter(|&n| tree.record[n as usize] != GONE) {
                if names.is_empty() {
                    break;
                }
                names.remove(&lower(tree.name(n)));
            }
            let older = kept.places.get(&folder);
            drop.extend(names.keys().filter_map(|name| older?.get(name)).copied());
        }
        if !kept.places.is_empty() {
            let Applied { added, moved, changed, .. } = &round.applied;
            for &n in added.iter().chain(moved).chain(changed) {
                let same = kept.places.get(&tree.parent[n as usize]);
                let same = same.and_then(|names| names.get(&lower(tree.name(n))));
                drop.extend(same.filter(|&&place| place != n));
            }
            if leaving.iter().any(|l| l.moved) {
                drop.extend(tree.gone.keys().filter(|&&n| in_bin(tree, n)));
            }
        }
        kept.new.extend(&round.applied.added);
        self.kept = Some(kept);
        drop.sort_unstable();
        drop.dedup();
        for place in drop {
            relink.push(tree.parent[place as usize]);
            self.forget(tree, place, &mut round.applied);
        }

        let mut behind: HashMap<usize, u32> = HashMap::new();
        for (folder, i) in places.into_iter().flat_map(|(f, names)| names.into_values().map(move |i| (f, i)))
        {
            let l = &leaving[i];
            let (size, allocated, files) = l.numbers;
            let folder_itself = l.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
            let was =
                Gone { record: l.record, size, allocated, files, folder: folder_itself, recycled: l.moved };
            let node = self.leave(tree, folder, &l.name, (l.attributes, l.modified), was, &mut round.applied);
            behind.insert(i, node);
            round.applied.replaced.push((l.node, node));
        }
        for (node, folder) in std::mem::take(&mut round.left) {
            let place = top.get(&folder).and_then(|&i| behind.get(&with[i]));
            if let (Some(&place), Some(kept)) = (place, &mut self.kept) {
                kept.left.insert(node, place);
            }
        }
        if tree.gone.len() > MOST {
            let mut all: Vec<(u64, u32)> = tree.gone.iter().map(|(&n, g)| (g.allocated, n)).collect();
            all.sort_unstable();
            for &(_, place) in &all[..MOST / 2] {
                let folder = tree.parent[place as usize];
                relink.push(folder);
                if let (Some(was), Some(kept)) = (tree.gone.get(&place), &mut self.kept) {
                    kept.leave_out(folder, was);
                }
                self.forget(tree, place, &mut round.applied);
            }
            // Those that were there for only a moment.
            let removed: HashSet<u32> = round.applied.removed.iter().copied().collect();
            let both: HashSet<u32> =
                round.applied.added.iter().copied().filter(|n| removed.contains(n)).collect();
            round.applied.added.retain(|n| !both.contains(n));
            round.applied.replaced.retain(|(_, n)| !both.contains(n));
        }
        relink.sort_unstable();
        relink.dedup();
        for folder in relink.into_iter().filter(|&f| f != NONE) {
            unlink(tree, folder);
            if tree.record[folder as usize] != DEAD {
                round.applied.folders.push(folder);
            }
        }
    }

    /// Leaves something in a folder in place of what is gone. `about` are its attributes and date.
    pub(super) fn leave(
        &mut self,
        tree: &mut Tree,
        folder: u32,
        name: &[u8],
        about: (u32, u64),
        was: Gone,
        applied: &mut Applied,
    ) -> u32 {
        let node = self.create(tree, GONE, name);
        let n = node as usize;
        tree.parent[n] = folder;
        tree.next_sibling[n] = std::mem::replace(&mut tree.first_child[folder as usize], node);
        tree.attributes[n] = about.0 & !FILE_ATTRIBUTE_DIRECTORY;
        tree.modified[n] = about.1;
        let kept = self.kept.get_or_insert_default();
        kept.places.entry(folder).or_default().insert(lower(name), node);
        if was.recycled {
            kept.recycled.insert(was.record, node);
        }
        tree.gone.insert(node, was);
        applied.added.push(node);
        applied.folders.push(folder);
        node
    }

    /// What there would be to say if these had gone to the Recycle Bin, for
    /// when nobody tells: their records, and what is left of them.
    fn without(&self, tree: &Tree, nodes: &[u32]) -> (Vec<u32>, Batch) {
        let mut inside = HashSet::new();
        let mut todo = nodes.to_vec();
        while let Some(node) = todo.pop() {
            if node != tree.root && tree.record[node as usize] < GONE && inside.insert(node) {
                todo.extend(tree.children(node));
            }
        }
        let mut records: Vec<u32> = inside.iter().map(|&n| tree.record[n as usize]).collect();
        records.sort_unstable();
        records.dedup();
        let mut now = Batch::default();
        for &record in &records {
            let Some(names) = self.several.get(&record) else { continue };
            let others: Vec<u32> = names.iter().copied().filter(|n| !inside.contains(n)).collect();
            let n = self.nodes[record as usize] as usize;
            if others.is_empty() {
                continue;
            }
            now.files.push(FileEntry {
                record,
                sequence: tree.sequence[n],
                is_dir: false,
                attributes: tree.attributes[n],
                modified: tree.modified[n],
                size: tree.size[n],
                allocated: tree.allocated[n],
            });
            for other in others {
                let (parent, parent_sequence) = self.folder_of(tree, other);
                let name = tree.name(other);
                let (name_offset, name_len) = (now.names.len() as u32, name.len() as u16);
                now.links.push(Link { record, parent, parent_sequence, name_len, name_offset });
                now.names.extend_from_slice(name);
            }
        }
        (records, now)
    }

    /// Takes out what was moved to the Recycle Bin, if nobody else tells. What
    /// is known to be gone already is only marked.
    pub fn recycle(&mut self, tree: &mut Tree, nodes: &[u32]) -> Applied {
        self.keep_gone();
        if let Some(kept) = &mut self.kept {
            // Whoever has chosen them has seen them.
            kept.new.retain(|n| !nodes.contains(n));
        }
        let (records, now) = self.without(tree, nodes);
        debug_assert!(!records.contains(&ROOT_RECORD));
        let mut applied = self.apply(tree, &records, &now);
        for &node in nodes.iter().filter(|&&n| tree.is_gone(n)) {
            applied.changed.push(node);
            applied.folders.push(tree.parent[node as usize]);
        }
        for place in applied.replaced.iter().map(|(_, place)| place).chain(nodes) {
            if let (Some(gone), Some(kept)) = (tree.gone.get_mut(place), &mut self.kept) {
                gone.recycled = true;
                kept.recycled.insert(gone.record, *place);
            }
        }
        applied
    }

    /// How much is in the Recycle Bin that the tree does not have there, as
    /// nobody has told about it.
    pub fn only_marked(&self, tree: &Tree) -> u64 {
        self.marks_alone().filter_map(|place| tree.gone.get(&place)).map(|was| was.allocated).sum()
    }

    /// The places of those files and folders.
    pub fn marks_alone(&self) -> impl Iterator<Item = u32> {
        let marks = self.kept.iter().flat_map(|kept| &kept.recycled);
        marks.filter(|(record, _)| self.node(**record).is_none()).map(|(_, &place)| place)
    }

    /// Some of them are not in the Recycle Bin any more, but deleted.
    pub fn emptied(&mut self, tree: &mut Tree, places: &[u32]) -> Applied {
        let mut applied = Applied::default();
        for place in places {
            let Some(gone) = tree.gone.get_mut(place) else { continue };
            gone.recycled = false;
            if let Some(kept) = &mut self.kept {
                kept.recycled.remove(&gone.record);
            }
            applied.changed.push(*place);
            applied.folders.push(tree.parent[*place as usize]);
        }
        applied
    }
}

impl Tree {
    /// A copy with only what is there.
    pub fn without_gone(&self) -> Self {
        let mut tree = Self {
            parent: self.parent.clone(),
            first_child: self.first_child.clone(),
            next_sibling: self.next_sibling.clone(),
            name_offset: self.name_offset.clone(),
            name_len: self.name_len.clone(),
            record: self.record.clone(),
            sequence: self.sequence.clone(),
            attributes: self.attributes.clone(),
            modified: self.modified.clone(),
            size: self.size.clone(),
            allocated: self.allocated.clone(),
            files: self.files.clone(),
            names: self.names.clone(),
            root: self.root,
            unreadable: self.unreadable.clone(),
            lost: self.lost.clone(),
            gone: HashMap::new(),
            dead: self.dead + self.gone.len() as u32,
            totals: self.totals,
        };
        let mut folders = HashSet::new();
        for n in self.gone.keys().map(|&n| n as usize) {
            folders.insert(std::mem::replace(&mut tree.parent[n], NONE));
            tree.record[n] = DEAD;
            tree.name_len[n] = 0;
            (tree.attributes[n], tree.modified[n]) = (0, 0);
        }
        folders.into_iter().for_each(|f| unlink(&mut tree, f));
        for &n in self.gone.keys() {
            tree.next_sibling[n as usize] = NONE;
        }
        tree
    }
}
