//! What things are called on this system.

#[cfg(not(target_os = "macos"))]
mod own {
    pub const SYSTEM: &str = "Windows";
    pub const BIN: &str = "Recycle Bin";
    pub const DRIVE: &str = "drive";
    pub const DRIVES: &str = "Drives";
    /// The keys to scan again, and for the settings.
    pub const AGAIN: &str = "F5";
    pub const SETTINGS: &str = "Ctrl+,";
    pub const SAVE: &str = "Ctrl+S";
    pub const LINE_END: &str = "\r\n";
}

#[cfg(target_os = "macos")]
mod own {
    pub const SYSTEM: &str = "macOS";
    pub const BIN: &str = "Trash";
    pub const DRIVE: &str = "disk";
    pub const DRIVES: &str = "Disks";
    pub const AGAIN: &str = "⌘R";
    pub const SETTINGS: &str = "⌘,";
    pub const SAVE: &str = "⌘S";
    pub const LINE_END: &str = "\n";
}

pub use own::*;

/// The text for this system, where the two differ by more than a word.
macro_rules! here {
    ($windows:expr, $mac:expr) => {
        if cfg!(target_os = "macos") { $mac } else { $windows }
    };
}
pub(crate) use here;
