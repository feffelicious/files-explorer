//! Reads file metadata for a whole NTFS volume, in two ways:
//!
//! * [`mft`]: reads the Master File Table's raw bytes and parses them here.
//! * [`layout`]: asks Windows for the same information (`FSCTL_QUERY_FILE_LAYOUT`).
//!
//! Volumes are only ever opened for reading.

pub mod layout;
pub mod mft;
pub mod source;
#[cfg(windows)]
pub mod win;

pub use source::{AlignedBuf, Reader, Source};
