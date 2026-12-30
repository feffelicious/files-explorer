//! Looks for newer versions of the app on GitHub, gets their installer and
//! starts it.
//!
//! Nothing is sent but the question itself, with the version of the app in it.
//! An installer is started only if it is, byte for byte, the one that GitHub
//! lists for that release.

#![deny(unsafe_code)]

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;
#[cfg(windows)]
use win as system;

use serde_json::Value;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A test has a build of its own, which looks elsewhere.
const ELSEWHERE: Option<&str> = option_env!("FX_RELEASES");
/// More than any list of releases, and any installer.
const LONGEST_LIST: u64 = 8 << 20;
const LARGEST_SETUP: u64 = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// Of the app that is running.
    pub fn own() -> Self {
        Self::read(env!("CARGO_PKG_VERSION")).unwrap_or(Self([0; 3]))
    }

    /// Only plain ones like `0.2.0`, so that a release like `0.2.0-test` is
    /// offered to nobody.
    fn read(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mut next = || {
            let part = parts.next()?;
            part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?
        };
        let version = Self([next()?, next()?, next()?]);
        parts.next().is_none().then_some(version)
    }

    /// Where it says what is new in it.
    pub fn page(self) -> String {
        format!("{}/releases/tag/v{self}", env!("CARGO_PKG_REPOSITORY"))
    }

    fn setup(self) -> String {
        format!("files-explorer-{self}-setup.exe")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Nothing if it has none, or if there is no telling whether it is the right one.
    pub setup: Option<Setup>,
}

/// An installer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub size: u64,
    address: String,
    sha256: [u8; 32],
}

impl Release {
    fn read(all: &Value) -> Option<Self> {
        if all["draft"] == true {
            return None;
        }
        let version = Version::read(all["tag_name"].as_str()?.strip_prefix('v')?)?;
        let files = all["assets"].as_array()?;
        let setup = files.iter().find(|file| file["name"] == version.setup()).and_then(Setup::read);
        Some(Self { version, setup })
    }

    /// One that does not exist, to try out how that looks.
    pub fn made_up() -> Self {
        let setup = Setup { size: 7 << 20, address: String::new(), sha256: [0; 32] };
        Self { version: Version([9, 9, 9]), setup: Some(setup) }
    }
}

impl Setup {
    fn read(file: &Value) -> Option<Self> {
        let sha256 = file["digest"].as_str()?.strip_prefix("sha256:")?;
        let size = file["size"].as_u64().filter(|&size| size <= LARGEST_SETUP)?;
        Some(Self {
            size,
            address: file["browser_download_url"].as_str()?.to_owned(),
            sha256: bytes(sha256)?,
        })
    }
}

/// Two characters for each.
fn bytes(hex: &str) -> Option<[u8; 32]> {
    let mut all = [0; 32];
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    for (i, byte) in all.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(all)
}

fn newest(list: &[u8]) -> io::Result<Option<Release>> {
    let list: Vec<Value> = serde_json::from_slice(list)
        .map_err(|_| io::Error::other("GitHub answered something that makes no sense."))?;
    Ok(list.iter().filter_map(Release::read).max_by_key(|release| release.version))
}

/// Parts of an address, as Windows wants them.
#[derive(Debug, PartialEq, Eq)]
struct Address<'a> {
    secure: bool,
    host: &'a str,
    port: u16,
    path: &'a str,
}

impl<'a> Address<'a> {
    fn read(text: &'a str) -> io::Result<Self> {
        let parts = || {
            let (scheme, rest) = text.split_once("://")?;
            let secure = scheme == "https";
            // Only tests have a server that does without.
            if !secure && !(scheme == "http" && (ELSEWHERE.is_some() || cfg!(test))) {
                return None;
            }
            let (place, path) = rest.split_at(rest.find('/')?);
            let (host, port) = match place.split_once(':') {
                Some((host, port)) => (host, port.parse().ok()?),
                None => (place, if secure { 443 } else { 80 }),
            };
            Some(Self { secure, host, port, path })
        };
        parts().ok_or_else(|| io::Error::other(format!("{text} is no address to get anything from.")))
    }
}

/// The newest version, if it is newer than this one. Waits for the answer.
pub fn look() -> io::Result<Option<Release>> {
    let usual = env!("CARGO_PKG_REPOSITORY").replacen("github.com", "api.github.com/repos", 1);
    let newest = look_at(ELSEWHERE.unwrap_or(&format!("{usual}/releases?per_page=30")))?;
    Ok(newest.filter(|release| release.version > Version::own()))
}

fn look_at(address: &str) -> io::Result<Option<Release>> {
    let mut list = Vec::new();
    system::get(&Address::read(address)?, LONGEST_LIST, |piece| list.write_all(piece))?;
    newest(&list)
}

/// Whether an installer put the app where it is, so that another one can
/// replace it.
pub fn is_installed() -> bool {
    std::env::current_exe().is_ok_and(|app| app.with_file_name("unins000.exe").is_file())
}

/// An installer that is on the disk, and is the right one.
#[derive(Debug)]
pub struct Ready {
    path: PathBuf,
    /// As long as it is open, nobody can put something else in its place. That
    /// matters because it gets administrator rights.
    _held: File,
}

/// Gets an installer into a folder that is there for nothing else. Tells how
/// many bytes there are so far.
pub fn fetch(release: &Release, folder: &Path, mut so_far: impl FnMut(u64)) -> io::Result<Ready> {
    let setup = release.setup.as_ref().ok_or_else(|| io::Error::other("It has no installer."))?;
    std::fs::create_dir_all(folder)?;
    let path = folder.join(release.version.setup());
    let mut file = system::create(&path)?;
    let mut size = 0;
    system::get(&Address::read(&setup.address)?, setup.size, |piece| {
        size += piece.len() as u64;
        so_far(size);
        file.write_all(piece)
    })?;
    drop(file);
    // Only from here on it cannot change any more, so only now it can be checked.
    let mut held = system::hold(&path)?;
    let mut all = Vec::with_capacity(size as usize);
    held.read_to_end(&mut all)?;
    if system::sha256(&all)? != setup.sha256 {
        drop(held);
        let _ = std::fs::remove_file(&path);
        return Err(io::Error::other("What arrived is not the installer that GitHub lists."));
    }
    Ok(Ready { path, _held: held })
}

impl Ready {
    /// Starts it and waits until it ends. If all goes well, that does not
    /// return, as the installer closes the app and opens the new one.
    pub fn install(self) -> io::Result<()> {
        // It asks for administrator rights by itself. See `setup.iss` for the last one.
        let mut setup = Command::new(&self.path).args(["/SILENT", "/NORESTART", "/update=yes"]).spawn()?;
        setup.wait().map(drop)
    }
}

/// Deletes installers of earlier times.
pub fn clear(folder: &Path) {
    let _ = std::fs::remove_dir_all(folder);
}

#[cfg(not(windows))]
mod system {
    use super::Address;
    use std::fs::File;
    use std::io;
    use std::path::Path;

    fn none<T>() -> io::Result<T> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "This works only in Windows."))
    }

    pub fn get(_: &Address<'_>, _: u64, _: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        none()
    }

    pub fn create(_: &Path) -> io::Result<File> {
        none()
    }

    pub fn hold(_: &Path) -> io::Result<File> {
        none()
    }

    pub fn sha256(_: &[u8]) -> io::Result<[u8; 32]> {
        none()
    }
}

#[cfg(test)]
mod tests;
