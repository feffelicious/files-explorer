//! The only place that calls Windows directly.

use crate::AlignedBuf;
use crate::walk::listing::{self, Form};
use crate::walk::{Entry, Volume};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem as fs;
use windows_sys::Win32::System::IO::DeviceIoControl;

pub(crate) mod removal;
pub(crate) mod watch;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;

/// Runs a synchronous device control request. Returns the number of bytes written to `output`.
///
/// `output` should be aligned to 8 bytes, which file system requests expect.
pub fn ioctl(file: &File, code: u32, input: &[u32], output: &mut [u8]) -> io::Result<usize> {
    let mut returned = 0u32;
    // SAFETY: the handle is open for the duration of the call, both pointers are
    // valid for the lengths given, and without OVERLAPPED the call does not
    // return until the kernel is done with them.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            code,
            input.as_ptr().cast(),
            size_of_val(input) as u32,
            output.as_mut_ptr().cast(),
            u32::try_from(output.len()).unwrap_or(u32::MAX),
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(returned as usize) }
}

/// Changes a FILETIME to local time, or back. It stays as it is if Windows cannot tell.
pub fn shift(time: u64, to_local: bool) -> u64 {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time as clock;
    let whole = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    let halves = FILETIME { dwLowDateTime: time as u32, dwHighDateTime: (time >> 32) as u32 };
    let (mut from, mut to) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let (mut start, mut end) = (FILETIME::default(), FILETIME::default());
    // SAFETY: all pointers are to values that live until the end, and no time
    // zone stands for the one of this PC.
    let known = unsafe {
        clock::FileTimeToSystemTime(&halves, &mut from) != 0
            && if to_local {
                clock::SystemTimeToTzSpecificLocalTime(std::ptr::null(), &from, &mut to) != 0
            } else {
                clock::TzSpecificLocalTimeToSystemTime(std::ptr::null(), &from, &mut to) != 0
            }
            && clock::SystemTimeToFileTime(&from, &mut start) != 0
            && clock::SystemTimeToFileTime(&to, &mut end) != 0
    };
    // Those only know milliseconds.
    if known { time.wrapping_add(whole(end)).wrapping_sub(whole(start)) } else { time }
}

/// Model and connection of the disk behind a volume, for benchmark reports.
/// The serial number is deliberately not read.
pub fn disk(file: &File) -> io::Result<(String, String)> {
    let mut out = AlignedBuf::new(4096);
    let n = ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &[0, 0, 0], out.as_mut())?;
    let d = &out.as_mut()[..n];
    let field = |at: usize| {
        let start = fx_ntfs::u32_at(d, at).filter(|&o| o != 0)? as usize;
        let text = d.get(start..)?.split(|&b| b == 0).next()?;
        Some(String::from_utf8_lossy(text).trim().to_owned())
    };
    let model = [field(12), field(16)].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let bus = match fx_ntfs::u32_at(d, 28) {
        Some(1) => "SCSI".into(),
        Some(7) => "USB".into(),
        Some(8) => "RAID".into(),
        Some(10) => "SAS".into(),
        Some(11) => "SATA".into(),
        Some(14 | 15) => "virtual".into(),
        Some(16) => "Storage Spaces".into(),
        Some(17) => "NVMe".into(),
        other => format!("bus type {other:?}"),
    };
    Ok((model.trim().to_owned(), bus))
}

