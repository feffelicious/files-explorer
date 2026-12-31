use crate::{Bin, Contrast, Item, Refusal, Wide, is_plain, split};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{CloseHandle, E_ABORT, E_ACCESSDENIED, E_FAIL, HANDLE, MAX_PATH};
use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SLIST};
use windows::Win32::Graphics::Gdi::{
    COLOR_HIGHLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, GetDiskFreeSpaceExW,
    GetDriveTypeW, GetFileInformationByHandle, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, SetEvent,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_CANCELLED,
    COPYENGINE_E_PATH_NOT_FOUND_SRC, COPYENGINE_E_PATH_TOO_DEEP_DEST, COPYENGINE_E_PATH_TOO_DEEP_SRC,
    COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_FORCE_NUKE, COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
    COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_REQUIRES_ELEVATION, COPYENGINE_E_SHARING_VIOLATION_DEST,
    COPYENGINE_E_SHARING_VIOLATION_SRC, COPYENGINE_E_USER_CANCELLED, FOF_ALLOWUNDO,
    FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FileOperation,
    IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, ILFindLastID, ILFree,
    IShellItem, SEE_MASK_INVOKEIDLIST, SHCreateItemFromParsingName, SHELLEXECUTEINFOW,
    SHOpenFolderAndSelectItems, SHParseDisplayName, SHQUERYRBINFO, SHQueryRecycleBinW,
    SIGDN_DESKTOPABSOLUTEPARSING, ShellExecuteExW, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, DispatchMessageW, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SPI_GETHIGHCONTRAST, SW_SHOWNORMAL,
    SystemParametersInfoW, TranslateMessage,
};
use windows::core::{HRESULT, PCWSTR, Ref, implement, w};

/// COM for as long as this exists, on this thread.
struct Com;

impl Com {
    fn new() -> Self {
        // SAFETY: undone when dropped, on the same thread, as this is not sent to another.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: goes with the call in `new`.
        unsafe { CoUninitialize() };
    }
}

fn ended(path: &[u16]) -> Vec<u16> {
    path.iter().copied().chain([0]).collect()
}

fn to_path(path: &[u16]) -> PathBuf {
    OsString::from_wide(path).into()
}

/// Whether this program has administrator rights.
pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut written = 0;
    // SAFETY: the buffer is as large as said, and the token is closed once.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        let buffer = Some((&raw mut elevation).cast());
        let known = GetTokenInformation(token, TokenElevation, buffer, size, &mut written);
        let _ = CloseHandle(token);
        known.is_ok() && elevation.TokenIsElevated != 0
    }
}

// Things that open a window.

type Job = Box<dyn FnOnce() + Send>;

/// A thread for everything that opens windows. Some of them, like the one with
/// properties, need it to stay around and pass on messages.
struct Worker {
    jobs: Mutex<Sender<Job>>,
    /// An event that is set when there is a job.
    wake: isize,
}

fn worker() -> &'static Worker {
    static WORKER: OnceLock<Worker> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (jobs, todo) = channel::<Job>();
        // SAFETY: no name and no security attributes. It is never closed, as the thread never ends.
        let wake = unsafe { CreateEventW(None, false, false, None) }.expect("an event");
        let handle = wake.0 as isize;
        std::thread::spawn(move || {
            let _com = Com::new();
            let wake = HANDLE(handle as _);
            loop {
                todo.try_iter().for_each(|job| job());
                // SAFETY: the event stays open, and the message is a local one.
                unsafe {
                    MsgWaitForMultipleObjectsEx(Some(&[wake]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        });
        Worker { jobs: Mutex::new(jobs), wake: handle }
    })
}

/// Does something on the thread for windows, and waits for it.
fn there<T: Send + 'static>(
    job: impl FnOnce() -> windows::core::Result<T> + Send + 'static,
) -> io::Result<T> {
    let worker = worker();
    let (send, receive) = channel();
    let job = Box::new(move || drop(send.send(job())));
    let sent = worker.jobs.lock().is_ok_and(|jobs| jobs.send(job).is_ok());
    // SAFETY: the event stays open for as long as the program runs.
    let _ = unsafe { SetEvent(HANDLE(worker.wake as _)) };
    let result = receive.recv().ok().filter(|_| sent);
    result.ok_or(io::ErrorKind::BrokenPipe)?.map_err(|e| io::Error::other(e.message()))
}

