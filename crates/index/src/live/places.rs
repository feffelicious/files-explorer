//! For drives where nobody tells which files have changed, only in which
//! folders something did. Someone looks at what is in those folders now, and
//! here it is compared with what was known of them.
//!
//! What is not in its folder any more is either somewhere else or gone. If it
//! is seen somewhere else later, a folder comes back without its contents, so
//! someone has to look at those again.

use super::{Applied, Live, NONE, own};
use crate::{GONE, Tree};
use fx_ntfs::{Batch, FILE_ATTRIBUTE_DIRECTORY, FileEntry, Link, ROOT_RECORD, Seen};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;

/// A folder to look at, as there is something new about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// As in [`fx_ntfs::SeenFolder`].
    pub path: Vec<u8>,
    /// With all folders in it.
    pub deep: bool,
    /// It was looked at before, but nobody knew where it belongs.
    pub again: bool,
}

/// Record and sequence number of a folder.
type Place = (u32, u16);

/// Finds folders by their paths, as they are once everything is applied.
struct Finder<'a> {
    tree: &'a Tree,
    live: &'a Live,
    seen: &'a Seen,
    /// The record of each entry.
    records: Vec<u32>,
    /// Folders that someone has looked at.
    listed: HashSet<u32>,
    /// The folders in those, by the record of the folder they are in, and their name.
    inside: HashMap<(u32, &'a [u8]), usize>,
    /// The folders in others, by node.
    before: HashMap<u32, HashMap<&'a [u8], u32>>,
    known: HashMap<&'a [u8], Option<Place>>,
}

impl<'a> Finder<'a> {
    fn new(tree: &'a Tree, live: &'a Live, seen: &'a Seen) -> Self {
        Self {
            tree,
            live,
            seen,
            records: seen.entries.iter().map(|e| e.file.record).collect(),
            listed: HashSet::new(),
            inside: HashMap::new(),
            before: HashMap::new(),
            known: HashMap::new(),
        }
    }

    /// The node of a folder, if it was there before.
    fn node(&self, (record, sequence): Place) -> Option<u32> {
        let same = |&n: &u32| self.tree.is_dir(n) && self.tree.sequence[n as usize] == sequence;
        self.live.node(record).filter(same)
    }

    fn find(&mut self, path: &'a [u8]) -> Option<Place> {
        let root = self.tree.root as usize;
        let mut place = (self.tree.record[root], self.tree.sequence[root]);
        if path.is_empty() {
            return Some(place);
        }
        let mut end = 0;
        for name in path.split(|&b| b == b'/') {
            end += name.len();
            let way = &path[..end];
            end += 1;
            let found = match self.known.get(way) {
                Some(&found) => found,
                None => {
                    let found = self.step(place, name);
                    self.known.insert(way, found);
                    found
                }
            };
            place = found?;
        }
        Some(place)
    }

    fn step(&mut self, folder: Place, name: &'a [u8]) -> Option<Place> {
        if self.listed.contains(&folder.0) {
            let &entry = self.inside.get(&(folder.0, name))?;
            return Some((self.records[entry], self.seen.entries[entry].file.sequence));
        }
        let (tree, node) = (self.tree, self.node(folder)?);
        let folders = || tree.children(node).filter(|&n| tree.is_dir(n)).map(|n| (tree.name(n), n)).collect();
        let &node = self.before.entry(node).or_insert_with(folders).get(name)?;
        Some((tree.record[node as usize], tree.sequence[node as usize]))
    }

    /// Notes what is in a folder. Files without a number get the one they had
    /// before, or a new one.
    fn list(&mut self, folder: Place, entries: std::ops::Range<usize>) {
        let (tree, seen) = (self.tree, self.seen);
        let mut before = None;
        for i in entries {
            let file = &seen.entries[i].file;
            if self.records[i] == Seen::NO_RECORD {
                let before = before.get_or_insert_with(|| {
                    let there = self.node(folder).into_iter().flat_map(|n| tree.children(n));
                    let there = there.filter(|&n| !tree.is_gone(n));
                    there.map(|n| (tree.name(n), n)).collect::<HashMap<_, _>>()
                });
                let same = before.get(seen.name(i)).filter(|&&n| tree.is_dir(n) == file.is_dir);
                self.records[i] = match same {
                    Some(&n) => tree.record[n as usize],
                    None => seen.next.fetch_add(1, Relaxed),
                };
            }
            if file.is_dir {
                self.inside.insert((folder.0, seen.name(i)), i);
            }
        }
        self.listed.insert(folder.0);
    }
}

