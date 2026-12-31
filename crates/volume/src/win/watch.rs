//! Hears what changes in a folder, through `ReadDirectoryChangesW`.

use super::removal::Removal;
use super::{DriveKind, check, drive_kind, open_with, volume_root, wide};
use crate::AlignedBuf;
use crate::journal::Problem;
use crate::watch::Shared;
use crate::watch::notes::{self, Hearing};
use fx_ntfs::{Heard, push_name};
use std::fs::File;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem as fs;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};

/// Windows keeps what happens between two calls in as much memory.
const BUFFER: usize = 1 << 20;
/// Some file systems take only this.
const SMALL: usize = 64 << 10;
/// If so much changes that some of it is lost, everything is read again once that is over for so long.
const CALM: Duration = Duration::from_secs(2);
/// How long Windows may have to wait until nothing here uses a drive any more.
const RELEASE_MS: u32 = 5000;
/// How often to look if the root of a drive has another date. ReFS does not tell
/// when a folder is deleted, only that the one it was in has changed, and nothing
/// is told about the root itself.
const ROOT: Duration = Duration::from_secs(5);

const EVERYTHING: u32 = fs::FILE_NOTIFY_CHANGE_FILE_NAME
    | fs::FILE_NOTIFY_CHANGE_DIR_NAME
    | fs::FILE_NOTIFY_CHANGE_ATTRIBUTES
    | fs::FILE_NOTIFY_CHANGE_SIZE
    | fs::FILE_NOTIFY_CHANGE_LAST_WRITE;

/// Something to wait for. Once it is set, it stays so.
struct Event(OwnedHandle);

impl Event {
    fn new() -> io::Result<Self> {
        // SAFETY: neither attributes nor a name are given.
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new, and nobody else has it.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle as _) }))
    }

    fn handle(&self) -> HANDLE {
        self.0.as_raw_handle() as _
    }

    fn set(&self) {
        // SAFETY: the handle is open.
        unsafe { SetEvent(self.handle()) };
    }
}

/// Which of the events is set first, if any is in time.
fn wait_for(events: &[&Event], ms: u32) -> io::Result<Option<usize>> {
    let handles: Vec<HANDLE> = events.iter().map(|e| e.handle()).collect();
    // SAFETY: all handles are open, and there are as many as given.
    let which = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms) };
    if which == WAIT_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(which.wrapping_sub(WAIT_OBJECT_0) as usize).filter(|&i| i < events.len()))
}

/// A folder about which Windows tells, with everything in it.
struct Listening {
    folder: File,
    buffer: AlignedBuf,
    /// In a place of its own, as Windows writes to it.
    overlapped: Box<OVERLAPPED>,
    ready: Event,
    under_way: bool,
}

// SAFETY: the pointers in `overlapped` belong to this alone.
unsafe impl Send for Listening {}

impl Listening {
    fn start(folder: File) -> io::Result<Self> {
        let mut new = Self {
            folder,
            buffer: AlignedBuf::new(BUFFER),
            overlapped: Box::default(),
            ready: Event::new()?,
            under_way: false,
        };
        if new.begin().is_err() {
            new.buffer = AlignedBuf::new(SMALL);
            new.begin()?;
        }
        Ok(new)
    }

    fn begin(&mut self) -> io::Result<()> {
        *self.overlapped = OVERLAPPED { hEvent: self.ready.handle(), ..Default::default() };
        let buffer = self.buffer.as_mut();
        // SAFETY: the handle is open for this. The buffer and `overlapped` stay where they are and
        // are left alone until this is finished, for which `end` and `drop` wait.
        let ok = unsafe {
            fs::ReadDirectoryChangesW(
                self.folder.as_raw_handle() as _,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                1,
                EVERYTHING,
                std::ptr::null_mut(),
                &mut *self.overlapped,
                None,
            )
        };
        check(ok)?;
        self.under_way = true;
        Ok(())
    }

    /// Waits for what was begun. Nothing means that there was too much to tell.
    fn end(&mut self) -> io::Result<Option<&[u8]>> {
        const ERROR_NOTIFY_ENUM_DIR: i32 = 1022;
        let mut len = 0;
        // SAFETY: the handle is open, and `overlapped` is the one that was used for it.
        let ok =
            unsafe { GetOverlappedResult(self.folder.as_raw_handle() as _, &*self.overlapped, &mut len, 1) };
        self.under_way = false;
        match check(ok) {
            Ok(()) if len == 0 => Ok(None),
            Ok(()) => Ok(Some(&self.buffer.as_mut()[..len as usize])),
            Err(e) if e.raw_os_error() == Some(ERROR_NOTIFY_ENUM_DIR) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        if self.under_way {
            // SAFETY: the handle is open, and `overlapped` is the one that was used for it.
            unsafe { CancelIoEx(self.folder.as_raw_handle() as _, &*self.overlapped) };
            let _ = self.end();
        }
    }
}

/// The date of a drive's root, and when it was looked at.
struct Root {
    date: Option<u64>,
    looked: Instant,
}

impl Root {
    fn new(folder: &File) -> Self {
        Self { date: Self::date(folder), looked: Instant::now() }
    }

