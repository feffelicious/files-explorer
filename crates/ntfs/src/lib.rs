//! Parses NTFS on-disk structures.
//!
//! Everything here runs on untrusted bytes, possibly inside an elevated
//! process. Reads are bounds-checked and arithmetic is checked or saturating:
//! damaged input may produce wrong numbers, but never a panic.
#![forbid(unsafe_code)]

mod batch;
mod boot;
mod bytes;
mod record;
mod runs;

pub use batch::{Batch, FileEntry, Link, Part, Stats, push_name};
pub use boot::{BootError, Geometry};
pub use bytes::{u16_at, u32_at, u64_at};
pub use record::{
    AttrBody, Attribute, Attributes, FixupError, STRIDE, apply_fixups, parse_record, reference,
};
pub use runs::{Run, Runs};

pub const ATTR_STANDARD_INFORMATION: u32 = 0x10;
pub const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
pub const ATTR_FILE_NAME: u32 = 0x30;
pub const ATTR_DATA: u32 = 0x80;
pub const ATTR_BITMAP: u32 = 0xB0;

pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// Record number of the root directory.
pub const ROOT_RECORD: u32 = 5;
/// Record number of `$Bitmap`, the volume's cluster allocation map.
pub const VOLUME_BITMAP_RECORD: u32 = 6;
