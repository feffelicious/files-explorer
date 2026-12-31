//! Hears what changes in a folder, through `ReadDirectoryChangesW`.

use super::{DriveKind, check, drive_kind, open_with, volume_root, wide};
use crate::AlignedBuf;
use crate::journal::Problem;
use crate::watch::Shared;
use crate::watch::notes::{self, Hearing};
use fx_ntfs::push_name;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation as devices;
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem as fs;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

/// Windows keeps what happens between two calls in as much memory.
const BUFFER: usize = 1 << 20;
/// Some file systems take only this.
const SMALL: usize = 64 << 10;
/// If so much changes that some of it is lost, everything is read again once that is over for so long.
const CALM: Duration = Duration::from_secs(2);
/// How long Windows may have to wait until nothing here uses a drive any more.
const RELEASE_MS: u32 = 5000;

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
fn wait_for(events: &[&Event], ms: u32) -> Option<usize> {
    let handles: Vec<HANDLE> = events.iter().map(|e| e.handle()).collect();
    // SAFETY: all handles are open, and there are as many as given.
    let which = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms) };
    Some(which.wrapping_sub(WAIT_OBJECT_0) as usize).filter(|&i| i < events.len())
}

/// Tells when a drive is about to be taken out. As long as anything on it is
/// open, Windows would refuse that.
struct Removal {
    registration: devices::HCMNOTIFICATION,
    context: Box<Context>,
}

struct Context {
    wanted: Event,
    released: Event,
}

// SAFETY: the registration is only a number, and events can be used from any thread.
unsafe impl Send for Removal {}

impl Removal {
    /// For the drive that something open is on.
    fn of(file: &File) -> io::Result<Self> {
        let context = Box::new(Context { wanted: Event::new()?, released: Event::new()? });
        let filter = devices::CM_NOTIFY_FILTER {
            cbSize: size_of::<devices::CM_NOTIFY_FILTER>() as u32,
            FilterType: devices::CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE,
            u: devices::CM_NOTIFY_FILTER_0 {
                DeviceHandle: devices::CM_NOTIFY_FILTER_0_1 { hTarget: file.as_raw_handle() as _ },
            },
            ..Default::default()
        };
        let mut registration = std::ptr::null_mut();
        // SAFETY: the filter is complete, and `context` stays where it is until the registration ends.
        let failed = unsafe {
            let context = std::ptr::from_ref::<Context>(&context).cast();
            devices::CM_Register_Notification(&filter, context, Some(on_removal), &mut registration)
        };
        if failed != 0 {
            return Err(io::Error::other(format!("no word of removal, reason {failed}")));
        }
        Ok(Self { registration, context })
    }
}

impl Drop for Removal {
    /// Everything on the drive has to be closed before.
    fn drop(&mut self) {
        self.context.released.set();
        // SAFETY: it was registered, and this waits until nobody uses `context` any more.
        unsafe { devices::CM_Unregister_Notification(self.registration) };
    }
}

unsafe extern "system" fn on_removal(
    _: devices::HCMNOTIFICATION,
    context: *const core::ffi::c_void,
    action: devices::CM_NOTIFY_ACTION,
    _: *const devices::CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    // SAFETY: this is what was given to Windows, and it is still there.
    let context = unsafe { &*context.cast::<Context>() };
    match action {
        devices::CM_NOTIFY_ACTION_DEVICEQUERYREMOVE => {
            context.wanted.set();
            // SAFETY: the handle is open.
            unsafe { WaitForSingleObject(context.released.handle(), RELEASE_MS) };
        }
        devices::CM_NOTIFY_ACTION_DEVICEREMOVEPENDING | devices::CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE => {
            context.wanted.set();
        }
        _ => {}
    }
    0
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
        let removal = Removal::of(&file).ok();
        let mut listening = Listening::start(file)?;
        let mut hearing = Hearing::new(&crate::watch::below(&from, &folder).unwrap_or_default());
        let stop = Arc::new(Event::new()?);
        let stopped = stop.clone();
        std::thread::spawn(move || {
            let end = listen(&mut listening, &mut hearing, &shared, &stopped, removal.as_ref(), &from);
            drop(listening);
            // Only now, as Windows may be waiting for it.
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
    stop: &Event,
    removal: Option<&Removal>,
    from: &Path,
) -> io::Result<()> {
    let mut lost = None::<Instant>;
    loop {
        let events = [stop, &listening.ready].into_iter().chain(removal.map(|r| &r.context.wanted));
        let ms = if lost.is_some() { CALM.as_millis() as u32 } else { INFINITE };
        match wait_for(&events.collect::<Vec<_>>(), ms) {
            Some(0) => return Ok(()),
            Some(1) => {}
            Some(_) => return Err(io::Error::other("the drive is about to be removed")),
            None if lost.is_some() => return Err(Problem::TooOld.into()),
            None => return Err(io::Error::last_os_error()),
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
