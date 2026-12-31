//! What only macOS can tell: which volumes there are, and what is in a folder.

mod bulk;
pub(crate) mod watch;

use crate::drives::{Kind, Volume as About};
use crate::walk::{Entry, Volume};
use fx_ntfs::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT};
use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The volume with what is not part of macOS itself. It is shown as one with the
/// other: `/Users`, for example, is really in here.
const DATA: &str = "/System/Volumes/Data";
/// Which folders are joined like that: the path on the left, and where in the
/// other volume it leads on the right.
const JOINED: &str = "/usr/share/firmlinks";
/// The contents are in the cloud. (`SF_DATALESS`)
const DATALESS: u32 = 0x4000_0000;

/// A volume that is part of the file system now.
struct Mounted {
    at: PathBuf,
    /// Like `/dev/disk3s5`.
    from: String,
    system: String,
    flags: u32,
    serial: u32,
    capacity: u64,
    free: u64,
}

fn text(chars: &[libc::c_char]) -> &OsStr {
    // SAFETY: the same bytes, with another sign.
    let bytes = unsafe { std::slice::from_raw_parts(chars.as_ptr().cast::<u8>(), chars.len()) };
    let text = CStr::from_bytes_until_nul(bytes).map_or(bytes, CStr::to_bytes);
    OsStr::from_bytes(text)
}

/// Does not ask the volumes themselves, so one that does not answer does no harm.
fn mounted() -> Vec<Mounted> {
    // SAFETY: with no buffer this only counts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let mut all: Vec<libc::statfs> = Vec::with_capacity(usize::try_from(count).unwrap_or(0) + 8);
    let bytes = all.capacity() * size_of::<libc::statfs>();
    // SAFETY: the buffer is as large as it says, and so many of them are filled in.
    unsafe {
        let count = libc::getfsstat(all.as_mut_ptr(), bytes as i32, libc::MNT_NOWAIT);
        all.set_len(usize::try_from(count).unwrap_or(0).min(all.capacity()));
    }
    let own = |s: &OsStr| s.to_string_lossy().into_owned();
    all.iter()
        .map(|s| Mounted {
            at: text(&s.f_mntonname).into(),
            from: own(text(&s.f_mntfromname)),
            system: own(text(&s.f_fstypename)),
            flags: s.f_flags,
            // SAFETY: two plain numbers.
            serial: unsafe { std::mem::transmute::<libc::fsid_t, [u32; 2]>(s.f_fsid) }[0],
            capacity: s.f_blocks * u64::from(s.f_bsize),
            free: s.f_bavail * u64::from(s.f_bsize),
        })
        .collect()
}

/// The volumes that Finder shows, by where they are.
pub fn volumes() -> Vec<(PathBuf, Kind)> {
    let shown = |v: &Mounted| {
        let hidden = v.flags & libc::MNT_DONTBROWSE as u32 != 0;
        v.at == Path::new("/") || v.at.starts_with("/Volumes") && !hidden
    };
    let kind = |v: &Mounted| match &*v.system {
        "cd9660" | "udf" | "cddafs" => Kind::Optical,
        _ if v.flags & libc::MNT_LOCAL as u32 == 0 => Kind::Network,
        _ if v.at == Path::new("/") => Kind::Fixed,
        _ => Kind::Removable,
    };
    mounted().into_iter().filter(shown).map(|v| (v.at.clone(), kind(&v))).collect()
}

/// Nothing if no volume is there.
pub fn describe(at: &Path) -> Option<About> {
    let v = mounted().into_iter().find(|v| v.at == at)?;
    let file_system = match &*v.system {
        "apfs" => "APFS",
        "hfs" => "Mac OS Extended",
        "msdos" => "FAT",
        "exfat" => "exFAT",
        "ntfs" => "NTFS",
        "smbfs" => "SMB",
        "nfs" => "NFS",
        "webdav" => "WebDAV",
        "afpfs" => "AFP",
        other => other,
    };
    let folder = || at.file_name().map_or("Startup disk".into(), |n| n.to_string_lossy().into_owned());
    let label = name(at).filter(|n| !n.is_empty()).unwrap_or_else(folder);
    let (capacity, free) = (v.capacity, v.free);
    Some(About { label, file_system: file_system.to_owned(), serial: v.serial, capacity, free })
}

/// Asks for one thing about the volume at a place.
fn ask<const N: usize>(at: &Path, what: u32) -> Option<[u8; N]> {
    let path = CString::new(at.as_os_str().as_bytes()).ok()?;
    let mut list = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | what,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut answer = [0_u8; N];
    // SAFETY: the list is as documented, and the answer as large as it says.
    let result =
        unsafe { libc::getattrlist(path.as_ptr(), (&raw mut list).cast(), answer.as_mut_ptr().cast(), N, 0) };
    (result == 0).then_some(answer)
}

/// What the user calls it.
fn name(at: &Path) -> Option<String> {
    // The length of it all, and then where the name begins and how long it is.
    let answer = ask::<1024>(at, libc::ATTR_VOL_NAME)?;
    let number = |i: usize| Some(u32::from_ne_bytes(*answer.get(i..)?.first_chunk()?) as usize);
    let from = 4 + number(4)?;
    let name = answer.get(from..from + number(8)?)?;
    Some(CStr::from_bytes_until_nul(name).ok()?.to_string_lossy().into_owned())
}

