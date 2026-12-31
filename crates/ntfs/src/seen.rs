//! What is in folders at some moment, for drives where Windows only tells in
//! which folders something has changed.

use crate::{FileEntry, push_name};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

/// Some folders, and everything directly in them.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    pub folders: Vec<SeenFolder>,
    pub entries: Vec<SeenEntry>,
    /// All names as WTF-8.
    pub names: Vec<u8>,
    /// Nothing more is known to have changed.
    pub up_to_date: bool,
    /// All names of a file tell the same about it, whichever was used. On Windows,
    /// only that one is up to date.
    pub names_agree: bool,
    /// The next number for files that do not bring one of their own.
    pub next: Arc<AtomicU32>,
}

#[derive(Debug, Clone, Default)]
pub struct SeenFolder {
    /// The names on the way to it from the root folder, with `/` between them.
    pub path: Vec<u8>,
    /// What is in it, in [`Seen::entries`].
    pub entries: Range<usize>,
    /// If not, nobody knows what is in it.
    pub readable: bool,
    /// The folders in it are looked at too, now or later.
    pub deep: bool,
    /// This was asked for a second time, as nobody knew where to put it.
    pub again: bool,
}

#[derive(Debug, Clone)]
pub struct SeenEntry {
    /// Its record is [`Seen::NO_RECORD`] if only the name tells it apart from others.
    pub file: FileEntry,
    /// In [`Seen::names`].
    pub name: Range<usize>,
}

impl Seen {
    pub const NO_RECORD: u32 = u32::MAX;

    /// Adds something to the folder that is looked at now. The name is UTF-16LE.
    pub fn push(&mut self, file: FileEntry, utf16: &[u8]) {
        let start = self.names.len();
        push_name(&mut self.names, utf16);
        self.entries.push(SeenEntry { file, name: start..self.names.len() });
    }

    pub fn name(&self, entry: usize) -> &[u8] {
        &self.names[self.entries[entry].name.clone()]
    }
}

/// What Windows tells about a change. Paths are as in [`SeenFolder`], but lead to files too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// It is different, or not there any more.
    Changed(Vec<u8>),
    /// It was not there before, by this name.
    Arrived(Vec<u8>),
    /// It has another name now, in the same folder.
    Renamed(Vec<u8>, Vec<u8>),
}