/// Does what a verb stands for, or what a double click does without one.
fn execute(verb: PCWSTR, file: &[u16], parameters: Option<&[u16]>, mask: u32) -> windows::core::Result<()> {
    let (file, parameters) = (ended(file), parameters.map(ended));
    let folder: Vec<u16> = match file.iter().rposition(|&u| u == u16::from(b'\\')) {
        // The root of a drive needs its slash.
        Some(end) => file[..=end].iter().copied().chain([0]).collect(),
        None => vec![0],
    };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mask,
        lpVerb: verb,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: parameters.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        lpDirectory: PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: all texts end in a zero and outlive the call.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteExW(&mut info)
    }
}

/// Opens a file with its program, as a double click in Explorer does.
pub fn open(path: &[u16]) -> io::Result<()> {
    fs::symlink_metadata(to_path(path))?;
    start(path.to_vec())
}

/// The colours to use if Windows has a contrast theme. Fast enough to ask often.
pub fn contrast() -> Option<Contrast> {
    let size = size_of::<HIGHCONTRASTW>() as u32;
    let mut theme = HIGHCONTRASTW { cbSize: size, ..Default::default() };
    // SAFETY: the structure is as large as it says. The name in it belongs to Windows and is not read.
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, size, Some((&raw mut theme).cast()), Default::default())
    }
    .ok()?;
    let color = |which: SYS_COLOR_INDEX| {
        // SAFETY: only takes a number.
        let [red, green, blue, _] = unsafe { GetSysColor(which) }.to_le_bytes();
        [red, green, blue]
    };
    theme.dwFlags.contains(HCF_HIGHCONTRASTON).then(|| Contrast {
        window: color(COLOR_WINDOW),
        text: color(COLOR_WINDOWTEXT),
        selected: color(COLOR_HIGHLIGHT),
    })
}

/// What stands between the columns of a table in a text file, as set in Windows.
/// In Sweden it is a semicolon, as the comma is for decimals. Excel expects that one.
pub fn list_separator() -> char {
    let mut text = [0u16; 8];
    // SAFETY: only takes numbers and writes to `text`, whose length it knows.
    let len = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SLIST, Some(&mut text)) };
    let text = String::from_utf16_lossy(&text[..usize::try_from(len - 1).unwrap_or(0)]);
    let mut chars = text.trim().chars();
    match (chars.next(), chars.next()) {
        (Some(only), None) if !only.is_alphanumeric() && only != '"' => only,
        _ => ',',
    }
}

/// Shows a page of the internet in the user's browser.
pub fn browse(address: &str) -> io::Result<()> {
    if !address.starts_with("https://") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    start(address.encode_utf16().collect())
}

fn start(path: Vec<u16>) -> io::Result<()> {
    let elevated = is_elevated();
    there(move || {
        if !elevated {
            return execute(PCWSTR::null(), &path, None, 0);
        }
        // Explorer opens it without the administrator rights that this program has.
        let quote = u16::from(b'"');
        let quoted: Vec<u16> = [quote].into_iter().chain(path).chain([quote]).collect();
        execute(PCWSTR::null(), &"explorer.exe".encode_utf16().collect::<Vec<_>>(), Some(&quoted), 0)
    })
}

/// Shows Explorer's window with the properties.
pub fn properties(path: &[u16]) -> io::Result<()> {
    let path = path.to_vec();
    there(move || execute(w!("properties"), &path, None, SEE_MASK_INVOKEIDLIST))
}

pub fn open_recycle_bin() -> io::Result<()> {
    let bin: Vec<u16> = "shell:RecycleBinFolder".encode_utf16().collect();
    there(move || execute(PCWSTR::null(), &bin, None, 0))
}

/// Has Windows show what takes up space, and what of that it can remove.
pub fn open_storage_settings() -> io::Result<()> {
    start("ms-settings:storagesense".encode_utf16().collect())
}

/// Where something is in Explorer's own terms.
struct Place(*mut ITEMIDLIST);

impl Place {
    fn of(path: &[u16]) -> windows::core::Result<Self> {
        let path = ended(path);
        let mut place = std::ptr::null_mut();
        // SAFETY: the path ends in a zero. What comes back is freed once.
        unsafe { SHParseDisplayName(PCWSTR(path.as_ptr()), None, &mut place, 0, None) }?;
        Ok(Self(place))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        // SAFETY: from `SHParseDisplayName`, and nothing else frees it.
        unsafe { ILFree(Some(self.0)) };
    }
}