/// What someone saw in a folder that has a place.
struct Listing {
    folder: Place,
    /// If it was there before.
    node: Option<u32>,
    /// Its number in [`Seen::folders`].
    seen: usize,
}

impl Live {
    /// Brings the tree up to date with what is in some of its folders now.
    /// Also tells which folders have to be looked at because of that.
    pub fn look(&mut self, tree: &mut Tree, seen: &Seen) -> (Applied, Vec<Ask>) {
        let mut asks = Vec::new();
        let mut finder = Finder::new(tree, self, seen);
        // This way, folders come before those inside them.
        let paths: HashMap<&[u8], usize> =
            seen.folders.iter().enumerate().map(|(i, f)| (&f.path[..], i)).collect();
        let mut paths: Vec<_> = paths.into_iter().collect();
        paths.sort_unstable();
        let mut listings = Vec::with_capacity(paths.len());
        let mut unreadable = Vec::new();
        for (path, i) in paths {
            let folder = &seen.folders[i];
            let Some(place) = finder.find(path) else {
                // What there is to know about the folders above it may still be to come.
                if !folder.again {
                    asks.push(Ask { path: path.to_owned(), deep: folder.deep, again: true });
                }
                continue;
            };
            if folder.readable {
                listings.push(Listing { folder: place, node: finder.node(place), seen: i });
                finder.list(place, folder.entries.clone());
            } else {
                unreadable.push(place.0);
            }
        }
        let Finder { records, listed, .. } = finder;

        // The date of a folder says that something was added, removed or renamed
        // in it. ReFS may tell nothing else when a folder is deleted.
        let mut later = HashSet::new();
        for i in listings.iter().flat_map(|l| seen.folders[l.seen].entries.clone()) {
            let file = &seen.entries[i].file;
            let before = self.node(records[i]).filter(|&n| file.is_dir && is_same(tree, n, file));
            if before.is_some_and(|n| tree.modified[n as usize] != file.modified) {
                later.insert(records[i]);
            }
        }
        let (changed, now) = self.differences(tree, seen, &listings, &records);
        let applied = self.apply(tree, &changed, &now);

        for l in &listings {
            if let (Some(node), false) = (self.node(l.folder.0), tree.unreadable.is_empty()) {
                tree.unreadable.retain(|&n| n != node);
            }
        }
        for &record in &unreadable {
            tree.unreadable.extend(self.node(record).filter(|n| !tree.unreadable.contains(n)));
        }
        tree.unreadable.sort_unstable();
        let added: HashSet<u32> = applied.added.iter().copied().filter(|&n| tree.is_dir(n)).collect();
        if !added.is_empty() || !later.is_empty() {
            let shallow = listings.iter().map(|l| &seen.folders[l.seen]).filter(|f| !f.deep);
            for i in shallow.flat_map(|f| f.entries.clone()) {
                let record = records[i];
                let other =
                    seen.entries[i].file.is_dir && !listed.contains(&record) && !unreadable.contains(&record);
                if let Some(node) = self.node(record).filter(|_| other) {
                    let deep = added.contains(&node);
                    if deep || later.contains(&record) {
                        asks.push(Ask { path: way_to(tree, node), deep, again: false });
                    }
                }
            }
        }
        if seen.names_agree {
            // A name is gone, and what happened to the file before was only told about
            // that one. The folders with its other names have the truth.
            let known: HashSet<u32> = records.iter().copied().collect();
            let mut folders = HashSet::new();
            for &record in changed.iter().filter(|r| !known.contains(r)) {
                let Some(node) = self.node(record).filter(|&n| !tree.is_dir(n)) else { continue };
                let names = self.several.get(&record).map_or(&[][..], |names| names);
                let names = if names.is_empty() { &[node][..] } else { names };
                folders.extend(names.iter().map(|&n| tree.parent[n as usize]).filter(|&f| f != NONE));
            }
            let folders = folders.into_iter().filter(|&f| !listed.contains(&tree.record[f as usize]));
            asks.extend(folders.map(|f| Ask { path: way_to(tree, f), deep: false, again: false }));
        }
        (applied, asks)
    }

