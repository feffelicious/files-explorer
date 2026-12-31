//! Keeps what was found on each drive, to show it at once the next time.
//!
//! That includes the names of all files, also those of other users. So the files
//! are where only this user can read them, and the user can turn this off.

use crate::date::{day, filetime};
use crate::kinds::COUNT;
use fx_index::{NONE, Tree, store};
use fx_volume::drives::Volume;
use fx_volume::journal::Position;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, SystemTime};

/// Changes with the meaning of the numbers below, for example if a file type is added.
const VERSION: u64 = 1;
const NUMBERS: usize = 9 + COUNT;
const EXTENSION: &str = "index";
/// If this is in the folder, nothing else will be.
const OFF: &str = "off";
/// Drives that were not looked at for so long are forgotten.
const KEPT: Duration = Duration::from_secs(180 * 24 * 3600);
/// How a drive was at an earlier time. Two of those can be compared.
const PAST: &str = "past";
/// What takes up less is left out there. It still counts in its folder.
pub const LEAST: u64 = 1 << 20;
/// For so many days, one of each day is kept. Then one of each week, for so
/// many days, and after that one of each month.
const DAILY: u64 = 8;
const WEEKLY: u64 = 60;
const MONTHLY: u64 = 400;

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

/// Counts the changes to what is known of earlier times.
static CHANGES: AtomicU32 = AtomicU32::new(0);

/// Not the same as before if there may be other times to compare with.
pub fn changes() -> u32 {
    CHANGES.load(Relaxed)
}

/// How a drive was at one time.
#[derive(Debug, Clone, PartialEq)]
pub struct Moment {
    /// As a FILETIME.
    pub time: u64,
    /// What everything added up to.
    pub bytes: u64,
    from: Source,
}

#[derive(Debug, Clone, PartialEq)]
enum Source {
    File(PathBuf),
    /// How the made-up drive is now, and how many days ago this was.
    MadeUp(Arc<Tree>, u64),
}

impl Moment {
    /// Everything from [`LEAST`] bytes on.
    pub fn load(&self) -> io::Result<Tree> {
        match &self.from {
            Source::File(path) => Ok(store::load(path)?.0),
            Source::MadeUp(now, days) => Ok(crate::synthetic::past(now, *days)),
        }
    }

    /// The past of the made-up drive.
    pub fn made_up(now: &Tree) -> Vec<Self> {
        let now = Arc::new(now.without_small(LEAST));
        let made_up = |days| {
            let then = crate::synthetic::past(&now, days);
            Self {
                // At 19:20.
                time: crate::synthetic::NOW - days * 864_000_000_000 + 1160 * 600_000_000,
                bytes: then.allocated[then.root as usize],
                from: Source::MadeUp(now.clone(), days),
            }
        };
        [172, 141, 110, 79, 58, 51, 44, 37, 30, 23, 16, 9, 7, 6, 5, 4, 3, 2, 1].map(made_up).into()
    }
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
        #[cfg(target_os = "macos")]
        let folder = PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support");
        #[cfg(not(target_os = "macos"))]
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
            (extension == EXTENSION || extension == PAST || extension == "new")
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
            let is = |kind| path.extension().is_some_and(|e| e == kind);
            if age > KEPT && !is(PAST) || is("new") && age > Duration::from_secs(3600) {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(())
    }

    /// The times at which it is known how a drive was, the first one first.
    pub fn moments(&self, serial: u32, capacity: u64) -> Vec<Moment> {
        let start = format!("{serial:08X}-");
        let known = |(path, _): (PathBuf, _)| {
            let name = path.file_stem()?.to_str()?;
            (name.starts_with(&start) && path.extension()? == PAST).then_some(())?;
            let about = About::read(&store::note(&path).ok()?)?;
            let bytes = about.by_kind.iter().sum();
            let same = (about.serial, about.capacity) == (serial, capacity);
            same.then(|| Moment { time: filetime(about.as_of), bytes, from: Source::File(path) })
        };
        let mut all: Vec<Moment> = self.files().into_iter().flatten().filter_map(known).collect();
        all.sort_by_key(|m| m.time);
        all
    }

