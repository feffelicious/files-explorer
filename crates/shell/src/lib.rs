//! What Windows does with files for the user: open them, show them in
//! Explorer, move them to the Recycle Bin.
//!
//! Nothing here can delete anything for good. If Windows cannot move something
//! to the Recycle Bin, it stays where it is.

#![deny(unsafe_code)]

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac;
pub mod protect;
#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

use std::fmt;

/// A path in UTF-16, as names in NTFS need not be valid text.
pub type Wide = Vec<u16>;

/// Something to move to the Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub path: Wide,
    pub is_dir: bool,
    /// Its number in the file system and how often that has been used, if known.
    /// If something else has the path by now, it is left alone.
    pub record: Option<(u32, u16)>,
}

/// The Recycle Bin of a drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bin {
    /// The most that it takes. Windows deletes what is larger for good, and
    /// also the oldest things in it if there is no room for something new.
    pub capacity: u64,
    pub holds: u64,
}

impl Bin {
    /// What it takes, a little less than Windows says, to be sure.
    pub fn limit(&self) -> u64 {
        self.capacity - self.capacity / 50
    }
}

/// Why something was not moved to the Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The drive has no Recycle Bin, or it is turned off.
    NoBin,
    /// The Recycle Bin has no room for it, not even if it were empty.
    TooLarge,
    InUse,
    /// It takes administrator rights.
    NeedsRights,
    /// Nothing has this path any more.
    NotThere,
    /// Something else has this path now.
    Different,
    /// Windows' functions cannot handle such a name.
    BadName,
    TooLong,
    Other(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(target_os = "macos")]
        if let Some(text) = mac::in_words(self) {
            return f.write_str(text);
        }
        f.write_str(match self {
            Self::NoBin => "The drive has no Recycle Bin, or it is turned off.",
            Self::TooLarge => "It is too large for the Recycle Bin.",
            Self::InUse => "It is open in another program.",
            Self::NeedsRights => "It takes administrator rights.",
            Self::NotThere => "It is not there any more.",
            Self::Different => "Something else is in its place now.",
            Self::BadName => "Windows cannot handle its name.",
            Self::TooLong => "Its path is too long for the Recycle Bin.",
            Self::Other(why) => why,
        })
    }
}

/// Whether Windows' functions take a name as it is. File systems allow names
/// that they do not, or that they understand as something else: without its dot
/// at the end, `notes.` is another file.
pub fn is_plain(name: &[u16]) -> bool {
    let special = |&u: &u16| u < 32 || b"<>:\"/\\|?*".iter().any(|&b| u16::from(b) == u);
    let ends_badly = name.last().is_none_or(|&u| u == u16::from(b'.') || u == u16::from(b' '));
    if ends_badly || name.iter().any(special) {
        return false;
    }
    let stem: Vec<u16> = name.iter().copied().take_while(|&u| u != u16::from(b'.')).collect();
    let stem = String::from_utf16_lossy(&stem).trim_end().to_ascii_uppercase();
    let numbered = |prefix: &str| {
        let number = stem.strip_prefix(prefix);
        number.is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "0123456789¹²³".contains(c)))
    };
    let device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str());
    !(device || numbered("COM") || numbered("LPT"))
}

/// Splits a path like `C:\Users\Anna` or `\\server\share\folder` into its root
/// and the names below that.
pub fn split(path: &[u16]) -> (&[u16], Vec<&[u16]>) {
    let slash = |u: &u16| *u == u16::from(b'\\') || *u == u16::from(b'/');
    let root = if path.len() > 2 && slash(&path[0]) && slash(&path[1]) {
        // The server and the share.
        let ends = path.iter().enumerate().skip(2).filter(|(_, u)| slash(u)).map(|(i, _)| i);
        ends.take(2).nth(1).unwrap_or(path.len())
    } else {
        path.iter().position(slash).unwrap_or(path.len())
    };
    let names = path[root..].split(slash).filter(|n| !n.is_empty()).collect();
    (&path[..root], names)
}

/// What Windows wants everything to look like while it has a contrast theme. Red,
/// green and blue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Contrast {
    pub window: [u8; 3],
    pub text: [u8; 3],
    pub selected: [u8; 3],
}

#[cfg(windows)]
pub use win::{
    bin_for, browse, contrast, is_elevated, list_separator, open, open_recycle_bin, open_storage_settings,
    properties, recycle, reveal,
};

#[cfg(target_os = "macos")]
pub use mac::{
    bin_for, browse, contrast, has_left_trash, is_elevated, list_separator, open, open_recycle_bin,
    open_storage_settings, properties, recycle, reveal,
};

#[cfg(not(any(windows, target_os = "macos")))]
mod elsewhere {
    use super::{Bin, Contrast, Item, Refusal, Wide};
    use std::io;

    fn none() -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "This works only in Windows."))
    }

    pub fn is_elevated() -> bool {
        false
    }

    pub fn open(_: &[u16]) -> io::Result<()> {
        none()
    }

    pub fn browse(_: &str) -> io::Result<()> {
        none()
    }

    pub fn contrast() -> Option<Contrast> {
        None
    }

    pub fn list_separator() -> char {
        ','
    }

    pub fn reveal(_: &[Wide]) -> io::Result<()> {
        none()
    }

    pub fn properties(_: &[u16]) -> io::Result<()> {
        none()
    }

    pub fn open_recycle_bin() -> io::Result<()> {
        none()
    }

    pub fn open_storage_settings() -> io::Result<()> {
        none()
    }

    pub fn bin_for(_: &[u16]) -> Option<Bin> {
        None
    }

    pub fn recycle(items: &[Item]) -> Vec<Result<(), Refusal>> {
        items.iter().map(|_| Err(Refusal::Other("This works only in Windows.".into()))).collect()
    }
}
#[cfg(not(any(windows, target_os = "macos")))]
pub use elsewhere::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Wide {
        s.encode_utf16().collect()
    }

    #[test]
    fn names_that_windows_changes_are_not_plain() {
        for name in ["film.mp4", "a b", ".gitignore", "Räksmörgås", "console.txt", "com10", "comx", "日本"]
        {
            assert!(is_plain(&wide(name)), "{name}");
        }
        assert!(is_plain(&[0xD800, 65]), "half a character is fine");
        let bad = [
            "", "notes.", "notes ", "a:b", "a?", "a\\b", "a\u{1}", "con", "NUL.txt", "Com1", "lpt9.a",
            "aux .b",
        ];
        for name in bad {
            assert!(!is_plain(&wide(name)), "{name}");
        }
    }

    #[test]
    fn paths_are_split_at_the_root() {
        let parts = |s: &str| {
            let path = wide(s);
            let (root, names) = split(&path);
            let text = |u: &[u16]| String::from_utf16(u).unwrap();
            (text(root), names.iter().map(|n| text(n)).collect::<Vec<_>>().join("|"))
        };
        let is = |path, root: &str, names: &str| assert_eq!(parts(path), (root.to_owned(), names.to_owned()));
        is("C:\\Users\\Anna", "C:", "Users|Anna");
        is("C:\\", "C:", "");
        is("C:", "C:", "");
        is("\\\\server\\share\\a\\b", "\\\\server\\share", "a|b");
        is("\\\\server\\share", "\\\\server\\share", "");
    }
}
