//! Decides which folders to look at, and in what order.
//!
//! This goes in rounds. What is heard of during one is for the next. A folder
//! comes before those in it, so whoever puts it all together knows where they
//! belong.
//!
//! The paths are those from when something has changed. If a folder has moved
//! since, it is not found by its path any more. Nobody says where it went, so
//! then everything in the folders that have appeared lately is looked at.

use fx_ntfs::{Heard, Seen, SeenFolder};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How much to look at before handing it over. To compare 100 folders with what
/// was known of them takes 2 to 5 ms, and the window waits for that.
const FOLDERS: usize = if cfg!(test) { 20 } else { 100 };
const ENTRIES: usize = if cfg!(test) { 200 } else { 20_000 };
const TIME: Duration = Duration::from_millis(100);
/// For how many rounds a folder that has appeared counts as new.
const NEW: u64 = 2;
/// If more than this appears in one folder, all folders in it count as new.
const ARRIVED: usize = if cfg!(test) { 3 } else { 1000 };

type Path = Vec<u8>;

#[derive(Debug, Clone, Copy, Default)]
struct How {
    deep: bool,
    again: bool,
}

/// Folders by path. The order puts each one before those in it.
type Folders = BTreeMap<Path, How>;

#[derive(Debug, Default)]
pub struct Rounds {
    now: Folders,
    next: Folders,
    round: u64,
    /// What has appeared, by the folder it is in. Not known yet if it is a
    /// folder. Nothing stands for too much to remember.
    arrived: HashMap<Path, Option<HashSet<Path>>>,
    /// Folders that have appeared, and in which round that was heard of.
    new: Vec<(Path, u64)>,
    /// Up to this round, something may have moved while nobody looked.
    missed: Option<u64>,
}

impl Rounds {
    /// Whether there is nothing to look at.
    pub fn is_empty(&self) -> bool {
        self.now.is_empty() && self.next.is_empty()
    }

    pub fn hear(&mut self, heard: Heard) {
        match heard {
            Heard::Changed(path) => {
                self.next.entry(above(&path).to_vec()).or_default();
            }
            Heard::Arrived(path) => {
                let folder = above(&path).to_vec();
                self.next.entry(folder.clone()).or_default();
                let arrived = self.arrived.entry(folder).or_insert_with(|| Some(HashSet::new()));
                if let Some(all) = arrived {
                    all.insert(path);
                    if all.len() > ARRIVED {
                        *arrived = None;
                    }
                }
            }
            Heard::Renamed(from, to) => {
                for folders in [&mut self.now, &mut self.next] {
                    rename(folders, &from, &to);
                }
                self.next.entry(above(&from).to_vec()).or_default();
                // Someone may be looking for it by its old name just now.
                self.hear(Heard::Arrived(to));
            }
        }
    }

    /// Someone wants to know what is in a folder.
    pub fn ask(&mut self, path: Path, deep: bool, again: bool) {
        if !deep && !again && self.now.contains_key(&path) {
            return;
        }
        let how = self.next.entry(path).or_default();
        how.deep |= deep;
        how.again |= again;
    }

    /// Whether the round is not at its end yet.
    pub fn is_under_way(&self) -> bool {
        !self.now.is_empty()
    }

    fn begin(&mut self) {
        if self.now.is_empty() {
            self.round += 1;
            self.now = std::mem::take(&mut self.next);
        }
    }

    fn missed(&mut self) {
        self.missed = Some(self.round + NEW);
    }

    /// Sees to the folders in one that was looked at.
    fn go_into(&mut self, path: &[u8], how: How, seen: &Seen, entries: std::ops::Range<usize>) {
        let arrived = self.arrived.remove(path);
        if !how.deep && arrived.is_none() {
            return;
        }
        let is_new =
            |inside: &Path| arrived.as_ref().is_some_and(|a| a.as_ref().is_none_or(|a| a.contains(inside)));
        for i in entries.filter(|&i| seen.entries[i].file.is_dir) {
            let name = seen.name(i);
            let inside = if path.is_empty() { name.to_vec() } else { [path, name].join(&b'/') };
            if is_new(&inside) {
                self.new.push((inside.clone(), self.round));
            }
            if how.deep {
                self.now.entry(inside).or_default().deep = true;
            }
        }
    }