/// Bytes in use by other volumes that share the space of this one, for example
/// for memory and for the start of the Mac. Finder does not show them.
pub fn used_by_others(at: &Path) -> u64 {
    let all = mounted();
    // `/dev/disk3s1s1` is on `/dev/disk3`.
    let disk = |v: &Mounted| {
        let number = v.from.strip_prefix("/dev/disk")?.split('s').next()?.to_owned();
        (v.system == "apfs").then_some(number)
    };
    let Some(this) = all.iter().find(|v| v.at == at).and_then(disk) else { return 0 };
    let whole = at == Path::new("/");
    let others = all.iter().filter(|v| v.at != at && !(whole && v.at == Path::new(DATA)));
    let same = others.filter(|v| disk(v).as_ref() == Some(&this));
    let used =
        |v: &Mounted| Some(u64::from_ne_bytes(*ask::<12>(&v.at, libc::ATTR_VOL_SPACEUSED)?.last_chunk()?));
    same.filter_map(used).sum()
}

/// How far clocks here are ahead of UTC at a time, in seconds.
fn ahead(seconds: i64) -> i64 {
    // SAFETY: all zeros is a valid time, and the function only writes to it.
    unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut time).is_null() { 0 } else { time.tm_gmtoff }
    }
}

const SECOND: i64 = 10_000_000;
const EPOCH: i64 = 11_644_473_600;

/// Between UTC and what clocks here show, both as FILETIMEs.
pub fn shift(time: u64, to_local: bool) -> u64 {
    let Ok(ticks) = i64::try_from(time) else { return time };
    let utc = ticks / SECOND - EPOCH;
    let change = if to_local { ahead(utc) } else { -ahead(utc - ahead(utc)) };
    u64::try_from(ticks + change * SECOND).unwrap_or(time)
}

/// Does not follow links.
fn id(m: &std::fs::Metadata) -> u128 {
    u128::from(m.dev()) << 64 | u128::from(m.ino())
}

pub(crate) fn volume(root: &Path) -> io::Result<Volume> {
    Ok(Volume { ntfs: false, cluster_size: 512, root: Some(id(&root.symlink_metadata()?)) })
}

/// The path of a folder as it really is.
pub(crate) fn real_path(folder: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(folder)
}

/// Listings always tell.
pub(crate) fn size_on_disk(_: &Path) -> u64 {
    0
}

pub(crate) struct Lister {
    buffer: Vec<u64>,
    /// The device that all of it is on.
    device: Option<u64>,
    /// Places where other volumes begin.
    others: HashSet<PathBuf>,
    /// Folders in the second volume that are shown in the first one, if this is
    /// about both of them together.
    joined: Option<HashSet<PathBuf>>,
}

impl Lister {
    pub fn new(volume: &Volume) -> Self {
        // Looking into a folder that is kept in the cloud would fetch it.
        // SAFETY: changes a setting of this thread.
        unsafe {
            const DATALESS_FILES: i32 = 3;
            const THIS_THREAD: i32 = 1;
            const OFF: i32 = 1;
            setiopolicy_np(DATALESS_FILES, THIS_THREAD, OFF);
        }
        let whole = Path::new("/").symlink_metadata().is_ok_and(|m| Some(id(&m)) == volume.root);
        Self {
            buffer: vec![0; 32 * 1024],
            device: volume.root.map(|id| (id >> 64) as u64),
            others: mounted().into_iter().map(|v| v.at).collect(),
            joined: whole.then(joined),
        }
    }

    /// Whether to go into a folder. A volume is only read together with the one
    /// that macOS shows as the same.
    fn enters(&self, folder: &Path, name: &[u8]) -> bool {
        let path = folder.join(OsStr::from_bytes(name));
        !self.others.contains(&path) || self.joined.is_some() && path == Path::new(DATA)
    }

    /// Whether it has been listed elsewhere already.
    fn is_double(&self, folder: &Path, name: &[u8]) -> bool {
        let Some(joined) = &self.joined else { return false };
        folder.starts_with(DATA) && joined.contains(&folder.join(OsStr::from_bytes(name)))
    }

