//! Keeps what is known about a drive up to date while it is in use.

use super::{
    COUNTS, Disk, FILE, FOLDER, Fixed, LARGEST, LEADS, LENGTH, MATCHES, Sums, WIDTH, add, class_of, place_of,
};
use crate::kinds::Kind;
use fx_index::{Applied, Live, NONE, Tree};
use fx_volume::journal::Changes;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::Arc;

/// What is different now.
#[derive(Debug, Default)]
pub struct News {
    /// Files and folders that are not there any more. Their numbers can stand
    /// for something else already.
    pub gone: HashSet<u32>,
    /// Folders with anything different inside, however deep.
    pub folders: HashSet<u32>,
    /// Any folder can be different, not only those.
    pub all: bool,
}

impl News {
    /// Whether anything is different in a folder.
    pub fn is_about(&self, folder: u32) -> bool {
        self.all || self.folders.contains(&folder)
    }
}

/// Brings a drive up to date, and the part of it that is shown, which can be
/// the same. What a filter lets through is not decided anew, but the numbers
/// are right for what it let through before.
///
/// Gives nothing, and does nothing, while someone else still uses either of them.
pub fn apply(
    whole: &mut Arc<Disk>,
    shown: &mut Arc<Disk>,
    live: &mut Live,
    changes: &Changes,
    capacity: Option<(u64, u64)>,
) -> Option<News> {
    if !shown.is_filtered() {
        *shown = Arc::default();
    }
    let news = Arc::get_mut(shown).and_then(|part| {
        // It shares these with the whole drive.
        (part.tree, part.fixed) = Default::default();
        let news = Arc::get_mut(whole).and_then(|whole| {
            whole.capacity = capacity.or(whole.capacity);
            follow(whole, part, live, changes)
        });
        (part.tree, part.fixed) = (whole.tree.clone(), whole.fixed.clone());
        part.capacity = whole.capacity;
        news
    });
    if !shown.is_filtered() {
        *shown = whole.clone();
    }
    news
}

fn follow(whole: &mut Disk, part: &mut Disk, live: &mut Live, changes: &Changes) -> Option<News> {
    let (tree, fixed) = (Arc::get_mut(&mut whole.tree)?, Arc::get_mut(&mut whole.fixed)?);
    let applied = live.apply(tree, &changes.records, &changes.now);
    let mut folders = HashSet::new();
    for folder in fixed.follow(tree, &whole.label, &applied).into_iter().chain(applied.folders) {
        let mut at = folder;
        while at != NONE && folders.insert(at) {
            at = tree.parent[at as usize];
        }
    }
    let slots = folders.iter().map(|&f| fixed.slot[f as usize]).filter(|s| s & FILE == 0);
    let mut slots: Vec<usize> = slots.map(|s| s as usize).collect();
    // Those inside others first.
    slots.sort_unstable_by_key(|&s| Reverse(s));
    fixed.own.resize(fixed.folders.len(), 0);
    for &slot in &slots {
        let folder = fixed.folders[slot];
        let inside: u64 = tree.children(folder).map(|c| tree.allocated[c as usize]).sum();
        fixed.own[slot] = tree.allocated[folder as usize].saturating_sub(inside);
    }
    add_up_again(tree, fixed, &slots, None, &mut whole.sums);
    whole.version += 1;
    if let Some(shown) = &mut part.shown {
        shown.resize(tree.len(), 0);
        for &n in applied.removed.iter().chain(&applied.added) {
            shown[n as usize] = 0;
        }
        add_up_again(tree, fixed, &slots, Some(shown), &mut part.sums);
        part.version += 1;
    }
    let nowhere = applied.moved.iter().filter(|&&n| tree.parent[n as usize] == NONE);
    let gone = applied.removed.iter().chain(nowhere).copied().collect();
    Some(News { gone, folders, all: false })
}

impl Fixed {
    /// Gives everything its place again. Tells which folders have another one,
    /// or have files of another type inside.
    fn follow(&mut self, tree: &Tree, label: &str, applied: &Applied) -> Vec<u32> {
        self.class.resize(tree.len(), 0);
        self.slot.resize(tree.len(), NONE);
        for &node in &applied.removed {
            self.release(node);
        }
        let different = applied.added.iter().chain(&applied.moved).chain(&applied.changed).copied();
        // Files go by the folder they are in, so they come last.
        let (mut folders, mut files): (Vec<u32>, Vec<u32>) = different.partition(|&n| tree.is_dir(n));
        let mut settled = Vec::new();
        while let Some(folder) = folders.pop() {
            self.class[folder as usize] = class_of(tree, folder, self.now, Kind::Other);
            if self.settle(tree, label, folder) {
                settled.push(folder);
                for inside in tree.children(folder) {
                    if tree.is_dir(inside) { &mut folders } else { &mut files }.push(inside);
                }
            }
        }
        for file in files {
            let folder = self.slot.get(tree.parent[file as usize] as usize).copied().unwrap_or(NONE);
            let place = self.place.get(folder as usize).copied().unwrap_or(Kind::Other);
            self.slot[file as usize] = folder | FILE;
            self.class[file as usize] = class_of(tree, file, self.now, place);
        }
        settled
    }