    /// Keeps how a drive was, to compare it with later. Older ones make room.
    pub fn remember(&self, about: &About, tree: &Tree) -> io::Result<()> {
        if !self.is_on() || tree.root == NONE {
            return Ok(());
        }
        let time = filetime(about.as_of);
        let path = self.0.join(format!("{:08X}-{time}.{PAST}", about.serial));
        if path.exists() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.0)?;
        store::save(&path, &about.write(), &tree.without_small(LEAST))?;
        if !self.is_on() {
            return std::fs::remove_file(path);
        }
        let all = self.moments(about.serial, about.capacity);
        let days: Vec<u64> = all.iter().map(|m| day(m.time)).collect();
        for (moment, stays) in all.iter().zip(to_keep(&days)) {
            if let Source::File(path) = &moment.from
                && !stays
            {
                let _ = std::fs::remove_file(path);
            }
        }
        CHANGES.fetch_add(1, Relaxed);
        Ok(())
    }

    /// The same, but not more than once a day.
    pub fn remember_today(&self, about: &About, tree: &Tree) -> io::Result<()> {
        let last = self.moments(about.serial, about.capacity).pop();
        if last.is_some_and(|m| day(m.time) >= day(filetime(about.as_of))) {
            return Ok(());
        }
        self.remember(about, tree)
    }
}

/// Which of these days stay, going by the last one. They come in order.
fn to_keep(days: &[u64]) -> Vec<bool> {
    let last = days.last().copied().unwrap_or(0);
    // One part of time that only one of them can stay for. Those further back
    // are longer, and do not depend on what day it is now.
    let part = |day: u64| match last - day.min(last) {
        0..DAILY => Some((0, day)),
        DAILY..WEEKLY => Some((1, day / 7)),
        WEEKLY..MONTHLY => Some((2, day / 30)),
        _ => None,
    };
    let stays = |i: usize| {
        let this = part(days[i]);
        let same = |other: Option<&u64>| other.is_some_and(|&d| part(d) == this);
        // The last one of a day, but the first one of a week. As the days move
        // on, that is still there when the next one would take its place.
        let next = days.get(i + 1);
        match this {
            None => false,
            Some((0, _)) => !same(next),
            Some(_) => {
                let before = days[..i].iter().rfind(|&&d| d != days[i]);
                !same(before) && next != Some(&days[i])
            }
        }
    };
    (0..days.len()).map(stays).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_past_thins_out() {
        // Once a day for three years, and twice on some days.
        let mut days = Vec::new();
        for today in 150_000..151_000_u64 {
            days.push(today);
            if today % 3 == 0 {
                days.push(today);
            }
            let stay = to_keep(&days);
            let mut stay = stay.iter();
            days.retain(|_| *stay.next().unwrap());
            assert!(days.is_sorted() && days.last() == Some(&today));
            let age = |d: &u64| today - d;
            assert_eq!(days.iter().filter(|d| age(d) < DAILY).count() as u64, DAILY.min(today - 149_999));
            assert!(days.len() < 30, "{}", days.len());
            // There is always one from about any time ago.
            for (ago, near) in [(7, 1), (30, 7), (180, 30), (365, 31)] {
                let found = days.iter().any(|d| age(d).abs_diff(ago) <= near);
                assert!(found || today - 150_000 < ago, "{ago} days before {today}: {days:?}");
            }
        }
        assert_eq!(to_keep(&[5, 5, 5]), [false, false, true]);
        assert!(to_keep(&[]).is_empty());
        assert_eq!(to_keep(&[1, 1000]), [false, true]);
    }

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

        // How it was on two days, and twice on the second of them.
        let later =
            |hours: u64| About { as_of: about.as_of + Duration::from_secs(hours * 3600), ..about.clone() };
        for hours in [0, 24, 25] {
            store.remember(&later(hours), &disk.tree).unwrap();
        }
        store.remember_today(&later(26), &disk.tree).unwrap();
        let known = store.moments(about.serial, about.capacity);
        let times: Vec<u64> = known.iter().map(|m| m.time).collect();
        assert_eq!(times, [0, 25].map(|h| filetime(later(h).as_of)));
        assert_eq!(known[0].bytes, about.by_kind.iter().sum::<u64>());
        let past = known[0].load().unwrap();
        assert!(past == disk.tree.without_small(LEAST) && past.len() > 100);
        assert!(store.moments(about.serial, about.capacity - 1).is_empty());
        assert!(store.moments(about.serial - 1, about.capacity).is_empty());
        store.remember_today(&later(48), &disk.tree).unwrap();
        assert_eq!(store.moments(about.serial, about.capacity).len(), 3);

        std::fs::write(folder.join("something else.txt"), "").unwrap();
        store.turn(false).unwrap();
        assert!(!store.is_on() && store.bytes() == 0);
        store.save(&about, &disk.tree).unwrap();
        store.remember(&about, &disk.tree).unwrap();
        assert!(store.moments(about.serial, about.capacity).is_empty());
        assert!(store.about(&volume(0xAB_CDEF, 1 << 40)).is_none());
        store.turn(true).unwrap();
        assert!(store.is_on() && folder.join("something else.txt").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
