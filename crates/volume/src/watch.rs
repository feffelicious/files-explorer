//! Follows a folder without administrator rights, on any file system. Windows
//! tells what changes in it, by path. The folders where that is are listed again.
//!
//! It has to listen before the walk begins, so that nothing is missed in between.

use crate::walk::{Known, Lister, child, real_path, size_on_disk};
use fx_ntfs::{FileEntry, Heard, Seen, push_name, wide_name};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

mod rounds;

pub use rounds::{Rounds, look};

/// A change is rarely alone, so it is worth waiting for others.
const SETTLE: Duration = Duration::from_millis(50);
/// Looking again and again takes at most so much of the time ...
const REST: u32 = 5;
/// ... and at least so long lies in between.
const PAUSE: Duration = Duration::from_millis(200);

/// Hears what changes in a folder, from when it is made.
pub struct Watch {
    shared: Arc<Shared>,
    /// Ends the listening.
    #[cfg(windows)]
    _ear: crate::win::watch::Ear,
    #[cfg(target_os = "macos")]
    _ear: crate::mac::watch::Ear,
}

#[derive(Default)]
struct State {
    /// Someone waits for an answer.
    asked: bool,
    stopped: bool,
    /// Why nothing can be heard any more.
    end: Option<io::Error>,
}

#[derive(Default)]
pub(crate) struct Shared {
    rounds: Mutex<Rounds>,
    state: Mutex<State>,
    news: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
impl Shared {
    pub fn hear(&self, all: impl IntoIterator<Item = Heard>) {
        let mut rounds = lock(&self.rounds);
        all.into_iter().for_each(|heard| rounds.hear(heard));
        drop(rounds);
        self.tell(|_| {});
    }

    /// Something has changed in a folder or in those in it, but nobody knows where.
    #[cfg(target_os = "macos")]
    pub fn hear_all(&self, folder: Vec<u8>) {
        lock(&self.rounds).ask(folder, true, false);
        self.tell(|_| {});
    }

    pub fn end(&self, why: io::Error) {
        self.tell(|state| state.end = Some(why));
    }

    /// Changes the state and wakes whoever waits for that.
    fn tell(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        self.news.notify_all();
    }
}

impl Watch {
    /// Fails for places where Windows does not tell, or not reliably.
    #[cfg(windows)]
    pub fn start(folder: &Path) -> io::Result<Self> {
        let shared = Arc::<Shared>::default();
        Ok(Self { _ear: crate::win::watch::Ear::open(folder, shared.clone())?, shared })
    }

    #[cfg(target_os = "macos")]
    pub fn start(folder: &Path) -> io::Result<Self> {
        let shared = Arc::<Shared>::default();
        Ok(Self { _ear: crate::mac::watch::Ear::open(folder, shared.clone())?, shared })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn start(_: &Path) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Goes on from what a walk has found.
    pub fn follow(self, known: Known) -> Follower {
        let Known { root, volume, numbers } = known;
        let lister = Lister::new(&volume);
        let looker = Looker { root, lister, numbers, asked: HashMap::new() };
        Follower {
            watch: Arc::new(self),
            looker,
            first: true,
            spent: Duration::ZERO,
            rest_until: Instant::now(),
        }
    }
}

/// Tells what is in the folders that have changed.
pub struct Follower {
    watch: Arc<Watch>,
    looker: Looker,
    first: bool,
    /// How long looking took since the last rest.
    spent: Duration,
    rest_until: Instant,
}

/// Asks a [`Follower`] on another thread, or stops it.
#[derive(Clone)]
pub struct Remote(Arc<Watch>);

impl Remote {
    /// `path` is as in [`fx_ntfs::SeenFolder`].
    pub fn ask(&self, path: Vec<u8>, deep: bool, again: bool) {
        lock(&self.0.shared.rounds).ask(path, deep, again);
        self.0.shared.tell(|state| state.asked = true);
    }

    pub fn stop(&self) {
        self.0.shared.tell(|state| state.stopped = true);
    }
}

impl Follower {
    pub fn remote(&self) -> Remote {
        Remote(self.watch.clone())
    }