    /// Gives a folder a slot after that of the folder it is in. Tells whether
    /// that makes a difference for what is inside.
    fn settle(&mut self, tree: &Tree, label: &str, folder: u32) -> bool {
        if folder == tree.root {
            return false;
        }
        let old = Some(self.slot[folder as usize]).filter(|s| s & FILE == 0);
        let above = self.slot.get(tree.parent[folder as usize] as usize).filter(|&&s| s & FILE == 0);
        let Some(&above) = above else {
            self.release(folder);
            return old.is_some();
        };
        let new = old.filter(|&s| s > above).unwrap_or_else(|| {
            self.release(folder);
            self.take(above + 1)
        });
        let place = place_of(tree, label, folder, self.place[above as usize]);
        self.slot[folder as usize] = new;
        self.folders[new as usize] = folder;
        self.above[new as usize] = above;
        let before = std::mem::replace(&mut self.place[new as usize], place);
        old != Some(new) || before != place
    }

    /// Finds a slot that is not in use.
    fn take(&mut self, from: u32) -> u32 {
        if let Some(&slot) = self.free.range(from..).next() {
            self.free.remove(&slot);
            return slot;
        }
        self.folders.push(NONE);
        self.above.push(NONE);
        self.place.push(Kind::Other);
        self.folders.len() as u32 - 1
    }

    fn release(&mut self, node: u32) {
        let slot = std::mem::replace(&mut self.slot[node as usize], NONE);
        if slot & FILE == 0 {
            self.folders[slot as usize] = NONE;
            self.free.insert(slot);
        }
    }
}