/// Opens Explorer in the folder that the first one is in, with all of those
/// selected that are in there as well.
pub fn reveal(paths: &[Wide]) -> io::Result<()> {
    let parent =
        |path: &Wide| path.iter().rposition(|&u| u == u16::from(b'\\')).map(|end| path[..=end].to_vec());
    let Some(folder) = paths.first().and_then(parent) else { return Err(io::ErrorKind::InvalidInput.into()) };
    let inside: Vec<Wide> = paths.iter().filter(|p| parent(p).as_ref() == Some(&folder)).cloned().collect();
    there(move || {
        let folder = Place::of(&folder)?;
        let inside: Vec<Place> = inside.iter().filter_map(|path| Place::of(path).ok()).collect();
        // SAFETY: they stay until the end of the call.
        unsafe {
            let last: Vec<*const ITEMIDLIST> =
                inside.iter().map(|p| ILFindLastID(p.0).cast_const()).collect();
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            SHOpenFolderAndSelectItems(folder.0, Some(&last), 0)
        }
    })
}

// The Recycle Bin.

/// What has happened so far. Paths are in lower case.
#[derive(Default)]
struct Seen {
    /// There is no Recycle Bin for this one.
    stopped: Option<String>,
    /// How it went, and whether it is in the Recycle Bin.
    done: HashMap<String, (HRESULT, bool)>,
}

#[implement(IFileOperationProgressSink)]
struct Watch(Rc<RefCell<Seen>>);

fn name_of(item: &IShellItem) -> windows::core::Result<String> {
    // SAFETY: the text is copied before it is freed, once.
    unsafe {
        let name = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)?;
        let text = String::from_utf16_lossy(name.as_wide()).to_lowercase();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(text)
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Watch_Impl {
    fn PreDeleteItem(&self, flags: u32, item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0 {
            return Ok(());
        }
        // It would be deleted for good.
        let name = item.as_ref().and_then(|i| name_of(i).ok());
        self.0.borrow_mut().stopped = Some(name.unwrap_or_default());
        Err(E_ABORT.into())
    }

    fn PostDeleteItem(
        &self,
        _: u32,
        item: Ref<'_, IShellItem>,
        result: HRESULT,
        recycled: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        if let Some(name) = item.as_ref().and_then(|i| name_of(i).ok()) {
            self.0.borrow_mut().done.insert(name, (result, recycled.is_some()));
        }
        Ok(())
    }

    // Nothing but deleting is ever asked for.

    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Err(E_ABORT.into())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Err(E_ABORT.into())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Err(E_ABORT.into())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Err(E_ABORT.into())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

fn refusal(code: HRESULT) -> Refusal {
    const FACILITY_WIN32: u32 = 0x8007_0000;
    let win32 = (code.0 as u32 & 0xFFFF_0000 == FACILITY_WIN32).then_some(code.0 as u32 & 0xFFFF);
    match code {
        COPYENGINE_E_SHARING_VIOLATION_SRC | COPYENGINE_E_SHARING_VIOLATION_DEST => Refusal::InUse,
        COPYENGINE_E_REQUIRES_ELEVATION
        | COPYENGINE_E_ACCESS_DENIED_SRC
        | COPYENGINE_E_ACCESS_DENIED_DEST
        | E_ACCESSDENIED => Refusal::NeedsRights,
        COPYENGINE_E_RECYCLE_SIZE_TOO_BIG => Refusal::TooLarge,
        COPYENGINE_E_RECYCLE_FORCE_NUKE | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND => Refusal::NoBin,
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG
        | COPYENGINE_E_PATH_TOO_DEEP_SRC
        | COPYENGINE_E_PATH_TOO_DEEP_DEST => Refusal::TooLong,
        COPYENGINE_E_PATH_NOT_FOUND_SRC => Refusal::NotThere,
        _ => match win32 {
            // Not found, neither the file nor the path.
            Some(2 | 3) => Refusal::NotThere,
            // In use, all or a part of it.
            Some(32 | 33) => Refusal::InUse,
            // The name is too long.
            Some(206) => Refusal::TooLong,
            _ => {
                let text = code.message();
                let text = text.trim();
                let number = code.0 as u32;
                Refusal::Other(if text.is_empty() {
                    format!("Windows gives only a number as the reason: {number:#010x}.")
                } else {
                    format!("{text} ({number:#010x})")
                })
            }
        },
    }
}

/// Whether it is still what the user has chosen.
fn check(item: &Item) -> Result<(), Refusal> {
    let (root, names) = split(&item.path);
    if root.is_empty() || names.is_empty() || !names.iter().all(|name| is_plain(name)) {
        return Err(Refusal::BadName);
    }
    // Windows would take it, but Explorer could not put it back.
    if item.path.len() >= MAX_PATH as usize {
        return Err(Refusal::TooLong);
    }
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(to_path(&item.path));
    let file = file.map_err(|e| reason(&e))?;
    let mut about = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file is open, and the buffer has the right type.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut about) }
        .map_err(|e| refusal(e.code()))?;
    let is_dir = about.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
    let index = u64::from(about.nFileIndexHigh) << 32 | u64::from(about.nFileIndexLow);
    let same = item.record.is_none_or(|(record, sequence)| {
        index & 0xFFFF_FFFF_FFFF == u64::from(record) && (index >> 48) as u16 == sequence
    });
    if same && is_dir == item.is_dir { Ok(()) } else { Err(Refusal::Different) }
}

