//! The same for a Mac. Goes by names only, so it can be tested anywhere.

const NEEDED: &str = "macOS and your programs need this folder.";
const SYSTEM: &str = "This belongs to macOS.";
const LIBRARY: &str = "Programs keep their data there. What is inside it can go.";
const BIN: &str = "It is in the Trash already.";

/// Folders of a user that are always there.
const OF_USER: [&str; 8] =
    ["desktop", "documents", "downloads", "library", "movies", "music", "pictures", "public"];

/// In the library of a user, but not needed by anything else.
const OWN_THING: [&str; 2] = ["developer", "android"];

/// Folders that Finder shows as one thing, and what they are. What is inside
/// belongs together, and one piece less can damage all of it.
const WHOLES: [(&str, &str); 11] = [
    (".photoslibrary", "It is part of a photo library. Remove it in Photos."),
    (".musiclibrary", "It is part of a music library. Remove it in Music."),
    (".tvlibrary", "It is part of a library of films. Remove it in TV."),
    (".imovielibrary", "It is part of a library of iMovie. Remove it there."),
    (".fcpbundle", "It is part of a library of Final Cut Pro. Remove it there."),
    (".sparsebundle", "It is part of a disk image."),
    (".backupbundle", "It is part of a backup of Time Machine."),
    (".backup", "It is part of a backup of Time Machine."),
    (".app", "It is part of a program. The program can go as a whole."),
    (".framework", "It is part of a program."),
    (".pvm", "It is part of a virtual machine."),
];

/// Kept by macOS on every disk.
const ON_DISKS: [&str; 6] = [
    ".spotlight-v100",
    ".fseventsd",
    ".documentrevisions-v100",
    ".temporaryitems",
    ".timemachine",
    "backups.backupdb",
];

/// Why something must stay, if so. The path begins with `/`.
pub fn reason(path: &str) -> Option<&'static str> {
    let path = path.to_lowercase();
    let names: Vec<&str> = path.split('/').filter(|n| !n.is_empty()).collect();
    // What is in the other part of the startup disk belongs to the same places.
    let names = match &names[..] {
        ["system", "volumes", "data", rest @ ..] if !rest.is_empty() => rest,
        all => all,
    };
    let bin = names.iter().position(|n| *n == ".trash" || *n == ".trashes");
    if let Some(at) = bin {
        // On other disks, each user has a folder in there.
        let own = usize::from(names[at] == ".trashes");
        return Some(if names.len() > at + 1 + own { BIN } else { "This is the Trash." });
    }
    let inside = names.split_last().map_or(&[][..], |(_, above)| above);
    let whole = |name: &&str| WHOLES.iter().find(|(end, _)| name.len() > end.len() && name.ends_with(end));
    let by_place = match names {
        [] | ["volumes", _] => Some("This is the whole disk."),
        ["volumes", _, top, ..] if ON_DISKS.contains(top) => Some(SYSTEM),
        ["applications" | "library" | "users" | "volumes" | "opt" | "private"] => Some(NEEDED),
        ["applications", "utilities"] | ["users", "shared"] | ["usr", "local"] => Some(NEEDED),
        ["library", _] => Some(LIBRARY),
        ["users", _] => Some("This is everything that a user has."),
        ["users", _, folder] if OF_USER.contains(folder) => Some(NEEDED),
        ["users", _, "library", folder] if !OWN_THING.contains(folder) => Some(LIBRARY),
        ["applications" | "library" | "users" | "volumes" | "opt", ..] | ["usr", "local", _, ..] => None,
        // Where programs put temporary files.
        ["private", "tmp", _, ..] | ["private", "var", "tmp", _, ..] => None,
        ["private", "var", "folders", _, _, _, _, ..] => None,
        [
            "system"
            | "usr"
            | "bin"
            | "sbin"
            | "dev"
            | "etc"
            | "tmp"
            | "var"
            | "home"
            | "cores"
            | "private"
            | "mobilesoftwareupdate",
            ..,
        ] => Some(SYSTEM),
        // The rest at the top is hidden, and from macOS. Anything else only an administrator can make.
        [top, ..] if top.starts_with('.') => Some(SYSTEM),
        _ => None,
    };
    by_place.or_else(|| inside.iter().find_map(whole).map(|(_, why)| *why))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_macos_needs_stays() {
        for path in [
            "/",
            "/System",
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Volumes/Data",
            "/System/Volumes/Data/Users",
            "/System/Volumes/Data/.Spotlight-V100/Store-V2",
            "/Applications",
            "/Applications/Utilities",
            "/Library",
            "/Library/Application Support",
            "/Users",
            "/Users/anna",
            "/Users/anna/Library",
            "/Users/Anna/Documents",
            "/Users/anna/Library/Caches",
            "/Users/anna/Library/Containers",
            "/Users/anna/.Trash",
            "/Users/anna/.Trash/film.mp4",
            "/Users/anna/Pictures/Photos Library.photoslibrary/originals/1/a.heic",
            "/Applications/Notes.app/Contents/MacOS/Notes",
            "/Volumes",
            "/Volumes/Stick",
            "/Volumes/Stick/.Trashes",
            "/Volumes/Stick/.Trashes/501/film.mp4",
            "/Volumes/Stick/.fseventsd",
            "/Volumes/Backup/Backups.backupdb/Mac",
            "/private",
            "/private/var/vm/sleepimage",
            "/private/var/folders/ab/cdef",
            "/usr/bin/ssh",
            "/usr/local",
            "/bin/ls",
            "/.vol",
        ] {
            assert!(reason(path).is_some(), "{path}");
        }
        for path in [
            "/Applications/Orbit Freight.app",
            "/Library/Caches/something",
            "/Users/Shared/film.mp4",
            "/Users/anna/film.mp4",
            "/Users/anna/Documents/Library",
            "/Users/anna/Movies/2024",
            "/Users/anna/Pictures/Photos Library.photoslibrary",
            "/Users/anna/Library/Caches/something",
            "/Users/anna/Library/Developer",
            "/Users/anna/.cargo",
            "/System/Volumes/Data/Users/anna/film.mp4",
            "/Volumes/Stick/System/a",
            "/private/var/folders/ab/cdef/T/a.tmp",
            "/private/tmp/a",
            "/usr/local/bin",
            "/opt/homebrew",
        ] {
            assert_eq!(reason(path), None, "{path}");
        }
        assert!(reason("/System/a").unwrap().contains("macOS"));
        assert!(reason("/Users/anna/.Trash").unwrap().contains("This is"));
        assert!(reason("/Users/anna/.Trash/a").unwrap().contains("already"));
        assert!(reason("/Volumes/Stick/.Trashes/501").unwrap().contains("This is"));
    }
}