    /// The records that are not as they were, and everything about those that
    /// are still in use.
    fn differences(
        &self,
        tree: &Tree,
        seen: &Seen,
        listings: &[Listing],
        records: &[u32],
    ) -> (Vec<u32>, Batch) {
        let usable = |record: u32| record < GONE && record != ROOT_RECORD;
        let there = |f: u32| tree.children(f).filter(|&n| !tree.is_gone(n));
        // Whatever has no place now was seen while it moved, and will be seen again if it is still there.
        let mut touched: HashSet<u32> = self.lost.keys().map(|&n| tree.record[n as usize]).collect();
        // Folders whose names all count anew, if they are to count at all.
        let mut cleared: HashSet<u32> = HashSet::new();
        for l in listings {
            let mut same = Vec::new();
            for i in seen.folders[l.seen].entries.clone().filter(|&i| usable(records[i])) {
                let file = &seen.entries[i].file;
                let node = l.node.and_then(|f| self.name_in(tree, f, records[i], seen.name(i)));
                match node.filter(|&n| is_same(tree, n, file)) {
                    Some(n) => {
                        same.push(n);
                        if self.differs(tree, n, records[i], file, seen.names_agree) {
                            touched.insert(records[i]);
                        }
                    }
                    None => {
                        touched.insert(records[i]);
                    }
                }
            }
            let Some(folder) = l.node else { continue };
            cleared.insert(folder);
            if there(folder).count() != same.len() {
                let same: HashSet<u32> = same.into_iter().collect();
                let others = there(folder).filter(|n| !same.contains(n));
                touched.extend(others.map(|n| tree.record[n as usize]));
            }
        }

        let entries = || {
            listings.iter().flat_map(|l| {
                let folder = l.folder;
                seen.folders[l.seen].entries.clone().map(move |i| (folder, i))
            })
        };
        let folders = entries().filter(|&(_, i)| seen.entries[i].file.is_dir);
        let folders: HashMap<u32, usize> = folders.map(|(_, i)| (records[i], i)).collect();
        let is_elsewhere = |n: u32| {
            let seen_at = folders.get(&tree.record[n as usize]);
            seen_at.is_some_and(|&i| is_same(tree, n, &seen.entries[i].file))
        };
        // Everything in a folder goes with it, unless it was seen elsewhere.
        let before = touched.iter().filter_map(|&r| self.node(r)).filter(|&n| tree.is_dir(n));
        let mut gone: Vec<u32> = before.filter(|&n| !is_elsewhere(n)).collect();
        let mut gone_since = HashSet::new();
        while let Some(folder) = gone.pop() {
            cleared.insert(folder);
            gone_since.insert(folder);
            for n in there(folder) {
                touched.insert(tree.record[n as usize]);
                if tree.is_dir(n) && !is_elsewhere(n) {
                    gone.push(n);
                }
            }
        }

        // Where everything that has changed was seen.
        let mut places: HashMap<u32, Vec<(Place, usize)>> = HashMap::new();
        for (folder, i) in entries().filter(|&(_, i)| touched.contains(&records[i])) {
            // The folder can be gone since someone looked at what is in it.
            let there = match folders.get(&folder.0) {
                Some(&i) => seen.entries[i].file.sequence == folder.1,
                None => self.node(folder.0).is_none_or(|n| !gone_since.contains(&n)),
            };
            if there {
                places.entry(records[i]).or_default().push((folder, i));
            }
        }
        let mut changed: Vec<u32> = touched.into_iter().filter(|&r| usable(r)).collect();
        changed.sort_unstable();
        let mut now = Batch::default();
        for &record in &changed {
            let mut seen_at = places.remove(&record).unwrap_or_default();
            if let Some(&(_, last)) = seen_at.last() {
                // A number can be used again while someone looks at one folder after the other.
                let about = |i: usize| (seen.entries[i].file.sequence, seen.entries[i].file.is_dir);
                seen_at.retain(|&(_, i)| about(i) == about(last));
            }
            // Of several names, not all are up to date. The latest one knows best.
            let newest = seen_at.iter().rev().max_by_key(|(_, i)| seen.entries[*i].file.modified);
            let newest = newest.map(|&(_, i)| FileEntry { record, ..seen.entries[i].file });
            let carrier = self.node(record).filter(|&n| newest.is_none_or(|f| is_same(tree, n, &f)));
            let several = self.several.get(&record).map_or(&[][..], |names| names);
            let names = if several.is_empty() { carrier.as_slice() } else { several };
            let others = names.iter().copied().filter(|&n| {
                let folder = tree.parent[n as usize];
                carrier.is_some() && !tree.is_dir(n) && folder != NONE && !cleared.contains(&folder)
            });
            let others: Vec<u32> = others.collect();
            let mut file = match newest {
                Some(file) => file,
                None if others.is_empty() => continue,
                None => FileEntry { record, ..Default::default() },
            };
            if let Some(n) = carrier.map(|n| n as usize)
                && (newest.is_none()
                    || !seen.names_agree
                        && others.len() + seen_at.len() > 1
                        && tree.modified[n] > file.modified)
            {
                file = FileEntry {
                    record,
                    sequence: tree.sequence[n],
                    is_dir: false,
                    attributes: tree.attributes[n],
                    modified: tree.modified[n],
                    size: tree.size[n],
                    allocated: tree.allocated[n],
                };
            }
            now.files.push(file);
            let mut push = |(parent, parent_sequence): Place, name: &[u8]| {
                let (name_offset, name_len) = (now.names.len() as u32, name.len() as u16);
                now.links.push(Link { record, parent, parent_sequence, name_len, name_offset });
                now.names.extend_from_slice(name);
            };
            // A folder has one name. It can have moved from one folder to the
            // next between looking at the two.
            let from = if file.is_dir { seen_at.len() - 1 } else { 0 };
            for &(folder, i) in &seen_at[from..] {
                push(folder, seen.name(i));
            }
            for n in others {
                push(self.folder_of(tree, n), tree.name(n));
            }
        }
        (changed, now)
    }

