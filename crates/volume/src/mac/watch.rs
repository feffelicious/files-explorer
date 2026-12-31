//! Hears what changes in a folder, through FSEvents.

use super::{DATA, joined, mounted};
use crate::journal::Problem;
use crate::watch::{Shared, below};
use fx_ntfs::Heard;
use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;

/// Seconds that macOS gathers changes for before it tells of them.
const LATENCY: f64 = 0.1;

// From `FSEvents.h`. How to listen:
const NO_DEFER: u32 = 0x2;
const WATCH_ROOT: u32 = 0x4;
const FILE_EVENTS: u32 = 0x10;
// And what has happened:
const MUST_SCAN: u32 = 0x1;
const HISTORY_DONE: u32 = 0x10;
const ROOT_CHANGED: u32 = 0x20;
const MOUNT: u32 = 0x40;
const UNMOUNT: u32 = 0x80;
const CREATED: u32 = 0x100;
const RENAMED: u32 = 0x800;
const IS_FOLDER: u32 = 0x2_0000;

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    describe: *const c_void,
}

type Callback =
    extern "C" fn(*const c_void, *mut c_void, usize, *const *const c_char, *const u32, *const u64);

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventsGetCurrentEventId() -> u64;
    fn FSEventStreamCreate(
        allocator: *const c_void,
        callback: Callback,
        context: *const Context,
        paths: *const c_void,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> *mut c_void;
    fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut c_void);
    fn FSEventStreamStart(stream: *mut c_void) -> u8;
    fn FSEventStreamStop(stream: *mut c_void);
    fn FSEventStreamInvalidate(stream: *mut c_void);
    fn FSEventStreamRelease(stream: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFStringCreateWithFileSystemRepresentation(
        allocator: *const c_void,
        path: *const c_char,
    ) -> *const c_void;
    fn CFArrayCreate(
        allocator: *const c_void,
        values: *const *const c_void,
        count: isize,
        callbacks: *const c_void,
    ) -> *const c_void;
    fn CFRelease(what: *const c_void);
}

// In the library that every program has.
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> *mut c_void;
    fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    fn dispatch_release(queue: *mut c_void);
}

/// Makes sense of what macOS says.
struct Hearing {
    root: PathBuf,
    /// Folders in the second volume of the startup disk that are shown in the first.
    joined: HashSet<PathBuf>,
    /// Other volumes. What happens on them is not about this one.
    others: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
enum Told {
    Nothing,
    Heard(Heard),
    /// A folder has another name or place. What happened in it before has the
    /// old path, and macOS may tell of it later. So all of it has to be looked at.
    Moved(Vec<u8>),
    /// Too much happened to tell of each thing. Somewhere in this folder.
    Lost(Vec<u8>),
}

impl Hearing {
    /// Where users find something that macOS may name by its place in the second volume.
    fn shown(&self, path: &Path) -> PathBuf {
        let is_joined = path.starts_with(DATA) && path.ancestors().any(|p| self.joined.contains(p));
        match path.strip_prefix(DATA) {
            Ok(rest) if is_joined => Path::new("/").join(rest),
            _ => path.to_owned(),
        }
    }

