//! Keeps what was found on each drive, to show it at once the next time.
//!
//! That includes the names of all files, also those of other users. So the files
//! are where only this user can read them, and the user can turn this off.

use crate::kinds::COUNT;
use fx_index::{NONE, Tree, store};
use fx_volume::drives::Volume;
use fx_volume::journal::Position;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Changes with the meaning of the numbers below, for example if a file type is added.
const VERSION: u64 = 1;
const NUMBERS: usize = 9 + COUNT;
const EXTENSION: &str = "index";
/// If this is in the folder, nothing else will be.
const OFF: &str = "off";
/// Drives that were not looked at for so long are forgotten.
const KEPT: Duration = Duration::from_secs(180 * 24 * 3600);

/// What can be known without reading all of it.
#[derive(Debug, Clone, PartialEq)]
pub struct About {
    /// Tells drives apart.
    pub serial: u32,
    pub capacity: u64,
    /// From where the drive has to be followed.
    pub position: Position,
    /// When it was like this.
    pub as_of: SystemTime,
    /// When all of the drive was read.
    pub scanned: SystemTime,
    /// Bytes in use according to Windows, but not by any file.
    pub unaccounted: i64,
    /// What there is of each type.
    pub by_kind: [u64; COUNT],
}

impl About {
    fn write(&self) -> Vec<u8> {
        let seconds = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
        let mut numbers = vec![
            VERSION,
            COUNT as u64,
            self.serial.into(),
            self.capacity,
            self.position.journal,
            self.position.next,
            seconds(self.as_of),
            seconds(self.scanned),
            self.unaccounted.cast_unsigned(),
        ];
        numbers.extend(self.by_kind);
        numbers.into_iter().flat_map(u64::to_le_bytes).collect()
    }

    fn read(bytes: &[u8]) -> Option<Self> {
        let (numbers, rest) = bytes.as_chunks::<8>();
        let numbers: Vec<u64> = numbers.iter().map(|n| u64::from_le_bytes(*n)).collect();
        let numbers: [u64; NUMBERS] = numbers.try_into().ok().filter(|_| rest.is_empty())?;
        let [version, kinds, serial, capacity, journal, next, as_of, scanned, unaccounted, by_kind @ ..] =
            numbers;
        let time = |seconds| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds));
        (version == VERSION && kinds == COUNT as u64).then_some(())?;
        Some(Self {
            serial: serial.try_into().ok()?,
            capacity,
            position: Position { journal, next },
            as_of: time(as_of)?,
            scanned: time(scanned)?,
            unaccounted: unaccounted.cast_signed(),
            by_kind,
        })
    }
}

/// The folder that everything is kept in.
#[derive(Debug, Clone)]
pub struct Store(PathBuf);

impl Store {
    /// Nothing if Windows does not say where such a folder should be.
    pub fn new() -> Option<Self> {
        let folder = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        folder.is_absolute().then(|| Self(folder.join("Files Explorer")))
    }

    pub fn folder(&self) -> &Path {
        &self.0
    }

    pub fn is_on(&self) -> bool {
        !self.0.join(OFF).exists()
    }

    /// Turning it off also deletes what is there.
    pub fn turn(&self, on: bool) -> io::Result<()> {
        if on {
            return std::fs::remove_file(self.0.join(OFF));
        }
        std::fs::create_dir_all(&self.0)?;
        std::fs::write(self.0.join(OFF), "")?;
        self.files()?.try_for_each(|(path, _)| std::fs::remove_file(path))
    }

    /// Bytes that all of it takes up.
    pub fn bytes(&self) -> u64 {
        self.files().map_or(0, |files| files.map(|(_, about)| about.len()).sum())
    }

    /// Its own files, also those that were not completed.
    fn files(&self) -> io::Result<impl Iterator<Item = (PathBuf, std::fs::Metadata)>> {
        let own = |e: std::fs::DirEntry| {
            let path = e.path();
            let extension = path.extension()?;
            (extension == EXTENSION || extension == "new")
                .then(|| Some((path.clone(), e.metadata().ok()?)))?
        };
        Ok(std::fs::read_dir(&self.0)?.flatten().filter_map(own))
    }

    fn path(&self, serial: u32) -> PathBuf {
        self.0.join(format!("{serial:08X}.{EXTENSION}"))
    }

    /// What is known about a drive.
    pub fn about(&self, volume: &Volume) -> Option<About> {
        let about = About::read(&store::note(&self.path(volume.serial)).ok()?)?;
        // Two drives can have the same number if one is a copy of the other.
        (about.serial == volume.serial && about.capacity == volume.capacity).then_some(about)
    }

    pub fn load(&self, volume: &Volume) -> Option<(Tree, About)> {
        self.about(volume)?;
        let (tree, note) = store::load(&self.path(volume.serial)).ok()?;
        let about = About::read(&note)?;
        (!tree.is_empty() && tree.root != NONE).then_some((tree, about))
    }

    pub fn save(&self, about: &About, tree: &Tree) -> io::Result<()> {
        if !self.is_on() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.0)?;
        store::save(&self.path(about.serial), &about.write(), tree)?;
        // It may have been turned off just now.
        if !self.is_on() {
            return std::fs::remove_file(self.path(about.serial));
        }
        for (path, old) in self.files()? {
            let age = old.modified().ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
            let unfinished = path.extension().is_some_and(|e| e == "new");
            if age > KEPT || unfinished && age > Duration::from_secs(3600) {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drives_are_remembered_until_it_is_turned_off() {
        let folder = std::env::temp_dir().join(format!("fx-stored-{}", std::process::id()));
        let store = Store(folder.clone());
        let volume = |serial, capacity| Volume {
            label: String::new(),
            file_system: "NTFS".into(),
            serial,
            capacity,
            free: 0,
        };
        let time = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let about = About {
            serial: 0xAB_CDEF,
            capacity: 1 << 40,
            position: Position { journal: 7, next: 12345 },
            as_of: time(2_000_000),
            scanned: time(1_000_000),
            unaccounted: -5,
            by_kind: std::array::from_fn(|i| i as u64),
        };
        assert!(store.is_on() && store.about(&volume(0xAB_CDEF, 1 << 40)).is_none());
        let disk = crate::synthetic::disk(2_000);
        store.save(&about, &disk.tree).unwrap();
        assert_eq!(store.about(&volume(0xAB_CDEF, 1 << 40)).as_ref(), Some(&about));
        assert!(
            store.load(&volume(0xAB_CDEF, 1 << 40)).unwrap()
                == (crate::synthetic::tree(2_000), about.clone())
        );
        assert!(store.load(&volume(0xAB_CDEF, 1 << 39)).is_none());
        assert!(store.load(&volume(0xAB_CDEE, 1 << 40)).is_none());
        assert!(store.bytes() > 10_000);

        std::fs::write(folder.join("something else.txt"), "").unwrap();
        store.turn(false).unwrap();
        assert!(!store.is_on() && store.bytes() == 0);
        store.save(&about, &disk.tree).unwrap();
        assert!(store.about(&volume(0xAB_CDEF, 1 << 40)).is_none());
        store.turn(true).unwrap();
        assert!(store.is_on() && folder.join("something else.txt").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