/// A number that Windows keeps about the user or the PC.
fn number(place: HKEY, key: &str, name: &str) -> Option<u32> {
    let [key, name] = [key, name].map(|t| ended(&t.encode_utf16().collect::<Vec<_>>()));
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let (key, name) = (PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()));
    // SAFETY: the texts end in a zero, and the buffer is as large as said.
    let result = unsafe {
        let value = Some((&raw mut value).cast());
        RegGetValueW(place, key, name, RRF_RT_REG_DWORD, None, value, Some(&mut size))
    };
    result.is_ok().then_some(value)
}

/// The Recycle Bin that something with this path would go to, if there is one.
///
/// Windows does not say beforehand if something is too large for it, and then
/// deletes it for good. So this looks at the same settings as Windows does.
pub fn bin_for(path: &[u16]) -> Option<Bin> {
    const FIXED: u32 = 3;
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\";
    const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let path = ended(path);
    let mut root = vec![0u16; path.len() + 8];
    let mut volume = [0u16; 64];
    let mut size = 0u64;
    let mut inside = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    // SAFETY: all texts end in a zero, and the buffers are as large as their slices say.
    unsafe {
        GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut root).ok()?;
        let root = PCWSTR(root.as_ptr());
        // Others have none, or one that behaves in another way.
        if GetDriveTypeW(root) != FIXED {
            return None;
        }
        GetVolumeNameForVolumeMountPointW(root, &mut volume).ok()?;
        GetDiskFreeSpaceExW(root, None, Some(&mut size), None).ok()?;
        // This also has Windows work out how large it is to be, if it was never used.
        SHQueryRecycleBinW(root, &mut inside).ok()?;
    }
    let volume = String::from_utf16_lossy(&volume);
    let id = &volume[volume.find('{')?..=volume.find('}')?];
    let key = format!("{KEY}{id}");
    let forbidden = |place| number(place, POLICIES, "NoRecycleFiles").is_some_and(|v| v != 0);
    if number(HKEY_CURRENT_USER, &key, "NukeOnDelete").is_some_and(|v| v != 0)
        || forbidden(HKEY_CURRENT_USER)
        || forbidden(HKEY_LOCAL_MACHINE)
    {
        return None;
    }
    // Without a setting it is at least one part in twenty of the drive.
    let own = number(HKEY_CURRENT_USER, &key, "MaxCapacity").map(|mb| u64::from(mb) << 20);
    let mut capacity = own.unwrap_or(size / 25);
    for place in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(percent) = number(place, POLICIES, "RecycleBinSize") {
            capacity = capacity.min(size / 100 * u64::from(percent));
        }
    }
    // The structure has no gaps, so its fields can only be copied.
    let holds = { inside.i64Size };
    Some(Bin { capacity, holds: holds.try_into().unwrap_or(0) })
}

/// Length of a file, or of everything in a folder.
fn length(path: PathBuf) -> io::Result<u64> {
    let mut total = 0;
    let about = fs::symlink_metadata(&path)?;
    let leads_elsewhere = |m: &fs::Metadata| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
    if !about.is_dir() || leads_elsewhere(&about) {
        return Ok(about.len());
    }
    // In this form there is no limit for the length.
    let mut todo = vec![fs::canonicalize(path)?];
    while let Some(folder) = todo.pop() {
        for file in fs::read_dir(folder)? {
            let file = file?;
            let about = file.metadata()?;
            if about.is_dir() && !leads_elsewhere(&about) {
                todo.push(file.path());
            } else {
                total += about.len();
            }
        }
    }
    Ok(total)
}

fn reason(e: &io::Error) -> Refusal {
    match e.raw_os_error() {
        Some(code) => refusal(HRESULT::from_win32(code as u32)),
        None => Refusal::Other(e.to_string()),
    }
}