    /// The node for a file's name in a folder.
    fn name_in(&self, tree: &Tree, folder: u32, record: u32, name: &[u8]) -> Option<u32> {
        let is = |n: u32| tree.parent[n as usize] == folder && tree.name(n) == name;
        match self.several.get(&record) {
            Some(names) => names.iter().copied().find(|&n| is(n)),
            None => self.node(record).filter(|&n| is(n)),
        }
    }

    /// Whether there is anything new about a file or folder with the same name and place.
    fn differs(&self, tree: &Tree, node: u32, record: u32, file: &FileEntry, agree: bool) -> bool {
        let n = node as usize;
        let dir = if file.is_dir { FILE_ATTRIBUTE_DIRECTORY } else { 0 };
        let attributes = file.attributes & !FILE_ATTRIBUTE_DIRECTORY | dir;
        let about = (attributes, file.modified) != (tree.attributes[n], tree.modified[n]);
        if file.is_dir {
            // Only few file systems tell what a folder takes up itself.
            return about || file.allocated > 0 && own(tree, node).1 != file.allocated;
        }
        if !agree && self.several.contains_key(&record) && file.modified < tree.modified[n] {
            // It was changed under another name, and this one does not know yet.
            // So it is not noticed if someone sets the date back.
            return false;
        }
        let carrier = self.nodes[record as usize] as usize;
        about || (file.size, file.allocated) != (tree.size[carrier], tree.allocated[carrier])
    }
}

/// Whether this is the same file or folder, and not a later one with the same number.
fn is_same(tree: &Tree, node: u32, file: &FileEntry) -> bool {
    tree.sequence[node as usize] == file.sequence && tree.is_dir(node) == file.is_dir
}

/// The names on the way to a node from the root, with `/` between them.
fn way_to(tree: &Tree, node: u32) -> Vec<u8> {
    let mut names = Vec::new();
    let mut at = node;
    while at != tree.root && at != NONE {
        names.push(tree.name(at));
        at = tree.parent[at as usize];
    }
    names.reverse();
    names.join(&b'/')
}

#[cfg(test)]
#[path = "places_tests.rs"]
mod tests;
