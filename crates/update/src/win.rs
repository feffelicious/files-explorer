//! Windows itself gets what is online, so its proxy and its certificates apply.

use super::Address;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_CONNECTION_ERROR, ERROR_WINHTTP_NAME_NOT_RESOLVED,
    ERROR_WINHTTP_SECURE_FAILURE, ERROR_WINHTTP_TIMEOUT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::core::{Error, HSTRING, PCWSTR, w};

/// What went wrong, in words.
fn problem(error: Error) -> io::Error {
    // These codes are of Windows itself, with a prefix.
    let code = error.code().0.cast_unsigned() & 0xffff;
    io::Error::other(match code {
        ERROR_WINHTTP_NAME_NOT_RESOLVED | ERROR_WINHTTP_CANNOT_CONNECT | ERROR_WINHTTP_CONNECTION_ERROR => {
            "GitHub cannot be reached.".to_owned()
        }
        ERROR_WINHTTP_TIMEOUT => "GitHub took too long to answer.".to_owned(),
        ERROR_WINHTTP_SECURE_FAILURE => "The connection to GitHub is not safe.".to_owned(),
        // Windows has no text for the others.
        12000..=12999 => format!("The connection to GitHub failed with error {code}."),
        _ => return error.into(),
    })
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() { Err(problem(Error::from_thread())) } else { Ok(Self(raw)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: it is open, and nothing uses it any more.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Gets what is at an address and passes it on in pieces, `most` bytes in all.
pub fn get(from: &Address<'_>, most: u64, mut each: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let agent = HSTRING::from(concat!("files-explorer/", env!("CARGO_PKG_VERSION")));
    let (host, path) = (HSTRING::from(from.host), HSTRING::from(from.path));
    let none = PCWSTR::null();
    let flags = if from.secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
    let accept: Vec<u16> = "Accept: */*".encode_utf16().collect();
    // SAFETY: every handle is open, and every buffer is as long as it says.
    unsafe {
        let session = Handle::new(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, none, none, 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 20_000).map_err(problem)?;
        let connection = Handle::new(WinHttpConnect(session.0, &host, from.port, 0))?;
        let request = WinHttpOpenRequest(connection.0, w!("GET"), &path, none, none, null(), flags);
        let request = Handle::new(request)?;
        WinHttpSendRequest(request.0, Some(&accept), None, 0, 0, 0).map_err(problem)?;
        // Follows where it is sent, but never from a safe connection to another.
        WinHttpReceiveResponse(request.0, null_mut()).map_err(problem)?;
        let (mut status, mut length) = (0u32, 4u32);
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        let place = Some((&raw mut status).cast());
        WinHttpQueryHeaders(request.0, what, none, place, &mut length, null_mut()).map_err(problem)?;
        match status {
            200 => {}
            403 | 429 => {
                let why = "GitHub has had too many questions from this connection. It answers again later.";
                return Err(io::Error::other(why));
            }
            _ => return Err(io::Error::other(format!("GitHub answered with error {status}."))),
        }
        let mut piece = vec![0u8; 64 << 10];
        let mut left = most;
        loop {
            let mut read = 0;
            let room = piece.len() as u32;
            WinHttpReadData(request.0, piece.as_mut_ptr().cast(), room, &mut read).map_err(problem)?;
            if read == 0 {
                return Ok(());
            }
            left = left
                .checked_sub(read.into())
                .ok_or_else(|| io::Error::other("GitHub sent more than it should."))?;
            each(&piece[..read as usize])?;
        }
    }
}

/// A new file, or an old one emptied, that nobody else can write.
pub fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create(true).truncate(true).share_mode(FILE_SHARE_READ.0).open(path)
}

/// Opens a file so that nobody can change it as long as it is open.
pub fn hold(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(path)
}

pub fn sha256(bytes: &[u8]) -> io::Result<[u8; 32]> {
    let mut hash = [0; 32];
    // SAFETY: Windows has this algorithm without opening it first.
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut hash) }.ok()?;
    Ok(hash)
}
