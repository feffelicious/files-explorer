//! File types, as the user thinks of them.

pub const COUNT: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Program,
    Video,
    Media,
    Document,
    Archive,
    Game,
    Other,
}

pub const ALL: [Kind; COUNT] =
    [Kind::Video, Kind::Media, Kind::Document, Kind::Archive, Kind::Program, Kind::Game, Kind::Other];

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Program => "Programs",
            Kind::Video => "Video",
            Kind::Media => "Pictures and audio",
            Kind::Document => "Documents and code",
            Kind::Archive => "Archives and disk images",
            Kind::Game => "Game data",
            Kind::Other => "Other",
        }
    }

    pub fn from_index(i: u8) -> Self {
        *[Kind::Program, Kind::Video, Kind::Media, Kind::Document, Kind::Archive, Kind::Game, Kind::Other]
            .get(usize::from(i))
            .unwrap_or(&Kind::Other)
    }

    /// What files of no known type are, if they are in a folder with this name.
    /// `top` tells whether it is directly on the drive.
    pub fn of_place(name: &[u8], top: bool) -> Option<Self> {
        let is = |names: &[&[u8]]| names.iter().any(|n| n.eq_ignore_ascii_case(name));
        if top && is(&[b"Windows", b"Program Files", b"Program Files (x86)"]) {
            return Some(Kind::Program);
        }
        #[cfg(target_os = "macos")]
        if let Some(kind) = crate::mac::kind_of_place(name, top) {
            return Some(kind);
        }
        let games: [&[u8]; 8] = [
            b"steamapps",
            b"Epic Games",
            b"XboxGames",
            b"GOG Games",
            b"Riot Games",
            b"EA Games",
            b"Origin Games",
            b"Ubisoft Game Launcher",
        ];
        if is(&games) {
            return Some(Kind::Game);
        }
        is(&[b"node_modules", b".git", b"site-packages", b".cargo"]).then_some(Kind::Document)
    }

    /// Goes by the file name's extension.
    pub fn of(name: &[u8]) -> Self {
        // Memory that Windows keeps on disk, not drivers.
        if name.ends_with(b"file.sys") || name.ends_with(b"fil.sys") {
            return Kind::Other;
        }
        let Some(dot) = name.iter().rposition(|&b| b == b'.') else { return Kind::Other };
        let ext = &name[dot + 1..];
        let mut low = [0u8; 8];
        let Some(low) = low.get_mut(..ext.len()) else { return Kind::Other };
        low.copy_from_slice(ext);
        low.make_ascii_lowercase();
        #[cfg(target_os = "macos")]
        if let Some(kind) = crate::mac::kind_of(low) {
            return kind;
        }
        match &*low {
            b"mp4" | b"mkv" | b"mov" | b"avi" | b"wmv" | b"webm" | b"m4v" | b"mts" | b"ts" => Kind::Video,
            b"jpg" | b"jpeg" | b"png" | b"gif" | b"webp" | b"heic" | b"raw" | b"arw" | b"cr3" | b"nef"
            | b"dng" | b"psd" | b"bmp" | b"tif" | b"tiff" | b"svg" | b"ico" | b"mp3" | b"flac" | b"wav"
            | b"m4a" | b"ogg" | b"aac" => Kind::Media,
            b"pdf" | b"doc" | b"docx" | b"xls" | b"xlsx" | b"ppt" | b"pptx" | b"txt" | b"md" | b"csv"
            | b"rtf" | b"js" | b"json" | b"html" | b"css" | b"py" | b"rs" | b"c" | b"h" | b"cpp" | b"cs"
            | b"java" | b"go" | b"xml" | b"yml" | b"yaml" | b"toml" | b"map" | b"tsx" | b"jsx" => {
                Kind::Document
            }
            b"zip" | b"7z" | b"rar" | b"gz" | b"xz" | b"zst" | b"tar" | b"iso" | b"img" | b"vhd"
            | b"vhdx" | b"vmdk" | b"cab" | b"wim" | b"esd" => Kind::Archive,
            b"exe" | b"dll" | b"sys" | b"msi" | b"msix" | b"ocx" | b"mui" | b"drv" | b"lib" | b"pdb"
            | b"node" | b"cat" | b"manifest" => Kind::Program,
            b"pak" | b"uasset" | b"ucas" | b"utoc" | b"bundle" | b"assets" | b"vpk" | b"bsa" | b"wad"
            | b"forge" | b"rpf" | b"client" | b"sdfdata" | b"sdftoc" | b"unity3d" | b"ress" | b"resource"
            | b"pck" | b"psarc" | b"xpak" | b"bdt" | b"cas" | b"big" | b"arc" | b"gcf" | b"wem" | b"bnk" => {
                Kind::Game
            }
            _ => Kind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_decides() {
        assert_eq!(Kind::of(b"Holiday.MP4"), Kind::Video);
        assert_eq!(Kind::of(b"archive.tar.gz"), Kind::Archive);
        assert_eq!(Kind::of(b"Map22.wad.client"), Kind::Game);
        assert_eq!(Kind::of(b"level.unity3d"), Kind::Game);
        assert_eq!(Kind::of(b"disk.sys"), Kind::Program);
        for other in
            [&b"pagefile.sys"[..], b"hiberfil.sys", b"no extension", b"", b".", b"x.averylongextension"]
        {
            assert_eq!(Kind::of(other), Kind::Other);
        }
        assert_eq!(Kind::of_place(b"SteamApps", false), Some(Kind::Game));
        assert_eq!(Kind::of_place(b"windows", true), Some(Kind::Program));
        assert_eq!(Kind::of_place(b"windows", false), None);
        for k in ALL {
            assert_eq!(Kind::from_index(k as u8), k);
        }
    }
}