pub(crate) fn drive_letters() -> Vec<(char, crate::drives::Kind)> {
    use crate::drives::Kind;
    // SAFETY: takes no arguments.
    let present = unsafe { fs::GetLogicalDrives() };
    let there = (b'A'..=b'Z').filter(|l| present & 1 << (l - b'A') != 0).map(char::from);
    let kind = |letter| {
        let root = wide(format!(r"{letter}:\").as_ref());
        // SAFETY: `root` ends in a zero.
        Some(match unsafe { fs::GetDriveTypeW(root.as_ptr()) } {
            2 => Kind::Removable,
            3 => Kind::Fixed,
            4 => Kind::Network,
            5 => Kind::Optical,
            6 => Kind::Memory,
            _ => return None,
        })
    };
    there.filter_map(|letter| Some((letter, kind(letter)?))).collect()
}

pub(crate) fn describe_volume(letter: char) -> io::Result<crate::drives::Volume> {
    use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
    // Or Windows would ask the user to insert a disk.
    // SAFETY: the old mode is not wanted, so its pointer may be null.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, std::ptr::null_mut()) };
    let root = wide(format!(r"{letter}:\").as_ref());
    let (mut label, mut file_system, mut serial) = ([0u16; 64], [0u16; 64], 0);
    let null = std::ptr::null_mut::<u32>();
    // SAFETY: `root` ends in a zero, both buffers are valid for the lengths given, so is the number, and the rest may be null.
    check(unsafe {
        fs::GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            &mut serial,
            null,
            null,
            file_system.as_mut_ptr(),
            file_system.len() as u32,
        )
    })?;
    let (mut capacity, mut free) = (0u64, 0u64);
    // SAFETY: `root` ends in a zero, and both numbers are valid for writing. What this user may use is not wanted.
    check(unsafe { fs::GetDiskFreeSpaceExW(root.as_ptr(), std::ptr::null_mut(), &mut capacity, &mut free) })?;
    let text = |t: &[u16]| String::from_utf16_lossy(t.split(|&c| c == 0).next().unwrap_or(&[]));
    let (label, file_system) = (text(&label), text(&file_system));
    Ok(crate::drives::Volume { label, file_system, serial, capacity, free })
}

/// With the zero at the end that Windows expects.
fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Opens a folder for listing. A link is opened itself, not what it points to.
fn open_folder(path: &Path) -> io::Result<File> {
    open_with(path, fs::FILE_FLAG_BACKUP_SEMANTICS | fs::FILE_FLAG_OPEN_REPARSE_POINT)
}

/// The path of a folder as it really is.
pub(crate) fn real_path(folder: &Path) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let file = open_folder(folder)?;
    if !file.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: the handle is open, and `path` is valid for the length given.
        let len = unsafe {
            fs::GetFinalPathNameByHandleW(file.as_raw_handle() as _, path.as_mut_ptr(), path.len() as u32, 0)
        } as usize;
        match len {
            0 => return Err(io::Error::last_os_error()),
            // It is too long, and this is what it takes.
            _ if len >= path.len() => path.resize(len + 1, 0),
            _ => return Ok(std::ffi::OsString::from_wide(&path[..len]).into()),
        }
    }
}

fn open_with(path: &Path, flags: u32) -> io::Result<File> {
    let share = fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE;
    let access = fs::FILE_LIST_DIRECTORY | fs::SYNCHRONIZE;
    OpenOptions::new().access_mode(access).share_mode(share).custom_flags(flags).open(path)
}

/// The next part of a folder's listing. Returns whether there was any.
fn next_entries(folder: &File, form: Form, out: &mut [u8]) -> io::Result<bool> {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_NO_MORE_FILES: i32 = 18;
    let class = match form {
        Form::Extended => fs::FileIdExtdDirectoryInfo,
        Form::Both => fs::FileIdBothDirectoryInfo,
        Form::Full => fs::FileFullDirectoryInfo,
    };
    let len = u32::try_from(out.len()).unwrap_or(u32::MAX);
    // SAFETY: the handle is open, and the buffer is valid for `len` bytes and aligned to 8 or more.
    let ok = unsafe {
        fs::GetFileInformationByHandleEx(folder.as_raw_handle() as _, class, out.as_mut_ptr().cast(), len)
    };
    match check(ok) {
        Ok(()) => Ok(true),
        Err(e) if matches!(e.raw_os_error(), Some(ERROR_NO_MORE_FILES | ERROR_FILE_NOT_FOUND)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The root of the volume that holds `path`, such as `C:\`.
fn volume_root(path: &Path) -> io::Result<Vec<u16>> {
    let path = wide(path.as_os_str());
    let mut root = vec![0u16; path.len() + 260];
    // SAFETY: `path` ends in a zero, and `root` is valid for the length given.
    check(unsafe { fs::GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) })?;
    Ok(root)
}

pub(crate) fn volume(path: &Path) -> io::Result<Volume> {
    let folder = open_folder(path)?;
    let mut name = [0u16; 32];
    let null = std::ptr::null_mut::<u32>();
    // SAFETY: the handle is open, `name` is valid for the length given, and the rest may be null.
    check(unsafe {
        fs::GetVolumeInformationByHandleW(
            folder.as_raw_handle() as _,
            std::ptr::null_mut(),
            0,
            null,
            null,
            null,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    })?;
    let name: Vec<u16> = name.into_iter().take_while(|&c| c != 0).collect();
    let (mut sectors, mut sector) = (0u32, 0u32);
    let root = volume_root(path)?;
    // SAFETY: `root` ends in a zero, and the pointers are valid for writing one number each.
    let ok = unsafe { fs::GetDiskFreeSpaceW(root.as_ptr(), &mut sectors, &mut sector, null, null) };
    let cluster_size = if check(ok).is_ok() { u64::from(sectors) * u64::from(sector) } else { 512 };
    let ntfs = String::from_utf16_lossy(&name) == "NTFS";
    let root = if ntfs { Some(folder_id(&folder)?) } else { None };
    Ok(Volume { ntfs, cluster_size, root })
}

fn folder_id(folder: &File) -> io::Result<u128> {
    let mut info = fs::BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `info` is valid for writing.
    check(unsafe { fs::GetFileInformationByHandle(folder.as_raw_handle() as _, &mut info) })?;
    Ok(u128::from(info.nFileIndexHigh) << 32 | u128::from(info.nFileIndexLow))
}

/// Asks about one file, which takes much longer than listing it. This includes
/// contents that Windows has compressed and keeps in a separate stream.
pub(crate) fn size_on_disk(file: &Path) -> u64 {
    let path = wide(file.as_os_str());
    let mut high = 0u32;
    // SAFETY: `path` ends in a zero, and `high` is valid for writing.
    let low = unsafe { fs::GetCompressedFileSizeW(path.as_ptr(), &mut high) };
    // Also a possible size, if there is no error.
    let failed = low == u32::MAX && io::Error::last_os_error().raw_os_error() != Some(0);
    if failed { 0 } else { u64::from(high) << 32 | u64::from(low) }
}

/// Lists folders, reusing one buffer.
pub(crate) struct Lister {
    buf: AlignedBuf,
    form: Form,
    ntfs: bool,
    cluster_size: u64,
}

impl Lister {
    pub fn new(volume: &Volume) -> Self {
        let Volume { ntfs, cluster_size, .. } = *volume;
        Self { buf: AlignedBuf::new(128 << 10), form: Form::Extended, ntfs, cluster_size }
    }

    pub fn list(&mut self, path: &Path, each: &mut dyn FnMut(Entry<'_>)) -> io::Result<()> {
        const ERROR_INVALID_PARAMETER: i32 = 87;
        const ERROR_NOT_SUPPORTED: i32 = 50;
        const ERROR_INVALID_LEVEL: i32 = 124;
        let folder = open_folder(path)?;
        let mut started = false;
        loop {
            match next_entries(&folder, self.form, self.buf.as_mut()) {
                Ok(true) => started = true,
                Ok(false) => return Ok(()),
                // Not every file system offers every form. The one that works is kept.
                Err(e)
                    if !started
                        && self.form != Form::Full
                        && matches!(
                            e.raw_os_error(),
                            Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_LEVEL)
                        ) =>
                {
                    self.form = if self.form == Form::Extended { Form::Both } else { Form::Full };
                    continue;
                }
                Err(e) => return Err(e),
            }
            // Only NTFS and ReFS, which know the extended form, have hard links.
            let want_ids = self.ntfs || self.form == Form::Extended;
            listing::parse(self.buf.as_mut(), self.form, self.cluster_size, want_ids, each)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unexpected folder listing"))?;
        }
    }
}

pub(crate) enum DriveKind {
    HardDisk,
    Network,
    Other,
}

pub(crate) fn drive_kind(path: &Path) -> DriveKind {
    const DRIVE_REMOTE: u32 = 4;
    let Ok(root) = std::fs::canonicalize(path).and_then(|p| volume_root(&p)) else { return DriveKind::Other };
    // SAFETY: `root` ends in a zero.
    if unsafe { fs::GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE {
        return DriveKind::Network;
    }
    let text = String::from_utf16_lossy(&root);
    let letter = text.trim_end_matches('\0').trim_end_matches('\\').trim_start_matches(r"\\?\").to_owned();
    // Asking about the drive, without access to its contents, needs no special rights.
    let drive = OpenOptions::new().access_mode(0).share_mode(3).open(PathBuf::from(format!(r"\\.\{letter}")));
    if drive.is_ok_and(|d| has_seek_penalty(&d)) { DriveKind::HardDisk } else { DriveKind::Other }
}

/// Whether the volume lies on a disk with moving parts. If Windows does not know, it is taken not to.
pub(crate) fn has_seek_penalty(volume: &File) -> bool {
    const SEEK_PENALTY: u32 = 7;
    let mut out = [0u8; 16];
    let answer = ioctl(volume, IOCTL_STORAGE_QUERY_PROPERTY, &[SEEK_PENALTY, 0, 0], &mut out);
    answer.is_ok_and(|n| n > 8) && out[8] != 0
}

/// The most memory this process has used so far, in bytes.
pub fn peak_memory() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS::default();
    let len = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: the pseudo handle needs no closing, and `c` is valid for `len` bytes.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, len) };
    (ok != 0).then_some(c.PeakWorkingSetSize as u64)
}