    fn end(&mut self) {
        if !self.now.is_empty() {
            return;
        }
        let round = self.round;
        self.new.retain(|(_, heard)| heard + NEW >= round);
        if self.missed.is_some_and(|until| until >= round) {
            for (path, _) in self.new.drain(..) {
                self.next.entry(path).or_default().deep = true;
            }
        } else {
            self.missed = None;
        }
    }
}

/// Looks at some of the folders. `list` adds what is in one of them, and gives
/// its path as it really is. This only fails if that does for the root. More can
/// be heard in the meantime.
pub fn look(
    rounds: &Mutex<Rounds>,
    mut list: impl FnMut(&[u8], &mut Seen) -> io::Result<Path>,
    seen: &mut Seen,
) -> io::Result<()> {
    let lock = || rounds.lock().unwrap_or_else(PoisonError::into_inner);
    let start = Instant::now();
    lock().begin();
    while seen.folders.len() < FOLDERS && seen.entries.len() < ENTRIES && start.elapsed() < TIME {
        let Some((path, how)) = lock().now.pop_first() else { break };
        let first = seen.entries.len();
        let mut folder = SeenFolder { deep: how.deep, again: how.again, ..Default::default() };
        match list(&path, seen) {
            Ok(real) => {
                folder.entries = first..seen.entries.len();
                folder.readable = true;
                folder.path = real;
                lock().go_into(&path, how, seen, folder.entries.clone());
            }
            Err(e) => {
                seen.entries.truncate(first);
                match e.kind() {
                    _ if path.is_empty() => return Err(e),
                    io::ErrorKind::NotFound => {
                        let mut rounds = lock();
                        rounds.missed();
                        // It is gone, and maybe nobody says so.
                        rounds.next.entry(above(&path).to_vec()).or_default();
                        continue;
                    }
                    io::ErrorKind::NotADirectory => continue,
                    _ => folder.path = path,
                }
            }
        }
        seen.folders.push(folder);
    }
    let mut rounds = lock();
    rounds.end();
    seen.up_to_date = rounds.is_empty();
    Ok(())
}

/// The folder that something is in.
fn above(path: &[u8]) -> &[u8] {
    &path[..path.iter().rposition(|&b| b == b'/').unwrap_or(0)]
}