/// The same as `add_up`, but only for some folders. Those inside others come first.
fn add_up_again(
    tree: &Tree,
    fixed: &Fixed,
    slots: &[usize],
    mut shown: Option<&mut Vec<u8>>,
    all: &mut Vec<Sums>,
) {
    all.resize(fixed.folders.len(), [0; WIDTH]);
    for &slot in slots {
        let folder = fixed.folders[slot];
        let state = |node: u32| shown.as_ref().map_or(MATCHES, |s| s[node as usize]);
        let mut sums = [0; WIDTH];
        let mut leads = false;
        for node in tree.children(folder) {
            let n = node as usize;
            if state(node) == 0 {
                continue;
            }
            leads = true;
            let largest = sums[LARGEST];
            if fixed.slot[n] & FILE == 0 {
                let inside = &all[fixed.slot[n] as usize];
                sums.iter_mut().zip(inside).for_each(|(a, b)| *a += b);
                sums[LARGEST] = largest.max(inside[LARGEST]);
                sums[COUNTS] += FOLDER;
            } else {
                add(&mut sums, tree.allocated[n], fixed.class[n]);
                sums[LARGEST] = largest.max(tree.allocated[n]);
                sums[LENGTH] += tree.size[n];
                sums[COUNTS] += u64::from(tree.files[n]);
            }
        }
        let itself = state(folder) & MATCHES;
        if itself != 0 && fixed.own[slot] > 0 {
            add(&mut sums, fixed.own[slot], fixed.class[folder as usize] & 0xF0 | Kind::Other as u8);
        }
        all[slot] = sums;
        if let Some(shown) = &mut shown {
            shown[folder as usize] = itself | if leads { LEADS } else { 0 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::add_up;
    use super::*;
    use crate::query::Query;
    use crate::synthetic;
    use fx_index::model::Model;
    use fx_volume::journal::Position;
    use std::collections::BTreeMap;
    use std::ops::Range;
    use std::sync::atomic::AtomicBool;

    fn changes(model: &Model, part: Range<usize>) -> Changes {
        let up_to_date = part.end == model.end();
        let (records, now) = model.changes(part);
        Changes { records, now, position: Position { journal: 1, next: 0 }, up_to_date }
    }

    type Facts = (u8, Sums, Option<(u64, Kind)>);

    /// Everything that is known about every path, which ends in the number of the
    /// record, as folders can move to where there is one of the same name.
    fn facts(disk: &Disk) -> BTreeMap<String, Facts> {
        let mut all = BTreeMap::new();
        let mut todo = vec![disk.tree.root];
        while let Some(node) = todo.pop() {
            let folder = disk.slot(node).map(|s| (disk.fixed.own[s], disk.fixed.place[s]));
            let sums = disk.slot(node).map_or([0; WIDTH], |s| disk.sums[s]);
            let path = format!("{} {}", disk.path(node), disk.tree.record[node as usize]);
            all.insert(path, (disk.fixed.class[node as usize], sums, folder));
            todo.extend(disk.tree.children(node));
        }
        all
    }

    fn same(a: &Disk, b: &Disk, when: &str) {
        let (a, b) = (facts(a), facts(b));
        let different = |path: &&String| a.get(*path) != b.get(*path);
        // The deepest one, as it is the reason for those above it.
        if let Some(path) = a.keys().chain(b.keys()).filter(different).max_by_key(|p| p.matches('\\').count())
        {
            panic!("{when}: {path}: {:?} is not {:?}", a.get(path), b.get(path));
        }
    }

    fn check_order(disk: &Disk) {
        let fixed = &disk.fixed;
        let mut used = 0;
        for (slot, folder) in disk.folders() {
            used += 1;
            assert_eq!(fixed.slot[folder as usize] as usize, slot);
            let parent = disk.tree.parent[folder as usize];
            let above = if parent == NONE { NONE } else { fixed.slot[parent as usize] };
            assert_eq!(fixed.above[slot], above);
            assert!(folder == disk.tree.root || (above as usize) < slot);
        }
        assert_eq!(used + fixed.free.len(), fixed.folders.len());
        for n in 0..disk.tree.len() as u32 {
            let reached = disk.ancestors(n)[0] == disk.tree.root;
            let is_folder = reached && disk.tree.is_dir(n);
            assert_eq!(disk.is_folder(n), is_folder);
            if !is_folder {
                let folder = disk.fixed.slot[n as usize] & !FILE;
                let right = if reached {
                    disk.fixed.slot[disk.tree.parent[n as usize] as usize]
                } else {
                    NONE & !FILE
                };
                assert_eq!(folder, right);
            }
        }
    }

    /// The numbers of folders that are there must be the same as when adding up everything.
    fn check_sums(disk: &Disk) {
        let shown = disk.shown.clone();
        let (sums, leads) = add_up(&disk.tree, &disk.fixed, shown.as_deref());
        for (slot, folder) in disk.folders() {
            assert_eq!(sums[slot], disk.sums[slot], "{}", disk.path(folder));
            if let Some(shown) = &shown {
                assert_eq!(leads[slot], shown[folder as usize] & LEADS != 0);
            }
        }
    }

    #[test]
    fn a_disk_in_use_is_the_same_as_a_new_one() {
        std::thread::scope(|s| {
            s.spawn(|| use_disk(1, None));
            s.spawn(|| use_disk(2, None));
            s.spawn(|| use_disk(3, Some("a -ext:exe")));
            s.spawn(|| use_disk(4, Some("type:video,game")));
        });
    }

    fn use_disk(seed: u64, search: Option<&str>) {
        let batch = synthetic::batch(3000);
        let mut model = Model::of(&batch, synthetic::NOW - 40 * super::super::DAY, seed);
        let mut whole = Arc::new(synthetic::disk(3000));
        let mut live = Live::new(&whole.tree);
        let query = search.map(|text| Query::parse(text).unwrap());
        let filter = |whole: &Disk| query.as_ref().map(|q| whole.filter(q, &AtomicBool::new(false)).unwrap());
        let mut shown = filter(&whole).map_or_else(|| whole.clone(), Arc::new);
        let mut position = 0;
        for step in 0..120 {
            for _ in 0..model.below(if step % 30 == 0 { 300 } else { 12 }) {
                model.step();
            }
            let end =
                if step % 3 == 0 { model.end() } else { position + model.below(model.end() - position + 1) };
            let someone = whole.clone();
            assert!(
                apply(&mut whole, &mut shown, &mut live, &changes(&model, position..end), None).is_none()
            );
            assert_eq!((shown.is_filtered(), shown.tree.len()), (search.is_some(), whole.tree.len()));
            drop(someone);
            let version = whole.version;
            let news =
                apply(&mut whole, &mut shown, &mut live, &changes(&model, position..end), None).unwrap();
            assert_eq!((whole.version, shown.version), (version + 1, version + 1));
            assert!(news.folders.iter().all(|&f| f == whole.tree.root
                || news.folders.contains(&whole.tree.parent[f as usize])
                || whole.tree.parent[f as usize] == NONE));
            position = end;
            check_order(&whole);
            check_sums(&whole);
            check_sums(&shown);
            if position == model.end() {
                let new = Disk::new("C:".into(), model.tree(), synthetic::NOW);
                same(&whole, &new, &format!("seed {seed}, step {step}"));
                if let Some(part) = filter(&whole) {
                    let new = filter(&new).unwrap();
                    same(&part, &new, "filtered");
                    let version = shown.version;
                    shown = Arc::new(Disk { version, ..part });
                }
            }
        }
        assert!(whole.fixed.free.len() < 2000);
    }

    /// `cargo test --release -p files-explorer -- --ignored --nocapture steps_of_a_busy_drive`
    #[test]
    #[ignore = "prints how long each step of the busy drive takes among three million files"]
    fn steps_of_a_busy_drive() {
        let mut whole = Arc::new(synthetic::disk(3_000_000));
        let mut busy = synthetic::Busy::new(3_000_000);
        let mut live = Live::new(&whole.tree);
        let mut shown = whole.clone();
        let mut times = Vec::new();
        for _ in 0..200 {
            let changes = busy.next();
            let start = std::time::Instant::now();
            let news = apply(&mut whole, &mut shown, &mut live, &changes, None).unwrap();
            let time = start.elapsed().as_secs_f64() * 1e3;
            let inside: usize = news.folders.iter().map(|&f| whole.children(f).count()).sum();
            times.push((time, changes.records.len(), news.folders.len(), inside));
        }
        times.sort_by(|a, b| a.0.total_cmp(&b.0));
        for i in [0, 100, 180, 198, 199] {
            let (time, records, folders, inside) = times[i];
            println!(
                "{time:.2} ms for {records} records, {folders} folders with {inside} things directly inside"
            );
        }
    }

    /// `cargo test --release -p files-explorer -- --ignored --nocapture opening`
    #[test]
    #[ignore = "prints how long it takes to store three million files and to open them again"]
    fn opening() {
        let disk = synthetic::disk(3_000_000);
        let path = std::env::temp_dir().join("fx-opening.index");
        let lap = |what: &str, start: &mut std::time::Instant| {
            println!("{what}: {:.0} ms", start.elapsed().as_secs_f64() * 1e3);
            *start = std::time::Instant::now();
        };
        let start = &mut std::time::Instant::now();
        fx_index::store::save(&path, b"note", &disk.tree).unwrap();
        lap("save", start);
        for _ in 0..3 {
            let (tree, _) = fx_index::store::load(&path).unwrap();
            lap("load", start);
            let disk = Disk::new("C:".into(), tree, synthetic::NOW);
            lap("sums", start);
            Live::new(&disk.tree);
            lap("ready to follow", start);
        }
        let len = std::fs::metadata(&path).unwrap().len();
        println!("{} MB, {:.1} bytes per file", len >> 20, len as f64 / disk.tree.len() as f64);
        std::fs::remove_file(&path).unwrap();
    }

    /// `cargo test --release -p files-explorer -- --ignored --nocapture following`
    #[test]
    #[ignore = "prints how long it takes to follow changes among three million files"]
    fn following() {
        let batch = synthetic::batch(3_000_000);
        let mut model = Model::of(&batch, synthetic::NOW, 1);
        let mut whole = Arc::new(synthetic::disk(3_000_000));
        let start = std::time::Instant::now();
        let mut live = Live::new(&whole.tree);
        println!("getting ready: {:.0} ms, {} MB", start.elapsed().as_secs_f64() * 1e3, live.bytes() >> 20);
        let folders: Vec<u32> = batch.files.iter().filter(|f| f.is_dir).map(|f| f.record).collect();
        let many = model.create(folders[0], "many", true, 0);
        for i in 0..500_000 {
            model.create(many, &format!("{i}.txt"), false, 5000);
        }
        let mut shown = whole.clone();
        let mut position = 0;
        let mut time = |model: &Model, what: &str| {
            let changes = changes(model, position..model.end());
            position = model.end();
            let mut times = Vec::new();
            for records in changes.records.chunks(20_000) {
                let all: HashSet<u32> = records.iter().copied().collect();
                let mut now = changes.now.clone();
                now.files.retain(|f| all.contains(&f.record));
                now.parts.retain(|p| all.contains(&p.base));
                now.links.retain(|l| all.contains(&l.record));
                let part = Changes { records: records.to_vec(), now, ..changes };
                let start = std::time::Instant::now();
                apply(&mut whole, &mut shown, &mut live, &part, None).unwrap();
                times.push(start.elapsed().as_secs_f64() * 1e3);
            }
            let most = times.iter().copied().fold(0.0, f64::max);
            println!(
                "{what}: {} times, {most:.1} ms at most, {:.1} ms together",
                times.len(),
                times.iter().sum::<f64>()
            );
        };
        time(&model, "half a million files in one folder");
        model.create(many, "one more", false, 5000);
        time(&model, "one more in that folder");
        let small = model.create(folders[100], "one", false, 5000);
        time(&model, "one new file elsewhere");
        model.resize(small, 6000);
        time(&model, "it grows");
        for i in 0..50_000 {
            let folder = folders[model.below(folders.len())];
            model.create(folder, &format!("new {i}.txt"), false, 5000);
        }
        time(&model, "50,000 new files all over the place");
        model.rename(many, folders[100], "moved");
        time(&model, "the folder with half a million moves");
    }
}
