//! Links parsed records into a folder tree and sums sizes from the bottom up.
#![forbid(unsafe_code)]

use fx_ntfs::{Batch, FileEntry, ROOT_RECORD, Stats};

/// "No node", "no parent", "no child" and so on.
pub const NONE: u32 = u32::MAX;

/// One array per field. A node is one *name* of a file, so a hard-linked file
/// has several nodes, of which exactly one carries its size.
#[derive(Debug, Default)]
pub struct Tree {
    pub parent: Vec<u32>,
    pub first_child: Vec<u32>,
    pub next_sibling: Vec<u32>,
    pub name_offset: Vec<u32>,
    pub name_len: Vec<u16>,
    pub record: Vec<u32>,
    pub attributes: Vec<u32>,
    pub modified: Vec<u64>,
    /// File size. For folders, the sum of everything inside.
    pub size: Vec<u64>,
    /// Size on disk. For folders, includes the folder itself.
    pub allocated: Vec<u64>,
    /// Number of files at or below this node.
    pub files: Vec<u32>,
    pub names: Vec<u8>,
    pub root: u32,
    pub totals: Totals,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub folders: u64,
    /// Names beyond the first of hard-linked files.
    pub extra_links: u64,
    /// Bytes allocated to every record in use, whether or not it has a place in the tree.
    pub allocated: u64,
    /// Files and folders with no usable path to the root, and what they occupy.
    pub unplaced: u64,
    pub unplaced_allocated: u64,
    pub stats: Stats,
}

impl Tree {
    pub fn build(batches: Vec<Batch>) -> Self {
        let file_count: usize = batches.iter().map(|b| b.files.len()).sum();
        let link_count: usize = batches.iter().map(|b| b.links.len()).sum();
        let name_bytes: usize = batches.iter().map(|b| b.names.len()).sum();
        assert!(link_count < NONE as usize && name_bytes <= u32::MAX as usize, "too many files");

        let mut totals = Totals::default();
        let mut files: Vec<FileEntry> = Vec::with_capacity(file_count);
        for b in &batches {
            files.extend_from_slice(&b.files);
            totals.stats.add(&b.stats);
        }

        // Record number -> index in `files`.
        let slots = files.iter().map(|f| f.record as usize + 1).max().unwrap_or(0);
        let mut slot = vec![NONE; slots];
        for (i, f) in files.iter().enumerate() {
            slot[f.record as usize] = i as u32;
        }
        let find = |record: u32| slot.get(record as usize).copied().filter(|&i| i != NONE);

        for part in batches.iter().flat_map(|b| &b.parts) {
            if let Some(i) = find(part.base) {
                let f = &mut files[i as usize];
                if f.sequence == part.base_sequence {
                    f.allocated = f.allocated.saturating_add(part.allocated);
                    f.size = part.size.unwrap_or(f.size);
                }
            }
        }

        let mut t = Tree {
            parent: vec![NONE; link_count],
            first_child: vec![NONE; link_count],
            next_sibling: vec![NONE; link_count],
            name_offset: Vec::with_capacity(link_count),
            name_len: Vec::with_capacity(link_count),
            record: Vec::with_capacity(link_count),
            attributes: vec![0; link_count],
            modified: vec![0; link_count],
            size: vec![0; link_count],
            allocated: vec![0; link_count],
            files: vec![0; link_count],
            names: Vec::with_capacity(name_bytes),
            root: NONE,
            totals,
        };

        // The node that carries each file's size: the link whose folder has the
        // lowest record number, so the choice is the same on every scan.
        let mut owner = vec![(NONE, NONE); files.len()];
        let mut links = Vec::with_capacity(link_count);
        for b in &batches {
            let base = t.names.len() as u32;
            t.names.extend_from_slice(&b.names);
            for l in &b.links {
                let node = links.len() as u32;
                t.name_offset.push(base + l.name_offset);
                t.name_len.push(l.name_len);
                t.record.push(l.record);
                let file = find(l.record).unwrap_or(NONE);
                links.push((file, l.parent, l.parent_sequence));
                if file != NONE {
                    let o = &mut owner[file as usize];
                    if o.0 == NONE {
                        *o = (node, l.parent);
                    } else {
                        t.totals.extra_links += 1;
                        if l.parent < o.1 {
                            *o = (node, l.parent);
                        }
                    }
                }
            }
        }
        drop(batches);

        for (node, &(file, parent, parent_sequence)) in links.iter().enumerate() {
            if file == NONE {
                continue;
            }
            let f = &files[file as usize];
            t.attributes[node] = f.attributes;
            t.modified[node] = f.modified;
            if owner[file as usize].0 == node as u32 {
                t.size[node] = f.size;
                t.allocated[node] = f.allocated;
                t.files[node] = u32::from(!f.is_dir);
            }
            if f.record == ROOT_RECORD {
                t.root = node as u32;
                continue;
            }
            let Some(p) = find(parent) else { continue };
            let pf = &files[p as usize];
            let p = owner[p as usize].0;
            if pf.is_dir && pf.sequence == parent_sequence && p != NONE {
                t.parent[node] = p;
                t.next_sibling[node] = t.first_child[p as usize];
                t.first_child[p as usize] = node as u32;
            }
        }

        t.sum_up();

        for f in &files {
            t.totals.allocated = t.totals.allocated.saturating_add(f.allocated);
            if f.is_dir {
                t.totals.folders += 1;
            } else {
                t.totals.files += 1;
            }
        }
        // Whatever the root cannot reach: orphans, parent loops and nameless system records.
        let (placed, placed_folders) = t.placed();
        t.totals.unplaced = (files.len() as u64).saturating_sub(placed + placed_folders);
        let in_tree = t.allocated.get(t.root as usize).copied().unwrap_or(0);
        t.totals.unplaced_allocated = t.totals.allocated.saturating_sub(in_tree);
        t
    }