/// Gives a folder and all those in it another path.
fn rename(folders: &mut Folders, from: &[u8], to: &[u8]) {
    let inside = [from, b"/"].concat();
    let same = |path: &&Path| *path == from || path.starts_with(&inside);
    let mut paths: Vec<Path> =
        folders.range(from.to_vec()..).map(|(p, _)| p).take(1).filter(same).cloned().collect();
    paths.extend(
        folders.range(inside.clone()..).map(|(p, _)| p).take_while(|p| p.starts_with(&inside)).cloned(),
    );
    for path in paths {
        let Some(how) = folders.remove(&path) else { continue };
        let new = folders.entry([to, &path[from.len()..]].concat()).or_default();
        new.deep |= how.deep;
        new.again |= how.again;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_index::model::{Model, Telling};
    use fx_index::{Ask, Live, Tree};
    use fx_ntfs::FIRST_USER_RECORD;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    fn list(model: &Model, path: &[u8], numbers: bool, seen: &mut Seen) -> io::Result<Path> {
        let folder = model.at(std::str::from_utf8(path).unwrap()).ok_or(io::ErrorKind::NotFound)?;
        model.look(folder, numbers, seen);
        Ok(path.to_vec())
    }

    /// Everything by path. Numbers only count where files have them, and what
    /// folders say about themselves only if someone tells about that.
    fn contents(t: &Tree, numbers: bool, dates: bool) -> BTreeMap<String, (u32, u64, u64, u64, u32)> {
        let mut all = BTreeMap::new();
        let mut todo = vec![(t.root, String::new())];
        while let Some((n, path)) = todo.pop() {
            todo.extend(t.children(n).map(|c| (c, format!("{path}/{}", String::from_utf8_lossy(t.name(c))))));
            let n = n as usize;
            let record = if numbers { t.record[n] } else { 0 };
            let own = |value: u64| if !dates && t.is_dir(n as u32) { 0 } else { value };
            all.insert(path, (record, own(t.modified[n]), t.size[n], own(t.allocated[n]), t.files[n]));
        }
        all
    }

    struct World {
        model: Model,
        numbers: bool,
        /// Told, but not heard yet.
        on_the_way: VecDeque<Heard>,
        busy: bool,
    }

    impl World {
        /// Anything can happen at any time.
        fn go_on(&mut self) {
            if self.busy {
                let steps = match self.model.below(200) {
                    0 => 50,
                    1..80 => 1,
                    _ => 0,
                };
                (0..steps).for_each(|_| self.model.step());
                self.on_the_way.extend(self.model.hear());
            }
        }
    }

    fn run(seed: u64, numbers: bool, telling: Telling) {
        let dates = telling != Telling::OnlyNames;
        let mut model = Model::new(seed);
        (0..200).for_each(|_| model.step());
        model.hear();
        model.tell_only(telling);
        let next = Arc::new(AtomicU32::new(FIRST_USER_RECORD));
        let mut tree = model.walk(numbers, &next);
        let mut live = Live::new(&tree);
        let world = RefCell::new(World { model, numbers, on_the_way: VecDeque::new(), busy: true });
        let rounds = Mutex::new(Rounds::default());
        // Looked at, but not used yet, and asked, but not answered yet.
        let mut looked: VecDeque<Seen> = VecDeque::new();
        let mut asked: VecDeque<Ask> = VecDeque::new();
        for turn in 0..400 {
            // It is quiet now and then, and in the end.
            let quiet = turn % 100 >= 80;
            {
                let mut w = world.borrow_mut();
                w.busy = !quiet;
                w.go_on();
                let count = w.on_the_way.len();
                let some = if quiet { count } else { w.model.below(count + 1) };
                w.on_the_way.drain(..some).for_each(|h| rounds.lock().unwrap().hear(h));
            }
            if turn % 100 == 90 {
                // Nobody tells about the root itself, so an empty folder in it can stay.
                rounds.lock().unwrap().hear(Heard::Changed(Vec::new()));
            }
            asked.drain(..).for_each(|a| rounds.lock().unwrap().ask(a.path, a.deep, a.again));
            if !rounds.lock().unwrap().is_empty() {
                let mut seen = Seen { next: next.clone(), ..Seen::default() };
                let list = |path: &[u8], seen: &mut Seen| {
                    let mut w = world.borrow_mut();
                    w.go_on();
                    let found = list(&w.model, path, w.numbers, seen);
                    w.go_on();
                    let count = w.on_the_way.len();
                    let some = if w.model.below(4) == 0 { w.model.below(count + 1) } else { 0 };
                    w.on_the_way.drain(..some).for_each(|h| rounds.lock().unwrap().hear(h));
                    found
                };
                look(&rounds, list, &mut seen).unwrap();
                looked.push_back(seen);
            }
            while !looked.is_empty() && (quiet || world.borrow_mut().model.below(2) == 0) {
                let (_, asks) = live.look(&mut tree, &looked.pop_front().unwrap());
                asked.extend(asks);
            }
            if turn % 100 != 99 {
                continue;
            }
            assert!(
                rounds.lock().unwrap().is_empty() && asked.is_empty(),
                "seed {seed}, turn {turn}: it goes on and on"
            );
            let other = Arc::new(AtomicU32::new(FIRST_USER_RECORD));
            let fresh = world.borrow().model.walk(numbers, &other);
            let (a, b) = (contents(&tree, numbers, dates), contents(&fresh, numbers, dates));
            // The deepest one, as it is the reason for those above it.
            let different = b.iter().chain(&a).filter(|(p, _)| a.get(*p) != b.get(*p));
            if let Some((path, _)) = different.max_by_key(|(p, _)| p.matches('/').count()) {
                panic!("seed {seed}, turn {turn}: {path}: {:?}, not {:?}", a.get(path), b.get(path));
            }
            if dates {
                assert_eq!((&tree.totals, &tree.lost), (&fresh.totals, &fresh.lost), "seed {seed}");
            }
        }
        assert!(next.load(Relaxed) < 1 << 20);
    }

    /// Hears what has changed in a model, and looks at it until there is nothing more to do.
    struct Small {
        model: Model,
        rounds: Mutex<Rounds>,
        next: Arc<AtomicU32>,
        tree: Tree,
        live: Live,
    }

    impl Small {
        fn new(telling: Telling, make: impl FnOnce(&mut Model)) -> Self {
            let mut model = Model::new(1);
            make(&mut model);
            model.tell_only(telling);
            model.hear();
            let next = Arc::new(AtomicU32::new(FIRST_USER_RECORD));
            let tree = model.walk(true, &next);
            Self { model, rounds: Mutex::default(), next, live: Live::new(&tree), tree }
        }

        fn hear(&mut self) {
            self.model.hear().into_iter().for_each(|h| self.rounds.lock().unwrap().hear(h));
        }

        /// Gives the folders that were looked at.
        fn look(&mut self) -> Vec<String> {
            let mut all = Vec::new();
            while !self.rounds.lock().unwrap().is_empty() {
                let mut seen = Seen { next: self.next.clone(), ..Seen::default() };
                let list = |path: &[u8], seen: &mut Seen| {
                    all.push(String::from_utf8_lossy(path).into_owned());
                    list(&self.model, path, true, seen)
                };
                look(&self.rounds, list, &mut seen).unwrap();
                for a in self.live.look(&mut self.tree, &seen).1 {
                    self.rounds.lock().unwrap().ask(a.path, a.deep, a.again);
                }
            }
            all
        }

        fn is_right(&self) -> bool {
            let fresh = self.model.walk(true, &Arc::new(AtomicU32::new(FIRST_USER_RECORD)));
            contents(&self.tree, true, true) == contents(&fresh, true, true)
        }
    }

    /// ReFS does not say it when a folder is deleted.
    #[test]
    fn deleted_folders_are_noticed_without_news_of_them() {
        for with_file in [true, false] {
            let mut inner = 0;
            let mut s = Small::new(Telling::LikeRefs, |m| {
                let a = m.create(fx_ntfs::ROOT_RECORD, "a", true, 0);
                let b = m.create(a, "b", true, 0);
                inner = m.create(b, "c", true, 0);
                if with_file {
                    m.create(inner, "file", false, 5000);
                }
            });
            s.model.delete(inner);
            s.hear();
            let looked = s.look();
            assert!(s.is_right(), "with a file: {with_file}, looked at {looked:?}");
        }
        // Nothing at all is told about the root, but what was in the folder is.
        let mut folder = 0;
        let mut s = Small::new(Telling::LikeRefs, |m| {
            folder = m.create(fx_ntfs::ROOT_RECORD, "a", true, 0);
            m.create(folder, "file", false, 5000);
        });
        s.model.delete(folder);
        s.hear();
        assert_eq!(s.look(), ["a", ""]);
        assert!(s.is_right());
    }

    #[test]
    fn nothing_is_missed_while_things_change() {
        // For a longer run: FX_SEEDS=1000 cargo test --release -p fx-volume nothing_is_missed
        let seeds = std::env::var("FX_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(8);
        let next = std::sync::atomic::AtomicU64::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    while let Some(seed) = Some(next.fetch_add(1, Relaxed)).filter(|&s| s < seeds) {
                        let telling = [Telling::All, Telling::OnlyNames, Telling::LikeRefs];
                        run(seed, seed % 2 == 0, telling[seed as usize % 3]);
                    }
                });
            }
        });
    }
}
