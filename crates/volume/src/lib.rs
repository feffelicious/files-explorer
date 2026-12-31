//! Reads file metadata, in three ways:
//!
//! * [`mft`]: reads the Master File Table's raw bytes and parses them here.
//! * [`layout`]: asks Windows for the same information (`FSCTL_QUERY_FILE_LAYOUT`).
//! * [`walk`]: lists every folder. Works without administrator rights, and for everything but NTFS.
//!
//! After either of the first two, [`journal`] tells what has changed since, and
//! [`watch`] after the last.
//!
//! Volumes are only ever opened for reading.

pub mod drives;
pub mod journal;
pub mod layout;
#[cfg(target_os = "macos")]
pub mod mac;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "mac/bulk.rs"]
mod mac_bulk;
pub mod mft;
pub mod source;
pub mod walk;
pub mod watch;
#[cfg(windows)]
pub mod win;

use fx_ntfs::Batch;
use std::io;
use std::ops::ControlFlow;
use std::sync::Mutex;
use std::time::SystemTime;

/// A piece of a scan's result.
#[derive(Debug, Clone, Default)]
pub struct Piece {
    /// Its place among the others. They arrive in any order.
    pub order: u32,
    /// How many there will be, or 0 if that is not known.
    pub of: u32,
    pub batch: Batch,
}

/// Takes the pieces, on several threads at once. Breaking stops the scan, which
/// then ends with [`io::ErrorKind::Interrupted`].
pub type Sink<'a> = &'a (dyn Fn(Piece) -> ControlFlow<()> + Sync);

/// Puts the pieces in order.
pub fn in_order(mut pieces: Vec<Piece>) -> Vec<Batch> {
    pieces.sort_unstable_by_key(|p| p.order);
    pieces.into_iter().map(|p| p.batch).collect()
}

/// The time as a Windows FILETIME: 100 ns steps since 1601.
pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    (since.as_nanos() / 100) as u64 + 116_444_736_000_000_000
}

/// A FILETIME as clocks here show it, with summer time as it was on that day.
pub fn to_local(time: u64) -> u64 {
    #[cfg(windows)]
    return win::shift(time, true);
    #[cfg(target_os = "macos")]
    return mac::shift(time, true);
    #[cfg(not(any(windows, target_os = "macos")))]
    time
}

/// What a clock here shows as a FILETIME.
pub fn from_local(time: u64) -> u64 {
    #[cfg(windows)]
    return win::shift(time, false);
    #[cfg(target_os = "macos")]
    return mac::shift(time, false);
    #[cfg(not(any(windows, target_os = "macos")))]
    time
}

/// Runs a scan and keeps everything it finds.
fn collect(scan: impl FnOnce(Sink<'_>) -> io::Result<mft::Scan>) -> io::Result<mft::Scan> {
    let pieces = Mutex::new(Vec::new());
    let mut done = scan(&|piece| {
        pieces.lock().unwrap().push(piece);
        ControlFlow::Continue(())
    })?;
    done.batches = in_order(pieces.into_inner().unwrap());
    Ok(done)
}

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "the scan was stopped")
}

pub use source::{AlignedBuf, Reader, Source};