/// Refuses what the Recycle Bin has no room for, also together with what comes before.
fn check_room(items: &[Item], results: &mut [Option<Result<(), Refusal>>]) {
    let mut bins = HashMap::<Vec<u16>, (Option<Bin>, u64)>::new();
    for (item, result) in items.iter().zip(results).filter(|(_, r)| r.is_none()) {
        // Another drive can be inside a folder, so what matters is the folder it is in.
        let end = item.path.iter().rposition(|&u| u == u16::from(b'\\')).unwrap_or(0);
        let folder = &item.path[..=end];
        let (bin, taken) = bins.entry(folder.to_vec()).or_insert_with(|| (bin_for(folder), 0));
        let Some(bin) = bin else {
            *result = Some(Err(Refusal::NoBin));
            continue;
        };
        match length(to_path(&item.path)) {
            Ok(bytes) if bytes + *taken <= bin.limit() => *taken += bytes,
            Ok(_) => *result = Some(Err(Refusal::TooLarge)),
            Err(e) => *result = Some(Err(reason(&e))),
        }
    }
}

/// Moves everything to the Recycle Bin that can be moved there, without asking
/// anything, and tells for each how it went. Takes its time for large folders.
pub fn recycle(items: &[Item]) -> Vec<Result<(), Refusal>> {
    let work = || {
        let _com = Com::new();
        let mut results: Vec<_> = items.iter().map(|item| check(item).err().map(Err)).collect();
        check_room(items, &mut results);
        loop {
            let left = results.iter().filter(|r| r.is_none()).count();
            if left == 0 {
                break;
            }
            // One that the Recycle Bin does not take ends the attempt. The others get another one.
            let error = attempt(items, &mut results).err();
            if results.iter().filter(|r| r.is_none()).count() == left {
                let why = refusal(error.map_or(E_FAIL, |e| e.code()));
                results.iter_mut().filter(|r| r.is_none()).for_each(|r| *r = Some(Err(why.clone())));
            }
        }
        results.into_iter().flatten().collect()
    };
    // COM can be set up in another way on the thread that asks.
    std::thread::scope(|s| s.spawn(work).join())
        .unwrap_or_else(|_| items.iter().map(|_| Err(refusal(E_FAIL))).collect())
}

fn attempt(items: &[Item], results: &mut [Option<Result<(), Refusal>>]) -> windows::core::Result<()> {
    let seen = Rc::new(RefCell::new(Seen::default()));
    let mut names = Vec::new();
    // SAFETY: plain calls of COM. All texts end in a zero, and everything lives until the end.
    let outcome = unsafe {
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        // Without the second to last, a web page would take its folder with pictures along.
        operation.SetOperationFlags(
            FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_NO_CONNECTED_ELEMENTS | FOFX_ADDUNDORECORD,
        )?;
        let watch: IFileOperationProgressSink = Watch(seen.clone()).into();
        let advice = operation.Advise(&watch)?;
        for (i, item) in items.iter().enumerate().filter(|(i, _)| results[*i].is_none()).collect::<Vec<_>>() {
            let path = ended(&item.path);
            let added = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(path.as_ptr()), None)
                .and_then(|item| {
                    operation.DeleteItem(&item, None)?;
                    name_of(&item)
                });
            match added {
                Ok(name) => names.push((i, name)),
                Err(e) => results[i] = Some(Err(refusal(e.code()))),
            }
        }
        if names.is_empty() {
            return Ok(());
        }
        let outcome = operation.PerformOperations();
        let _ = operation.Unadvise(advice);
        outcome
    };
    let seen = seen.borrow();
    let cancelled = [E_ABORT, COPYENGINE_E_CANCELLED, COPYENGINE_E_USER_CANCELLED];
    for (i, name) in names {
        let stopped = seen.stopped.as_ref().is_some_and(|s| {
            let rest = s.strip_prefix(&name);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
        });
        results[i] = match seen.done.get(&name) {
            _ if stopped => Some(Err(Refusal::NoBin)),
            Some((code, true)) if code.is_ok() => Some(Ok(())),
            // This must not happen, as nothing gets here that the Recycle Bin does not take.
            Some((code, false)) if code.is_ok() => {
                let why = "Windows deleted it for good instead of moving it to the Recycle Bin.";
                Some(Err(Refusal::Other(why.into())))
            }
            Some((code, _)) if seen.stopped.is_some() && cancelled.contains(code) => None,
            Some((code, _)) => Some(Err(refusal(*code))),
            None => None,
        };
    }
    outcome
}
