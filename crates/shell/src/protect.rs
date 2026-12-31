//! What must not be deleted, and why, so that the user can be told.

use crate::split;

mod mac;

/// Folders that Windows and programs need to be there. What is inside them is
/// for the user to decide, except in the folder of Windows.
#[derive(Debug, Clone, Default)]
pub struct Known {
    pub windows: Option<String>,
    pub others: Vec<String>,
}

impl Known {
    /// Of this PC and this user.
    pub fn new() -> Self {
        let of = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let mut others: Vec<String> =
            ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData", "PUBLIC", "OneDrive"]
                .into_iter()
                .chain(["USERPROFILE", "APPDATA", "LOCALAPPDATA"])
                .filter_map(of)
                .collect();
        if let Some(local) = of("LOCALAPPDATA") {
            others.push(format!("{local}Low"));
            others.push(format!("{local}\\Temp"));
        }
        // The folder with all of these is needed too, as is everything on the way to any of them.
        Self { windows: of("SystemRoot"), others }
    }

    /// Of a PC with nothing out of the ordinary.
    pub fn usual(user: &str) -> Self {
        let home = format!("C:\\Users\\{user}");
        let mut others: Vec<String> =
            ["C:\\Program Files", "C:\\Program Files (x86)", "C:\\ProgramData", "C:\\Users\\Public"]
                .map(str::to_owned)
                .into();
        for inside in ["Local", "Local\\Temp", "LocalLow", "Roaming"] {
            others.push(format!("{home}\\AppData\\{inside}"));
        }
        Self { windows: Some("C:\\Windows".into()), others }
    }
}

const NEEDED: &str = "Windows and your programs need this folder.";
const START: &str = "Windows needs it to start.";

/// Directly on a drive.
const TOP: [(&str, &str); 14] = [
    ("System Volume Information", "Windows keeps restore points and its own data about the drive there."),
    ("pagefile.sys", "Windows uses it as additional memory."),
    ("swapfile.sys", "Windows uses it as additional memory."),
    ("hiberfil.sys", "Windows needs it to hibernate. It goes away if hibernation is turned off."),
    ("DumpStack.log", "Windows uses it."),
    ("DumpStack.log.tmp", "Windows uses it."),
    ("bootmgr", START),
    ("BOOTNXT", START),
    ("Boot", START),
    ("EFI", START),
    ("Recovery", "Windows needs it to repair itself."),
    ("Users", NEEDED),
    ("Documents and Settings", NEEDED),
    ("Config.Msi", "Windows uses it to install programs."),
];

/// Why something must stay, if so.
pub fn reason(path: &[u16], known: &Known) -> Option<&'static str> {
    // Paths on Windows never start like this, not even those in a network.
    if path.first() == Some(&u16::from(b'/')) {
        return mac::reason(&String::from_utf16_lossy(path));
    }
    let lower = |name: &[u16]| String::from_utf16_lossy(name).to_lowercase();
    let whole = |path: &[u16]| {
        let (root, names) = split(path);
        let mut all = vec![lower(root)];
        all.extend(names.into_iter().map(lower));
        all
    };
    let path = whole(path);
    let [_, names @ ..] = &path[..] else { return None };
    let Some(top) = names.first() else { return Some("This is the whole drive.") };
    if top == "$recycle.bin" {
        return Some(if names.len() > 2 {
            "It is in the Recycle Bin already."
        } else {
            "This is the Recycle Bin."
        });
    }
    if let Some((_, why)) = TOP.iter().find(|(name, _)| name.to_lowercase() == *top)
        && (names.len() == 1 || top != "users" && top != "documents and settings")
    {
        return Some(why);
    }
    let parts = |known: &String| whole(&known.encode_utf16().collect::<Vec<_>>());
    if let Some(windows) = known.windows.as_ref().map(parts) {
        if path.starts_with(&windows) {
            return Some("This belongs to Windows.");
        }
        if windows.starts_with(&path) {
            return Some(NEEDED);
        }
    }
    known.others.iter().any(|k| parts(k).starts_with(&path)).then_some(NEEDED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_windows_needs_stays() {
        let known = Known::usual("Anna");
        let why = |path: &str| reason(&path.encode_utf16().collect::<Vec<_>>(), &known);
        for path in [
            "C:",
            "C:\\",
            "C:\\Windows",
            "c:\\WINDOWS\\Temp\\a.log",
            "C:\\Program Files",
            "C:\\Program Files (x86)",
            "C:\\ProgramData",
            "C:\\Users",
            "D:\\Users",
            "C:\\Users\\Anna",
            "C:\\Users\\Anna\\AppData",
            "C:\\Users\\Anna\\AppData\\Local",
            "C:\\Users\\Public",
            "C:\\pagefile.sys",
            "D:\\PageFile.sys",
            "C:\\$Recycle.Bin",
            "C:\\$Recycle.Bin\\S-1-5-21",
            "C:\\$Recycle.Bin\\S-1-5-21\\$RABC.mp4",
            "D:\\System Volume Information\\tracking.log",
            "C:\\Recovery\\WindowsRE\\Winre.wim",
        ] {
            assert!(why(path).is_some(), "{path}");
        }
        for path in [
            "C:\\Windows.old",
            "C:\\Program Files\\Virtual Machine Images",
            "C:\\ProgramData\\Package Cache",
            "C:\\Users\\Anna\\Videos",
            "C:\\Users\\Anna\\AppData\\Local\\Temp\\a.tmp",
            "C:\\Users\\Someone else",
            "C:\\Games\\Boot",
            "C:\\Games\\pagefile.sys",
            "D:\\Windows",
            "\\\\server\\share\\film.mp4",
        ] {
            assert_eq!(why(path), None, "{path}");
        }
        assert!(why("C:\\Windows\\explorer.exe").unwrap().contains("belongs to Windows"));
        assert!(why("C:\\$Recycle.Bin\\S-1-5-21\\$RABC.mp4").unwrap().contains("already"));
    }

    #[test]
    fn everything_on_the_way_to_windows_stays() {
        let known =
            Known { windows: Some("D:\\Systems\\Windows".into()), others: vec!["E:\\Home\\Anna".into()] };
        let why = |path: &str| reason(&path.encode_utf16().collect::<Vec<_>>(), &known);
        assert!(why("D:\\Systems").is_some() && why("E:\\home").is_some());
        assert!(why("D:\\Systems\\Tools").is_none() && why("E:\\Home\\Anna\\a").is_none());
    }
}
