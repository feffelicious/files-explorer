//! Which drives there are.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Fixed,
    Removable,
    Network,
    Optical,
    /// Made from memory by a driver.
    Memory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    pub letter: char,
    pub kind: Kind,
    /// Missing if there is nothing in the drive, or it does not answer.
    pub volume: Option<Volume>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// The name the user gave it. Often empty.
    pub label: String,
    /// `NTFS`, `ReFS`, `exFAT` and so on.
    pub file_system: String,
    /// A number it got when it was formatted.
    pub serial: u32,
    pub capacity: u64,
    pub free: u64,
}

impl Volume {
    /// Whether its MFT can be read.
    pub fn is_ntfs(&self) -> bool {
        self.file_system == "NTFS"
    }
}

/// The letters in use. Does not touch the drives, so it is quick.
#[cfg(windows)]
pub fn letters() -> Vec<(char, Kind)> {
    crate::win::drive_letters()
}

/// Asks a drive about itself. Can take many seconds if a disk has to start
/// spinning, or a network drive is out of reach.
#[cfg(windows)]
pub fn volume(letter: char) -> Option<Volume> {
    crate::win::describe_volume(letter).ok()
}
