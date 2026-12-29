//! Reads file metadata, in three ways:
//!
//! * [`mft`]: reads the Master File Table's raw bytes and parses them here.
//! * [`layout`]: asks Windows for the same information (`FSCTL_QUERY_FILE_LAYOUT`).
//! * [`walk`]: lists every folder. Works without administrator rights, and for everything but NTFS.
//!
//! Volumes are only ever opened for reading.

pub mod layout;
pub mod mft;
pub mod source;
pub mod walk;
#[cfg(windows)]
pub mod win;

pub use source::{AlignedBuf, Reader, Source};