    fn date(folder: &File) -> Option<u64> {
        folder.metadata().ok().map(|m| m.last_write_time())
    }

    /// Only looks now and then.
    fn has_changed(&mut self, folder: &File) -> bool {
        if self.looked.elapsed() < ROOT {
            return false;
        }
        self.looked = Instant::now();
        let before = std::mem::replace(&mut self.date, Self::date(folder));
        before != self.date
    }
}

/// Listens until it is dropped.
pub struct Ear {
    stop: Arc<Event>,
}

impl Ear {
    pub fn open(folder: &Path, shared: Arc<Shared>) -> io::Result<Self> {
        if matches!(drive_kind(folder), DriveKind::Network) {
            // Servers do not tell everything, and nobody says so.
            return Err(io::ErrorKind::Unsupported.into());
        }
        let folder = std::fs::canonicalize(folder)?;
        // On the volume's root this is in nobody's way. The folders above another
        // one could not be renamed.
        let flags = fs::FILE_FLAG_BACKUP_SEMANTICS | fs::FILE_FLAG_OVERLAPPED;
        let root = volume_root(&folder)?;
        let root = String::from_utf16_lossy(root.split(|&c| c == 0).next().unwrap_or_default());
        let (from, file) = match open_with(Path::new(&root), flags) {
            Ok(file) if folder.starts_with(&root) => (PathBuf::from(root), file),
            _ => (folder.clone(), open_with(&folder, flags)?),
        };
        // What to set when the drive is to be taken out, and what is set once nothing here uses it.
        let [wanted, released] = [Arc::new(Event::new()?), Arc::new(Event::new()?)];
        let (tell, wait) = (wanted.clone(), released.clone());
        let removal = Removal::of(&file, move || {
            tell.set();
            let _ = wait_for(&[&wait], RELEASE_MS);
        });
        let mut listening = Listening::start(file)?;
        let mut root = (from == folder).then(|| Root::new(&listening.folder));
        let mut hearing = Hearing::new(&crate::watch::below(&from, &folder).unwrap_or_default());
        let stop = Arc::new(Event::new()?);
        let stopped = stop.clone();
        std::thread::spawn(move || {
            let end =
                listen(&mut listening, &mut hearing, &shared, [&stopped, &wanted], &from, root.as_mut());
            drop(listening);
            released.set();
            drop(removal);
            if let Err(why) = end {
                shared.end(why);
            }
        });
        Ok(Self { stop })
    }

    /// For tests that tell by themselves.
    #[cfg(test)]
    pub fn deaf() -> Self {
        Self { stop: Arc::new(Event::new().unwrap()) }
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.stop.set();
    }
}

fn listen(
    listening: &mut Listening,
    hearing: &mut Hearing,
    shared: &Shared,
    [stop, wanted]: [&Event; 2],
    from: &Path,
    mut root: Option<&mut Root>,
) -> io::Result<()> {
    let mut lost = None::<Instant>;
    loop {
        let ms = match (&lost, &root) {
            (Some(_), _) => CALM.as_millis() as u32,
            (None, Some(_)) => ROOT.as_millis() as u32,
            (None, None) => INFINITE,
        };
        let which = wait_for(&[stop, wanted, &listening.ready], ms)?;
        if root.as_mut().is_some_and(|root| root.has_changed(&listening.folder)) {
            shared.hear([Heard::Changed(Vec::new())]);
        }
        match which {
            Some(0) => return Ok(()),
            Some(1) => return Err(Problem::Removed.into()),
            Some(_) => {}
            None if lost.is_some() => return Err(Problem::TooOld.into()),
            None => continue,
        }
        if let Some(notes) = listening.end()? {
            let mut heard = Vec::new();
            let whole = notes::parse(notes, |what, name| {
                let mut path = Vec::with_capacity(name.len());
                push_name(&mut path, name);
                path.iter_mut().filter(|b| **b == b'\\').for_each(|b| *b = b'/');
                heard.extend(hearing.note(what, path, |short| long_name(from, short)));
            });
            shared.hear(heard);
            whole.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unexpected news"))?;
        } else {
            lost = Some(Instant::now());
        }
        if lost.is_some_and(|t| t.elapsed() > CALM) {
            return Err(Problem::TooOld.into());
        }
        listening.begin()?;
    }
}

/// The real name of a folder with a short one, such as `PROGRA~1`.
fn long_name(from: &Path, path: &[u8]) -> Option<Vec<u8>> {
    let mut whole = from.as_os_str().to_owned();
    if !whole.as_encoded_bytes().ends_with(b"\\") {
        whole.push("\\");
    }
    whole.push(String::from_utf8_lossy(path).replace('/', "\\"));
    let short = wide(&whole);
    let mut long = vec![0u16; short.len() + 260];
    // SAFETY: `short` ends in a zero, and `long` is valid for the length given.
    let len = unsafe { fs::GetLongPathNameW(short.as_ptr(), long.as_mut_ptr(), long.len() as u32) } as usize;
    let name = long.get(..len).filter(|n| !n.is_empty())?.rsplit(|&c| c == u16::from(b'\\')).next()?;
    let mut out = Vec::new();
    push_name(&mut out, &name.iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<_>>());
    Some(out)
}