    pub fn list(&mut self, folder: &Path, each: &mut dyn FnMut(Entry<'_>)) -> io::Result<()> {
        let mut buffer = std::mem::take(&mut self.buffer);
        let result = self.all(folder, &mut buffer, each);
        self.buffer = buffer;
        result
    }

    fn all(&self, folder: &Path, buffer: &mut [u64], each: &mut dyn FnMut(Entry<'_>)) -> io::Result<()> {
        let path = CString::new(folder.as_os_str().as_bytes())?;
        // SAFETY: a valid path, and nobody else has what is opened.
        let open = unsafe {
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            match libc::open(path.as_ptr(), flags) {
                -1 => return Err(io::Error::last_os_error()),
                file => OwnedFd::from_raw_fd(file),
            }
        };
        let about = std::fs::File::from(open.try_clone()?).metadata()?;
        let online = std::os::macos::fs::MetadataExt::st_flags(&about) & DATALESS != 0;
        if online || self.device.is_some_and(|device| device != about.dev()) {
            // Another volume has taken its place since, or macOS would have to fetch it.
            return Ok(());
        }
        let mut list = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: bulk::COMMON,
            volattr: 0,
            dirattr: bulk::FOLDER,
            fileattr: bulk::FILE,
            forkattr: 0,
        };
        let mut wide = Vec::new();
        loop {
            // SAFETY: the list is as documented, and the buffer as large as it says.
            let count = unsafe {
                libc::getattrlistbulk(
                    open.as_raw_fd(),
                    (&raw mut list).cast(),
                    buffer.as_mut_ptr().cast(),
                    size_of_val(buffer),
                    0,
                )
            };
            let count = match usize::try_from(count) {
                Ok(0) => return Ok(()),
                Ok(count) => count,
                Err(_) => match io::Error::last_os_error() {
                    e if e.kind() == io::ErrorKind::Interrupted => continue,
                    e => return Err(e),
                },
            };
            // SAFETY: the same memory, as bytes.
            let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), size_of_val(buffer)) };
            bulk::parse(bytes, count, &mut |e| {
                if e.error != 0 {
                    return self.one(folder, e.name, each);
                }
                let is_dir = e.kind == bulk::IS_FOLDER;
                if is_dir && self.is_double(folder, e.name) {
                    return;
                }
                let online = e.flags & DATALESS != 0;
                to_utf16(e.name, &mut wide);
                each(Entry {
                    name: &wide,
                    attributes: attributes(is_dir, e.kind == bulk::IS_LINK, online),
                    modified: filetime(e.modified.0, e.modified.1),
                    size: e.length,
                    allocated: Some(e.allocated),
                    id: Some(u128::from(e.device) << 64 | u128::from(e.id)),
                    enter: is_dir && !online && (e.mounted == 0 || self.enters(folder, e.name)),
                });
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the listing makes no sense"))?;
        }
    }

    /// Asks about one entry of a folder, if the listing did not say.
    fn one(&self, folder: &Path, name: &[u8], each: &mut dyn FnMut(Entry<'_>)) {
        let path = folder.join(OsStr::from_bytes(name));
        let Ok(m) = path.symlink_metadata() else { return };
        if m.is_dir() && self.is_double(folder, name) {
            return;
        }
        let online = std::os::macos::fs::MetadataExt::st_flags(&m) & DATALESS != 0;
        let mut wide = Vec::new();
        to_utf16(name, &mut wide);
        each(Entry {
            name: &wide,
            attributes: attributes(m.is_dir(), m.is_symlink(), online),
            modified: filetime(m.mtime(), m.mtime_nsec()),
            size: m.size(),
            allocated: Some(m.blocks() * 512),
            id: Some(id(&m)),
            enter: m.is_dir() && !online && self.enters(folder, name),
        });
    }
}

fn joined() -> HashSet<PathBuf> {
    let list = std::fs::read_to_string(JOINED).unwrap_or_default();
    list.lines().filter_map(|l| l.split_once('\t')).map(|(_, to)| Path::new(DATA).join(to.trim())).collect()
}

fn attributes(is_dir: bool, is_link: bool, online: bool) -> u32 {
    let mut all = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { 0x20 };
    if is_link {
        all |= FILE_ATTRIBUTE_REPARSE_POINT;
    }
    if online {
        all |= FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    }
    all
}

fn filetime(seconds: i64, nanos: i64) -> u64 {
    let ticks = seconds.saturating_add(EPOCH).saturating_mul(SECOND).saturating_add(nanos / 100);
    u64::try_from(ticks).unwrap_or(0)
}

fn to_utf16(name: &[u8], out: &mut Vec<u8>) {
    out.clear();
    if name.is_ascii() {
        out.extend(name.iter().flat_map(|&b| [b, 0]));
    } else {
        out.extend(String::from_utf8_lossy(name).encode_utf16().flat_map(u16::to_le_bytes));
    }
}

unsafe extern "C" {
    fn setiopolicy_np(kind: i32, scope: i32, policy: i32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_startup_disk_is_known() {
        let all = volumes();
        assert!(all.iter().any(|(at, kind)| at == Path::new("/") && *kind == Kind::Fixed), "{all:?}");
        assert!(all.iter().all(|(at, _)| !at.starts_with("/System")), "{all:?}");
        let about = describe(Path::new("/")).unwrap();
        println!("{about:?}, others use {}", used_by_others(Path::new("/")));
        assert!(!about.label.is_empty() && about.file_system == "APFS");
        assert!(about.free > 0 && about.free < about.capacity);
        assert!(used_by_others(Path::new("/")) < about.capacity - about.free);
        assert_eq!(describe(Path::new("/Users")), None);
    }

    #[test]
    fn local_time_goes_both_ways() {
        // In winter and in summer.
        for time in [133_500_000_000_000_000, 133_650_000_000_000_000] {
            assert_eq!(shift(shift(time, true), false), time);
        }
    }
}
