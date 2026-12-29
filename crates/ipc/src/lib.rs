//! The app runs without administrator rights. To read a drive's MFT it starts
//! a second copy of itself with them, the helper, and talks to it over two pipes.
//!
//! The helper does as little as possible. It takes only the commands in
//! [`Command`], opens drives for reading only, and passes on names, sizes, dates
//! and attributes. Raw records never leave it, because they can hold the
//! contents of small files.
#![deny(unsafe_code)]

mod client;
mod helper;
mod message;
#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

pub use client::{Following, Session};
pub use helper::{Drives, News, scan_volume, serve};
pub use message::{Command, Done};
#[cfg(windows)]
pub use win::{helper_main, start_helper, was_declined};

/// The first argument of a process that is to be a helper.
pub const HELPER: &str = "--helper";