    fn note(&self, path: &Path, flags: u32) -> Told {
        if flags & HISTORY_DONE != 0 {
            return Told::Nothing;
        }
        let path = self.shown(path);
        if flags & (ROOT_CHANGED | UNMOUNT) != 0 && self.root.starts_with(&path) {
            // Whether it is still there shows when someone looks.
            return Told::Heard(Heard::Changed(Vec::new()));
        }
        if self.others.iter().any(|other| path.starts_with(other)) {
            return Told::Nothing;
        }
        if flags & MUST_SCAN != 0 {
            // This can be about a folder that the root is in.
            let inside = below(&self.root, &path);
            return match inside.or_else(|| self.root.starts_with(&path).then(Vec::new)) {
                Some(inside) => Told::Lost(inside),
                None => Told::Nothing,
            };
        }
        let Some(inside) = below(&self.root, &path) else { return Told::Nothing };
        if flags & RENAMED != 0 && flags & IS_FOLDER != 0 && !inside.is_empty() {
            return Told::Moved(inside);
        }
        if flags & (CREATED | RENAMED | MOUNT) != 0 && !inside.is_empty() {
            // Or it is gone, if it was renamed. Both show when someone looks.
            return Told::Heard(Heard::Arrived(inside));
        }
        Told::Heard(Heard::Changed(inside))
    }
}

struct Listening {
    hearing: Hearing,
    shared: Arc<Shared>,
}

extern "C" fn hear(
    _: *const c_void,
    info: *mut c_void,
    count: usize,
    paths: *const *const c_char,
    flags: *const u32,
    _: *const u64,
) {
    // SAFETY: `Ear` keeps this until nothing more is heard. macOS gives so many paths and flags.
    let (listening, paths, flags) = unsafe {
        let listening = &*info.cast::<Listening>();
        (listening, std::slice::from_raw_parts(paths, count), std::slice::from_raw_parts(flags, count))
    };
    let mut heard = Vec::new();
    for (&path, &flags) in paths.iter().zip(flags) {
        // SAFETY: a text with a zero at its end.
        let path = Path::new(OsStr::from_bytes(unsafe { CStr::from_ptr(path) }.to_bytes()));
        match listening.hearing.note(path, flags) {
            Told::Nothing => {}
            Told::Heard(what) => heard.push(what),
            Told::Moved(folder) => {
                // This also has the folder looked at that it is in.
                listening.shared.hear([Heard::Arrived(folder.clone())]);
                listening.shared.hear_all(folder);
            }
            // To read all of it again is faster with many threads.
            Told::Lost(folder) if folder.is_empty() => listening.shared.end(Problem::TooOld.into()),
            Told::Lost(folder) => listening.shared.hear_all(folder),
        }
    }
    if !heard.is_empty() {
        listening.shared.hear(heard);
    }
}

extern "C" fn nothing(_: *mut c_void) {}

/// Listens until it is dropped.
pub(crate) struct Ear {
    stream: *mut c_void,
    queue: *mut c_void,
    /// macOS has a pointer to it.
    _listening: Box<Listening>,
}

// SAFETY: the functions for both can be used on any thread, and only `drop` does.
unsafe impl Send for Ear {}
// SAFETY: nothing can be done with a shared one.
unsafe impl Sync for Ear {}

impl Ear {
    pub fn open(folder: &Path, shared: Arc<Shared>) -> io::Result<Self> {
        let root = std::fs::canonicalize(folder)?;
        let all = mounted();
        let on = all.iter().filter(|v| root.starts_with(&v.at)).max_by_key(|v| v.at.as_os_str().len());
        if on.is_some_and(|v| v.flags & libc::MNT_LOCAL as u32 == 0) {
            // Nobody tells what others do on a server.
            return Err(io::ErrorKind::Unsupported.into());
        }
        let others =
            all.into_iter().map(|v| v.at).filter(|at| at != Path::new(DATA) && !root.starts_with(at));
        let hearing = Hearing { others: others.collect(), joined: joined(), root };
        let path = CString::new(hearing.root.as_os_str().as_bytes())?;
        let listening = Box::new(Listening { hearing, shared });
        let info = (&raw const *listening).cast_mut().cast();
        let context = Context { version: 0, info, retain: null(), release: null(), describe: null() };
        let failed = || io::Error::other("macOS does not tell what changes");
        // SAFETY: everything is as documented, and what is made here is given back here or in `drop`.
        unsafe {
            let path = CFStringCreateWithFileSystemRepresentation(null(), path.as_ptr());
            if path.is_null() {
                return Err(failed());
            }
            let paths = CFArrayCreate(null(), &path, 1, &raw const kCFTypeArrayCallBacks);
            // From now on, and not from when macOS gets to it.
            let since = FSEventsGetCurrentEventId();
            let flags = NO_DEFER | WATCH_ROOT | FILE_EVENTS;
            let stream = FSEventStreamCreate(null(), hear, &context, paths, since, LATENCY, flags);
            CFRelease(paths);
            CFRelease(path);
            if stream.is_null() {
                return Err(failed());
            }
            let queue = dispatch_queue_create(c"files-explorer.changes".as_ptr(), null());
            FSEventStreamSetDispatchQueue(stream, queue);
            let ear = Self { stream, queue, _listening: listening };
            if FSEventStreamStart(stream) == 0 {
                return Err(failed());
            }
            Ok(ear)
        }
    }

    /// For tests that tell by themselves.
    #[cfg(test)]
    pub fn deaf() -> Self {
        let hearing = Hearing { root: PathBuf::new(), joined: HashSet::new(), others: Vec::new() };
        let _listening = Box::new(Listening { hearing, shared: Arc::default() });
        Self { stream: null_mut(), queue: null_mut(), _listening }
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        if self.stream.is_null() {
            return;
        }
        // SAFETY: both are from `open`. Once the queue has done something else, it is done with what
        // it was told before, and there is nothing more to come.
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
            dispatch_sync_f(self.queue, null_mut(), nothing);
            FSEventStreamRelease(self.stream);
            dispatch_release(self.queue);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_those_that_users_see() {
        let hearing = |root: &str| Hearing {
            root: root.into(),
            joined: [Path::new(DATA).join("Users")].into(),
            others: ["/dev", "/Volumes/Stick"].map(PathBuf::from).into(),
        };
        let whole = hearing("/");
        let note = |path: &str, flags| whole.note(Path::new(path), flags);
        let changed = |path: &str| Told::Heard(Heard::Changed(path.into()));
        assert_eq!(note("/Users/anna/a", 0x1000), changed("Users/anna/a"));
        assert_eq!(note("/System/Volumes/Data/Users/anna/a", 0x1000), changed("Users/anna/a"));
        assert_eq!(note("/System/Volumes/Data/.x/a", 0x1000), changed("System/Volumes/Data/.x/a"));
        assert_eq!(note("/Volumes/Stick/a", 0x1000), Told::Nothing);
        assert_eq!(note("/", HISTORY_DONE), Told::Nothing);
        assert_eq!(note("/a", CREATED), Told::Heard(Heard::Arrived("a".into())));
        assert_eq!(note("/a", RENAMED), Told::Heard(Heard::Arrived("a".into())));
        assert_eq!(note("/a", RENAMED | IS_FOLDER), Told::Moved("a".into()));
        assert_eq!(note("/Users", MUST_SCAN), Told::Lost("Users".into()));

        let folder = hearing("/Users/anna");
        let note = |path: &str, flags| folder.note(Path::new(path), flags);
        assert_eq!(note("/Users/anna/a/b", 0x1000), changed("a/b"));
        assert_eq!(note("/Users/bo/a", 0x1000), Told::Nothing);
        assert_eq!(note("/Users/anna", ROOT_CHANGED), changed(""));
        assert_eq!(note("/", MUST_SCAN), Told::Lost(Vec::new()));
        assert_eq!(note("/Users/bo", MUST_SCAN), Told::Nothing);
    }
}
