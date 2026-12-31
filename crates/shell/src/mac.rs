//! The same with the functions of macOS.

use crate::{Bin, Contrast, Item, Refusal, Wide};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPerformService, NSWorkspace};
use objc2_foundation::{NSArray, NSError, NSFileManager, NSLocale, NSString, NSURL};
use std::ffi::CString;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Mutex;

const FULL_DISK_ACCESS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

/// Names on a Mac are always valid text, so a path that is not leads nowhere.
fn path_of(path: &[u16]) -> io::Result<String> {
    String::from_utf16(path).map_err(|_| io::Error::other("macOS cannot handle its name."))
}

fn url(path: &str, is_dir: bool) -> io::Result<Retained<NSURL>> {
    let path = CString::new(path)?;
    let start = NonNull::new(path.as_ptr().cast_mut()).expect("not null");
    // Made from the bytes, as other ways change how letters like å are written.
    // SAFETY: the text ends with a zero, and is copied.
    Ok(unsafe { NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(start, is_dir, None) })
}

/// Of something that has to be there. A link counts as itself.
fn existing(path: &[u16]) -> io::Result<Retained<NSURL>> {
    let path = path_of(path)?;
    let about = std::fs::symlink_metadata(&path)?;
    url(&path, about.is_dir())
}

fn done(good: bool) -> io::Result<()> {
    if good { Ok(()) } else { Err(io::Error::other("macOS does not say why.")) }
}

pub fn is_elevated() -> bool {
    false
}

pub fn contrast() -> Option<Contrast> {
    None
}

/// What stands between the columns of a table in a text file. Where the comma is
/// for decimals, as in Sweden, Numbers and Excel expect a semicolon.
pub fn list_separator() -> char {
    let decimal = autoreleasepool(|_| NSLocale::currentLocale().decimalSeparator().to_string());
    if decimal == "," { ';' } else { ',' }
}

pub fn open(path: &[u16]) -> io::Result<()> {
    autoreleasepool(|_| {
        if NSWorkspace::sharedWorkspace().openURL(&*existing(path)?) {
            return Ok(());
        }
        Err(io::Error::other("There may be no program for it."))
    })
}

/// Opens an address with the program for it.
pub fn browse(address: &str) -> io::Result<()> {
    autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str(address));
        done(url.is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url)))
    })
}

/// Selects them in Finder.
pub fn reveal(paths: &[Wide]) -> io::Result<()> {
    autoreleasepool(|_| {
        let urls = paths.iter().map(|p| existing(p)).collect::<io::Result<Vec<_>>>()?;
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&urls));
        Ok(())
    })
}

/// Lets Finder show its window about something. This is a service that Finder
/// offers to all programs, so it needs no permission to control Finder.
pub fn properties(path: &[u16]) -> io::Result<()> {
    autoreleasepool(|_| {
        let url = existing(path)?;
        let board = NSPasteboard::pasteboardWithUniqueName();
        board.clearContents();
        let all = NSArray::from_retained_slice(&[ProtocolObject::from_retained(url)]);
        done(
            board.writeObjects(&all)
                && NSPerformService(&NSString::from_str("Finder/Show Info"), Some(&board)),
        )
    })
}

pub fn open_recycle_bin() -> io::Result<()> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let bin = home.ok_or(io::ErrorKind::NotFound)?.join(".Trash");
    // The app may not be allowed to look inside, but Finder is.
    let url = url(&bin.to_string_lossy(), true)?;
    autoreleasepool(|_| done(NSWorkspace::sharedWorkspace().openURL(&url)))
}

/// Where the user can let the app read folders that macOS protects.
pub fn open_storage_settings() -> io::Result<()> {
    browse(FULL_DISK_ACCESS)
}

/// macOS has no limit for what goes there.
pub fn bin_for(_: &[u16]) -> Option<Bin> {
    Some(Bin { capacity: u64::MAX, holds: 0 })
}

/// What was moved to the Trash since the app has started: where it was, and the
/// numbers of its volume and of itself.
static MOVED: Mutex<Vec<(Wide, u64, u64)>> = Mutex::new(Vec::new());

/// Whether something that was moved to the Trash from here does not exist any
/// more. Asks for its number, as the app may not be allowed to look into the Trash.
pub fn has_left_trash(path: &[u16]) -> bool {
    let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_, volume, number)) = moved.iter().rev().find(|(from, ..)| from == path) else { return false };
    let now = std::fs::symlink_metadata(format!("/.vol/{volume}/{number}"));
    now.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Moves things to the Trash. If macOS cannot do that, they stay where they are:
/// the function used here never deletes anything.
pub fn recycle(items: &[Item]) -> Vec<Result<(), Refusal>> {
    items.iter().map(|item| autoreleasepool(|_| trash(item))).collect()
}

fn trash(item: &Item) -> Result<(), Refusal> {
    let path = path_of(&item.path).map_err(|_| Refusal::BadName)?;
    let about = std::fs::symlink_metadata(&path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Refusal::NotThere,
        io::ErrorKind::PermissionDenied => Refusal::NeedsRights,
        _ => Refusal::Other(format!("{e}.")),
    })?;
    if about.is_dir() != item.is_dir {
        return Err(Refusal::Different);
    }
    let url = url(&path, item.is_dir).map_err(|_| Refusal::BadName)?;
    let result = NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None);
    result.map_err(|e| why(&e))?;
    MOVED.lock().unwrap_or_else(|e| e.into_inner()).push((item.path.clone(), about.dev(), about.ino()));
    Ok(())
}

fn why(error: &NSError) -> Refusal {
    // Those of Cocoa, from `FoundationErrors.h`.
    match error.code() {
        4 | 260 => Refusal::NotThere,
        257 | 513 => Refusal::NeedsRights,
        642 => Refusal::Other("The disk can only be read.".into()),
        3328 => Refusal::NoBin,
        _ => Refusal::Other(error.localizedDescription().to_string()),
    }
}

/// For what is said in another way on Windows.
pub fn in_words(refusal: &Refusal) -> Option<&'static str> {
    match refusal {
        Refusal::NoBin => Some("The disk has no Trash."),
        Refusal::NeedsRights => {
            Some("macOS does not allow it. It may belong to somebody else, or need Full Disk Access.")
        }
        Refusal::BadName => Some("macOS cannot handle its name."),
        _ => None,
    }
}
