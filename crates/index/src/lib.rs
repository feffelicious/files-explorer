//! Links parsed records into a folder tree and sums sizes from the bottom up.
#![forbid(unsafe_code)]

mod build;
mod compare;
mod live;
#[cfg(any(test, feature = "model"))]
pub mod model;
pub mod store;

use fx_ntfs::{Batch, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, Stats};
use std::collections::HashMap;

pub use compare::{Change, Changes, compare};
pub use live::{Applied, Ask, DEAD, Live};

/// "No node", "no parent", "no child" and so on.
pub const NONE: u32 = u32::MAX;

/// Record number of nodes for something that is gone. See [`Tree::gone`].
pub const GONE: u32 = NONE - 2;

/// Name of the made-up folder that holds the file system's own files.
pub const SYSTEM_GROUP: &str = "File system";

/// One array per field. A node is one *name* of a file, so a hard-linked file
/// has several nodes, of which exactly one carries its size.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tree {
    pub parent: Vec<u32>,
    pub first_child: Vec<u32>,
    pub next_sibling: Vec<u32>,
    pub name_offset: Vec<u32>,
    pub name_len: Vec<u16>,
    /// [`NONE`] for the made-up "File system" folder.
    pub record: Vec<u32>,
    /// Goes up when the record is used for another file.
    pub sequence: Vec<u16>,
    pub attributes: Vec<u32>,
    pub modified: Vec<u64>,
    /// File size. For folders, the sum of everything inside.
    pub size: Vec<u64>,
    /// Size on disk. For folders, includes the folder itself.
    pub allocated: Vec<u64>,
    /// Number of files at or below this node. A file's further names count as 0.
    pub files: Vec<u32>,
    pub names: Vec<u8>,
    pub root: u32,
    /// Folders whose contents could not be read, in ascending order.
    pub unreadable: Vec<u32>,
    /// Nodes whose folder is not there, in ascending order.
    pub lost: Vec<Lost>,
    /// What nodes were that only keep the place of something that is gone.
    pub gone: HashMap<u32, Gone>,
    /// How many nodes stand for nothing, because what they were is gone.
    pub dead: u32,
    pub totals: Totals,
}

/// Something that was there until not long ago.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gone {
    record: u32,
    /// Length of the file, or of all files in the folder.
    pub size: u64,
    /// What it took up on disk, with everything inside.
    pub allocated: u64,
    pub files: u32,
    pub folder: bool,
    /// It is in the Recycle Bin, so it still takes up space.
    pub recycled: bool,
}

impl Gone {
    pub fn record(&self) -> u32 {
        self.record
    }
}

/// A file or folder without a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lost {
    pub node: u32,
    /// Record and sequence number of the folder it should be in.
    pub folder: u32,
    pub sequence: u16,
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

/// Zeros, with room for some more after them. Without that, everything would
/// have to be copied for the first new file, which takes longer than a frame.
pub fn zeros<T: bytemuck::Zeroable + Clone>(len: usize) -> Vec<T> {
    // The system gives memory that is cleared already, so this is quick.
    let mut all = vec![T::zeroed(); len + len / 16 + 1000];
    all.truncate(len);
    all
}

/// Names of the steps in building a tree, and how long they took.
pub type Steps = Vec<(&'static str, std::time::Duration)>;

impl Totals {
    fn add(&mut self, o: &Totals) {
        self.files += o.files;
        self.folders += o.folders;
        self.allocated = self.allocated.saturating_add(o.allocated);
        self.stats.add(&o.stats);
    }
}

impl Tree {
    /// Uses all cores, up to a point.
    pub fn build(batches: Vec<Batch>) -> Self {
        let cores = std::thread::available_parallelism().map_or(4, usize::from);
        Self::build_timed(batches, cores.min(16)).0
    }

    /// Also tells how long each step took. The tree does not depend on the number of threads.
    pub fn build_timed(batches: Vec<Batch>, threads: usize) -> (Self, Steps) {
        build::build(batches, threads.max(1))
    }

    /// The folders that can be reached from the root, every parent before its children.
    pub fn folders_from_root(&self) -> Vec<u32> {
        const DONE: u32 = NONE;
        const REACHED: u32 = NONE - 1;
        let folders: Vec<u32> = (0..self.len() as u32).filter(|&n| self.is_dir(n)).collect();
        // Following the parents is much faster than going through all children.
        // First upwards, each folder after all folders in it.
        let mut state = vec![0u32; self.len()];
        for &n in &folders {
            if let Some(waiting) = state.get_mut(self.parent[n as usize] as usize) {
                *waiting += 1;
            }
        }
        let mut order = Vec::with_capacity(folders.len());
        for &folder in &folders {
            let mut n = folder as usize;
            while state[n] == 0 {
                state[n] = DONE;
                order.push(n as u32);
                n = self.parent[n] as usize;
                if n == NONE as usize {
                    break;
                }
                state[n] -= 1;
            }
        }
        order.reverse();
        order.retain(|&n| {
            let parent = self.parent[n as usize] as usize;
            let reached = n == self.root || state.get(parent) == Some(&REACHED);
            if reached {
                state[n as usize] = REACHED;
            }
            reached
        });
        order
    }

    /// Number of nodes. Some of them can be [`DEAD`].
    pub fn len(&self) -> usize {
        self.parent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parent.is_empty()
    }

    pub fn is_dir(&self, node: u32) -> bool {
        self.attributes[node as usize] & FILE_ATTRIBUTE_DIRECTORY != 0
    }

    /// Whether this is the made-up "File system" folder, which is not part of any path.
    pub fn is_group(&self, node: u32) -> bool {
        self.record[node as usize] == NONE
    }

    /// Whether it only keeps the place of something that is gone.
    pub fn is_gone(&self, node: u32) -> bool {
        self.record[node as usize] == GONE
    }

    /// Whether the file's contents are in the cloud and not on this disk.
    pub fn is_online_only(&self, node: u32) -> bool {
        self.attributes[node as usize] & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS != 0
    }

    /// Whether another name of the same file carries its size.
    pub fn is_extra_link(&self, node: u32) -> bool {
        !self.is_dir(node) && self.files[node as usize] == 0 && !self.is_gone(node)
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
        self.len() * (4 * 7 + 2 * 2 + 8 * 3) + self.names.len()
    }
}

#[cfg(test)]
mod tests;