    /// Waits until something has changed, and looks at it. The first time it
    /// does not wait. Fails when stopped, and once nothing can be heard any more.
    pub fn read(&mut self) -> io::Result<Seen> {
        let names_agree = cfg!(target_os = "macos");
        let mut seen = Seen { next: self.looker.numbers.next(), names_agree, ..Seen::default() };
        while seen.folders.is_empty() {
            self.wait()?;
            let start = Instant::now();
            look(&self.watch.shared.rounds, |path, seen| self.looker.list(path, seen), &mut seen)?;
            self.spent += start.elapsed();
            if !lock(&self.watch.shared.rounds).is_under_way() {
                let spent = std::mem::take(&mut self.spent);
                self.rest_until = Instant::now() + (spent * (REST - 1)).max(PAUSE);
            }
            if std::mem::take(&mut self.first) {
                break;
            }
        }
        Ok(seen)
    }

    /// Until it is time to look.
    fn wait(&self) -> io::Result<()> {
        let shared = &self.watch.shared;
        let mut state = lock(&shared.state);
        let mut settled = None;
        loop {
            if state.stopped {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if let Some(why) = state.end.take() {
                return Err(why);
            }
            if self.first || std::mem::take(&mut state.asked) || lock(&shared.rounds).is_under_way() {
                return Ok(());
            }
            state = if lock(&shared.rounds).is_empty() {
                shared.news.wait(state).unwrap_or_else(PoisonError::into_inner)
            } else {
                let until = *settled.get_or_insert_with(|| self.rest_until.max(Instant::now() + SETTLE));
                let Some(rest) = until.checked_duration_since(Instant::now()).filter(|r| !r.is_zero()) else {
                    return Ok(());
                };
                shared.news.wait_timeout(state, rest).unwrap_or_else(PoisonError::into_inner).0
            };
        }
    }
}

/// Lists single folders.
struct Looker {
    root: PathBuf,
    lister: Lister,
    numbers: crate::walk::Numbers,
    /// Files whose size on disk had to be asked for, and for which size and date that was.
    asked: HashMap<u32, (u64, u64, u64)>,
}

impl Looker {
    /// Adds what is in a folder. Gives its path as it really is, as upper and
    /// lower case or short names can be different in what is heard.
    fn list(&mut self, path: &[u8], seen: &mut Seen) -> io::Result<Vec<u8>> {
        let mut folder = self.root.clone();
        for name in path.split(|&b| b == b'/').filter(|name| !name.is_empty()) {
            let utf16: Vec<u8> = wide_name(name).into_iter().flat_map(u16::to_le_bytes).collect();
            folder = child(&folder, &utf16);
        }
        let folder = real_path(&folder)?;
        // A link can have taken the place of a folder.
        let real = below(&self.root, &folder).ok_or(io::ErrorKind::NotFound)?;
        let (numbers, asked) = (&self.numbers, &mut self.asked);
        let mut problem = None;
        self.lister.list(&folder, &mut |e| {
            let (record, sequence) = match numbers.again(e.id) {
                Ok(known) => known.unwrap_or((Seen::NO_RECORD, 0)),
                Err(e) => {
                    problem.get_or_insert(e);
                    return;
                }
            };
            let allocated = e.allocated.unwrap_or_else(|| {
                let known = asked.get(&record).filter(|k| (k.0, k.1) == (e.size, e.modified));
                known.map_or_else(|| size_on_disk(&child(&folder, e.name)), |k| k.2)
            });
            if e.allocated.is_none() && record != Seen::NO_RECORD {
                asked.insert(record, (e.size, e.modified, allocated));
            }
            let is_dir = e.attributes & fx_ntfs::FILE_ATTRIBUTE_DIRECTORY != 0;
            let size = if is_dir { 0 } else { e.size };
            let (attributes, modified) = (e.attributes, e.modified);
            seen.push(FileEntry { record, sequence, is_dir, attributes, modified, size, allocated }, e.name);
        })?;
        problem.map_or(Ok(real), Err)
    }
}

/// The way from the root to a folder in it, as in [`fx_ntfs::SeenFolder`].
pub(crate) fn below(root: &Path, folder: &Path) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for name in folder.strip_prefix(root).ok()? {
        if !out.is_empty() {
            out.push(b'/');
        }
        push_name(&mut out, &utf16_of(name));
    }
    Some(out)
}

#[cfg(windows)]
fn utf16_of(name: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    name.encode_wide().flat_map(u16::to_le_bytes).collect()
}

#[cfg(not(windows))]
fn utf16_of(name: &std::ffi::OsStr) -> Vec<u8> {
    name.to_string_lossy().encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// What the entries of a `FILE_NOTIFY_INFORMATION` buffer say.
#[cfg(any(windows, test))]
pub(crate) mod notes {
    use fx_ntfs::{Heard, u32_at};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum What {
        Arrived,
        Gone,
        Changed,
        OldName,
        NewName,
    }

    /// Where something is.
    enum Place {
        /// Below the folder that someone listens to.
        Inside(Vec<u8>),
        /// It is that folder.
        Itself,
        /// It is one that this folder is in.
        Above,
        Elsewhere,
    }

    /// Picks what concerns one folder among the news about a whole volume.
    pub struct Hearing {
        /// The names on the way to the folder, in lower case.
        way: Vec<String>,
        old: Option<Vec<u8>>,
    }

    impl Hearing {
        /// `folder` is its path below the volume's root.
        pub fn new(folder: &[u8]) -> Self {
            let names = folder.split(|&b| b == b'/').filter(|n| !n.is_empty());
            Self { way: names.map(lower).collect(), old: None }
        }

        /// `long` gives the real name of a folder with a short one, by its path.
        pub fn note(
            &mut self,
            what: What,
            path: Vec<u8>,
            long: impl Fn(&[u8]) -> Option<Vec<u8>>,
        ) -> Option<Heard> {
            let place = self.place(path, long);
            let inside = match place {
                Place::Inside(path) => Some(path),
                // It may be somewhere else now, which shows when someone looks.
                Place::Above | Place::Itself if matches!(what, What::Gone | What::OldName) => {
                    return Some(Heard::Changed(Vec::new()));
                }
                // This may be all there is to hear when something in it is deleted.
                Place::Itself if what == What::Changed => return Some(Heard::Changed(Vec::new())),
                _ => None,
            };
            match what {
                What::OldName => {
                    self.old = inside;
                    None
                }
                What::NewName => match (self.old.take(), inside) {
                    (Some(old), Some(new)) => Some(Heard::Renamed(old, new)),
                    (old, new) => old.map(Heard::Changed).or(new.map(Heard::Arrived)),
                },
                What::Arrived => inside.map(Heard::Arrived),
                What::Changed | What::Gone => inside.map(Heard::Changed),
            }
        }

        fn place(&self, path: Vec<u8>, long: impl Fn(&[u8]) -> Option<Vec<u8>>) -> Place {
            let mut end = 0;
            for expected in &self.way {
                if end > path.len() {
                    return Place::Above;
                }
                let rest = &path[end..];
                let name = &rest[..rest.iter().position(|&b| b == b'/').unwrap_or(rest.len())];
                end += name.len();
                let same = lower(name) == *expected
                    || name.contains(&b'~') && long(&path[..end]).is_some_and(|n| lower(&n) == *expected);
                if !same {
                    return Place::Elsewhere;
                }
                end += 1;
            }
            if self.way.is_empty() {
                Place::Inside(path)
            } else if end >= path.len() {
                Place::Itself
            } else {
                Place::Inside(path[end..].to_vec())
            }
        }
    }

    fn lower(name: &[u8]) -> String {
        String::from_utf8_lossy(name).to_lowercase()
    }

    /// `None` means the buffer is malformed. Names are UTF-16LE.
    pub fn parse(buf: &[u8], mut each: impl FnMut(What, &[u8])) -> Option<()> {
        let mut at = 0usize;
        loop {
            let e = buf.get(at..)?;
            let name = e.get(12..12 + u32_at(e, 8)? as usize)?;
            let what = match u32_at(e, 4)? {
                1 => What::Arrived,
                2 => What::Gone,
                4 => What::OldName,
                5 => What::NewName,
                _ => What::Changed,
            };
            each(what, name);
            match u32_at(e, 0)? {
                0 => return Some(()),
                next => at = at.checked_add(next as usize)?,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::notes::What;
    use super::*;
    use crate::walk::walk;
    use fx_index::{Live, Tree};
    use std::collections::BTreeMap;

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Temp {
        let path = std::env::temp_dir().join(format!("fx-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Temp(path.canonicalize().unwrap())
    }

    /// Size and number of files by path.
    fn contents(t: &Tree) -> BTreeMap<String, (u64, u32)> {
        let mut all = BTreeMap::new();
        let mut todo = vec![(t.root, String::new())];
        while let Some((n, path)) = todo.pop() {
            todo.extend(t.children(n).map(|c| (c, format!("{path}/{}", String::from_utf8_lossy(t.name(c))))));
            all.insert(path, (t.size[n as usize], t.files[n as usize]));
        }
        all
    }

    #[test]
    fn buffers_with_notes() {
        let note = |last: bool, action: u32, name: &str| {
            let mut e = [[0; 4], action.to_le_bytes(), (2 * name.len() as u32).to_le_bytes()].concat();
            e.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
            e.resize(e.len().next_multiple_of(4), 0);
            let next = if last { 0 } else { e.len() as u32 };
            e[..4].copy_from_slice(&next.to_le_bytes());
            e
        };
        let buf = [
            note(false, 1, "new"),
            note(false, 2, "gone"),
            note(false, 3, r"a\b"),
            note(false, 4, "old"),
            note(true, 5, "ny"),
        ]
        .concat();
        let read = |buf: &[u8]| {
            let mut all = Vec::new();
            notes::parse(buf, |what, name| all.push((what, name.len() / 2))).map(|()| all)
        };
        let expected =
            [(What::Arrived, 3), (What::Gone, 4), (What::Changed, 3), (What::OldName, 3), (What::NewName, 2)];
        assert_eq!(read(&buf).unwrap(), expected);
        for len in 0..buf.len() {
            assert!(read(&buf[..len]).is_none(), "length {len}");
        }
    }

    #[test]
    fn only_what_is_in_the_folder_counts() {
        let long = |path: &[u8]| (path == b"PROGRA~1").then(|| b"Program Files".to_vec());
        let hear = |folder: &str, notes: &[(What, &str)]| {
            let mut hearing = notes::Hearing::new(folder.as_bytes());
            let each = |&(what, path): &(What, &str)| hearing.note(what, path.into(), long);
            notes.iter().filter_map(each).collect::<Vec<_>>()
        };
        let changed = |path: &str| Heard::Changed(path.into());
        use What::*;
        let some = [
            (Changed, "program files/App/a.txt"),
            (Changed, "Program Files/App"),
            (Changed, "Program Files"),
            (Changed, "Program Files/Apple/x"),
            (Changed, "other"),
            (Changed, "PROGRA~1/app/b/c"),
            (Changed, "OTHER~1/app/b/c"),
            (Gone, "Program Files/App/b"),
        ];
        assert_eq!(hear("Program Files/App", &some), ["a.txt", "", "b/c", "b"].map(changed));
        assert_eq!(
            hear("", &[(Changed, "a/b"), (Arrived, "c")]),
            [changed("a/b"), Heard::Arrived("c".into())]
        );
        // The folder itself, or one above it, may have gone.
        assert_eq!(hear("a/b", &[(Gone, "A/B")]), [changed("")]);
        assert_eq!(hear("a/b", &[(OldName, "a"), (NewName, "c")]), [changed("")]);
        assert_eq!(
            hear("a", &[(OldName, "a/x"), (NewName, "a/y")]),
            [Heard::Renamed("x".into(), "y".into())]
        );
        assert_eq!(
            hear("a/b", &[(OldName, "a/x"), (NewName, "a/y"), (NewName, "a/b/n")]),
            [Heard::Arrived("n".into())]
        );
    }

    /// Without anyone who hears, but with real files.
    #[test]
    fn folders_are_listed_again() {
        let temp = temp("list");
        let at = |p: &str| temp.0.join(p);
        for folder in ["a/b/c", "d", "räk"] {
            std::fs::create_dir_all(at(folder)).unwrap();
            std::fs::write(at(folder).join("file"), [1; 700]).unwrap();
        }
        let mut scan = walk(&temp.0, 2).unwrap();
        let known = scan.known.take().unwrap();
        let mut tree = Tree::build(scan.batches);
        let mut live = Live::new(&tree);
        let shared = Arc::<Shared>::default();
        #[cfg(windows)]
        let watch = Watch { _ear: crate::win::watch::Ear::deaf(), shared: shared.clone() };
        #[cfg(target_os = "macos")]
        let watch = Watch { _ear: crate::mac::watch::Ear::deaf(), shared: shared.clone() };
        #[cfg(not(any(windows, target_os = "macos")))]
        let watch = Watch { shared: shared.clone() };
        let mut follower = watch.follow(known);
        let remote = follower.remote();
        let seen = follower.read().unwrap();
        assert!(seen.folders.is_empty() && seen.up_to_date, "nothing has changed yet");

        std::fs::create_dir_all(at("räk/new/inside")).unwrap();
        std::fs::write(at("räk/new/inside/one"), [1; 300]).unwrap();
        std::fs::write(at("a/b/c/file"), [1; 900]).unwrap();
        std::fs::remove_dir_all(at("d")).unwrap();
        std::fs::rename(at("a/b"), at("a/moved")).unwrap();
        shared.hear([
            Heard::Arrived("räk/new".into()),
            Heard::Changed("a/b/c/file".into()),
            Heard::Changed("d/file".into()),
            Heard::Changed("d".into()),
            Heard::Renamed("a/b".into(), "a/moved".into()),
        ]);
        let mut rounds = 0;
        loop {
            let seen = follower.read().unwrap();
            let (_, asks) = live.look(&mut tree, &seen);
            rounds += 1;
            if seen.up_to_date && asks.is_empty() {
                break;
            }
            asks.into_iter().for_each(|a| remote.ask(a.path, a.deep, a.again));
            assert!(rounds < 20);
        }
        let mut fresh = contents(&Tree::build(walk(&temp.0, 1).unwrap().batches));
        assert_eq!(contents(&tree), fresh);
        assert_eq!(fresh.remove("/räk/new/inside/one"), Some((300, 1)));
        assert!(fresh.contains_key("/a/moved/c/file") && !fresh.contains_key("/d"));

        let waiting = std::thread::spawn(move || follower.read().map(|_| ()));
        std::thread::sleep(Duration::from_millis(20));
        remote.stop();
        assert_eq!(waiting.join().unwrap().unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn the_end_of_the_folder_is_told() {
        let temp = temp("end");
        let known = walk(&temp.0, 1).unwrap().known.unwrap();
        let shared = Arc::<Shared>::default();
        #[cfg(windows)]
        let watch = Watch { _ear: crate::win::watch::Ear::deaf(), shared: shared.clone() };
        #[cfg(target_os = "macos")]
        let watch = Watch { _ear: crate::mac::watch::Ear::deaf(), shared: shared.clone() };
        #[cfg(not(any(windows, target_os = "macos")))]
        let watch = Watch { shared: shared.clone() };
        let mut follower = watch.follow(known);
        follower.read().unwrap();
        std::fs::remove_dir(&temp.0).unwrap();
        shared.hear([Heard::Changed(Vec::new())]);
        assert_eq!(follower.read().unwrap_err().kind(), io::ErrorKind::NotFound);
    }
    /// Follows a real folder until `done` says that it is as it should be.
    #[cfg(any(windows, target_os = "macos"))]
    struct Real {
        tree: Tree,
        live: Live,
        follower: Follower,
    }

    #[cfg(any(windows, target_os = "macos"))]
    impl Real {
        fn start(folder: &Path) -> Self {
            let watch = Watch::start(folder).unwrap();
            let mut scan = walk(folder, 2).unwrap();
            let known = scan.known.take().unwrap();
            let tree = Tree::build(scan.batches);
            Self { live: Live::new(&tree), tree, follower: watch.follow(known) }
        }

        fn until(&mut self, what: &str, done: impl Fn(&BTreeMap<String, (u64, u32)>) -> bool) {
            let start = Instant::now();
            // If nothing comes, this has to end too.
            let (remote, (send, receive)) = (self.follower.remote(), std::sync::mpsc::channel::<()>());
            let guard = std::thread::spawn(move || {
                if receive.recv_timeout(Duration::from_secs(20)).is_err() {
                    remote.stop();
                }
            });
            while !done(&contents(&self.tree)) {
                let seen = self.follower.read().unwrap_or_else(|e| {
                    panic!("{what}: {e} after {:?}, {:?}", start.elapsed(), contents(&self.tree))
                });
                let (_, asks) = self.live.look(&mut self.tree, &seen);
                let remote = self.follower.remote();
                asks.into_iter().for_each(|a| remote.ask(a.path, a.deep, a.again));
            }
            let _ = send.send(());
            guard.join().unwrap();
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn the_system_tells_what_changes() {
        let temp = temp("real");
        let folder = temp.0.join("Above").join("A folder with a long name");
        std::fs::create_dir_all(folder.join("Räksmörgås")).unwrap();
        let mut real = Real::start(&folder);
        std::fs::write(folder.join("Räksmörgås").join("one.bin"), [1; 5000]).unwrap();
        real.until("a new file", |c| c.get("/Räksmörgås/one.bin") == Some(&(5000, 1)));
        std::fs::write(folder.join("Räksmörgås").join("one.bin"), [1; 7000]).unwrap();
        real.until("a larger file", |c| c.get("/Räksmörgås/one.bin") == Some(&(7000, 1)));
        std::fs::rename(folder.join("Räksmörgås"), folder.join("B")).unwrap();
        real.until("a renamed folder", |c| c.contains_key("/B/one.bin") && !c.contains_key("/Räksmörgås"));

        // Something complete comes in from elsewhere on the drive, and leaves again.
        std::fs::create_dir_all(temp.0.join("made/in/there")).unwrap();
        std::fs::write(temp.0.join("made/in/there/file"), [1; 300]).unwrap();
        std::fs::rename(temp.0.join("made"), folder.join("came")).unwrap();
        real.until("a folder from elsewhere", |c| c.get("/came/in/there/file") == Some(&(300, 1)));
        std::fs::rename(folder.join("came"), temp.0.join("gone")).unwrap();
        std::fs::remove_dir_all(folder.join("B")).unwrap();
        real.until("nothing left", |c| c.len() == 1);

        // This is what a handle in the wrong place would prevent.
        std::fs::rename(temp.0.join("Above"), temp.0.join("Other")).unwrap();
        let end = loop {
            match real.follower.read() {
                Ok(_) => {}
                Err(e) => break e,
            }
        };
        assert_eq!(end.kind(), io::ErrorKind::NotFound, "{end}");
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_can_be_given_with_a_short_name_or_in_other_letters() {
        let temp = temp("Short Names Here");
        std::fs::create_dir(temp.0.join("Inside")).unwrap();
        let other = PathBuf::from(temp.0.to_string_lossy().to_uppercase().replace(r"\\?\", ""));
        let mut real = Real::start(&other);
        std::fs::write(temp.0.join("INSIDE").join("file"), [1; 10]).unwrap();
        real.until("a new file", |c| c.get("/Inside/file") == Some(&(10, 1)));
        // In whichever form its path is given, Windows opens the same folder.
        let mut again = Real::start(&temp.0.join("inside"));
        std::fs::remove_file(temp.0.join("Inside").join("file")).unwrap();
        again.until("a deleted file", |c| c.len() == 1);
    }
}