    /// Folders in an order where every parent comes before its children.
    pub fn folders_from_root(&self) -> Vec<u32> {
        let mut order = Vec::new();
        if self.root != NONE {
            order.push(self.root);
        }
        let mut next = 0;
        while let Some(&dir) = order.get(next) {
            next += 1;
            order.extend(self.children(dir).filter(|&c| self.is_dir(c)));
        }
        order
    }

    /// Only folders the root reaches are summed, so a damaged parent loop is harmless.
    fn sum_up(&mut self) {
        for &dir in self.folders_from_root().iter().rev() {
            let (mut size, mut allocated, mut files) = (0u64, 0u64, 0u32);
            let mut c = self.first_child[dir as usize];
            while c != NONE {
                let i = c as usize;
                size = size.saturating_add(self.size[i]);
                allocated = allocated.saturating_add(self.allocated[i]);
                files = files.saturating_add(self.files[i]);
                c = self.next_sibling[i];
            }
            let d = dir as usize;
            self.size[d] = self.size[d].saturating_add(size);
            self.allocated[d] = self.allocated[d].saturating_add(allocated);
            self.files[d] = self.files[d].saturating_add(files);
        }
    }

    fn placed(&self) -> (u64, u64) {
        let files = self.files.get(self.root as usize).copied().unwrap_or(0);
        (u64::from(files), self.folders_from_root().len() as u64)
    }

    pub fn len(&self) -> usize {
        self.parent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parent.is_empty()
    }

    pub fn is_dir(&self, node: u32) -> bool {
        self.attributes[node as usize] & fx_ntfs::FILE_ATTRIBUTE_DIRECTORY != 0
    }

    pub fn children(&self, node: u32) -> impl Iterator<Item = u32> + '_ {
        let mut next = self.first_child[node as usize];
        std::iter::from_fn(move || {
            let current = (next != NONE).then_some(next)?;
            next = self.next_sibling[current as usize];
            Some(current)
        })
    }

    /// Name as WTF-8.
    pub fn name(&self, node: u32) -> &[u8] {
        let start = self.name_offset[node as usize] as usize;
        &self.names[start..start + usize::from(self.name_len[node as usize])]
    }

    /// Memory held by the arrays and names.
    pub fn bytes(&self) -> usize {
        self.len() * (4 * 7 + 2 + 8 * 3) + self.names.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_ntfs::Part;

    fn add(b: &mut Batch, record: u32, dir: bool, allocated: u64, links: &[(u32, u16, &str)]) {
        b.files.push(FileEntry {
            record,
            sequence: 1,
            is_dir: dir,
            attributes: if dir { 0x10 } else { 0x20 },
            size: allocated / 2,
            allocated,
            ..Default::default()
        });
        for (parent, seq, name) in links {
            let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            assert!(b.push_link(record, *parent, *seq, &utf16));
        }
    }

    fn node(t: &Tree, name: &str) -> usize {
        (0..t.len() as u32).find(|&n| t.name(n) == name.as_bytes()).unwrap() as usize
    }

    #[test]
    fn sums_links_parts_and_orphans() {
        let mut a = Batch::default();
        let mut b = Batch::default();
        // Children come before parents, and in another batch, as happens on real disks.
        add(&mut a, 30, false, 100, &[(21, 1, "deep.bin")]);
        add(&mut a, 31, false, 40, &[(21, 1, "linked-b"), (20, 1, "linked-a")]);
        add(&mut a, 32, false, 7, &[(99, 1, "orphan")]);
        add(&mut a, 33, false, 9, &[(20, 2, "stale parent sequence")]);
        add(&mut a, 34, true, 5, &[(35, 1, "loop1")]);
        add(&mut a, 35, true, 5, &[(34, 1, "loop2")]);
        add(&mut b, 5, true, 1, &[(5, 1, ".")]);
        add(&mut b, 20, true, 2, &[(5, 1, "dir")]);
        add(&mut b, 21, true, 3, &[(20, 1, "sub")]);
        add(&mut b, 15, false, 11, &[]);
        b.parts.push(Part { base: 30, base_sequence: 1, size: Some(5000), allocated: 1000 });
        b.parts.push(Part { base: 30, base_sequence: 9, size: Some(1), allocated: 1 });

        let t = Tree::build(vec![a, b]);
        assert_eq!(t.allocated[node(&t, "deep.bin")], 1100);
        assert_eq!(t.size[node(&t, "deep.bin")], 5000);
        assert_eq!(t.allocated[node(&t, "linked-a")], 40, "charged to the lowest folder record");
        assert_eq!(t.allocated[node(&t, "linked-b")], 0);
        assert_eq!(t.allocated[node(&t, "sub")], 1103);
        assert_eq!(t.allocated[node(&t, "dir")], 1145);
        assert_eq!(t.allocated[t.root as usize], 1146);
        assert_eq!(t.files[t.root as usize], 2);

        assert_eq!((t.totals.files, t.totals.folders, t.totals.extra_links), (5, 5, 1));
        assert_eq!(t.totals.allocated, 1146 + 7 + 9 + 5 + 5 + 11);
        assert_eq!((t.totals.unplaced, t.totals.unplaced_allocated), (5, 37));
    }

    #[test]
    fn empty_input() {
        let t = Tree::build(vec![]);
        assert!(t.is_empty());
        assert_eq!(t.root, NONE);
    }
}
