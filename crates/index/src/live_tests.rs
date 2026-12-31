//! Thousands of random file operations, after which the tree must be the same
//! as a new one.

use super::*;
use crate::model::Model;
use crate::{Gone, Totals};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub(super) type Facts = (u32, u16, u32, u64, u64, u64, u32);

pub(super) fn facts(t: &Tree, node: u32) -> Facts {
    let n = node as usize;
    (t.record[n], t.sequence[n], t.attributes[n], t.modified[n], t.size[n], t.allocated[n], t.files[n])
}

/// Everything that can be reached from the root, by path.
pub(super) fn contents(t: &Tree) -> BTreeMap<String, Facts> {
    let mut all = BTreeMap::new();
    let mut todo = vec![(t.root, String::new())];
    while let Some((n, path)) = todo.pop() {
        for c in t.children(n) {
            assert_eq!(t.parent[c as usize], n);
            todo.push((c, format!("{path}/{}", String::from_utf8_lossy(t.name(c)))));
        }
        assert!(all.insert(path, facts(t, n)).is_none(), "two of the same name");
    }
    all
}

/// Every folder must add up, also those without a place.
pub(super) fn check(t: &Tree) {
    let mut listed = vec![false; t.len()];
    for n in 0..t.len() as u32 {
        if t.record[n as usize] == DEAD {
            assert!(
                t.name(n).is_empty() && t.parent[n as usize] == NONE && t.first_child[n as usize] == NONE
            );
            continue;
        }
        if t.is_gone(n) {
            assert!(t.gone.contains_key(&n) && !t.is_dir(n) && t.first_child[n as usize] == NONE);
            assert_eq!((t.size[n as usize], t.allocated[n as usize], t.files[n as usize]), (0, 0, 0));
        }
        let mut inside = (0u64, 0u32);
        for c in t.children(n) {
            assert!(!std::mem::replace(&mut listed[c as usize], true), "listed twice");
            assert!(t.is_dir(n) && t.parent[c as usize] == n);
            inside = (inside.0 + t.allocated[c as usize], inside.1 + t.files[c as usize]);
        }
        assert!(t.allocated[n as usize] >= inside.0);
        assert!(!t.is_dir(n) || t.files[n as usize] == inside.1);
    }
    for (n, listed) in listed.iter().enumerate() {
        assert_eq!(*listed, t.parent[n] != NONE, "in the list of its folder");
    }
    assert_eq!(t.dead as usize, t.record.iter().filter(|&&r| r == DEAD).count());
    assert_eq!(t.gone.len(), t.record.iter().filter(|&&r| r == GONE).count());
}

/// What is gone must be in a folder that is there, and nothing else by that name.
pub(super) fn check_gone(t: &Tree, live: &Live) {
    let Some(kept) = &live.kept else { return assert!(t.gone.is_empty()) };
    let mut listed = 0;
    for (&folder, names) in &kept.places {
        assert!(t.is_dir(folder) && !names.is_empty());
        // A folder can have lost its place, if the news of where it went is still to come.
        let last = above(t, folder).last().unwrap();
        assert!(last == t.root || live.lost.contains_key(&last));
        let there: BTreeSet<_> =
            t.children(folder).filter(|&n| !t.is_gone(n)).map(|n| gone::lower(t.name(n))).collect();
        for (name, place) in names {
            assert!(t.gone.contains_key(place) && t.parent[*place as usize] == folder);
            assert!(gone::lower(t.name(*place)) == *name && !there.contains(name));
            listed += 1;
        }
    }
    assert_eq!(listed, t.gone.len());
    for (record, place) in &kept.recycled {
        assert!(t.gone[place].recycled && t.gone[place].record == *record);
    }
    assert_eq!(kept.recycled.len(), t.gone.values().filter(|g| g.recycled).count());
    assert!(kept.left.values().all(|place| t.gone.contains_key(place)));
}

/// Whatever looks different must have been reported.
pub(super) fn check_report(before: &[(Facts, u32, Vec<u8>)], t: &Tree, a: &Applied) {
    let told: BTreeSet<u32> = a.removed.iter().chain(&a.added).chain(&a.changed).copied().collect();
    assert_eq!(told.len(), a.removed.len() + a.added.len() + a.changed.len(), "listed twice");
    let mut different: BTreeSet<u32> = BTreeSet::new();
    for &folder in &a.folders {
        assert!(t.is_dir(folder));
        let mut at = folder;
        while at != NONE && different.insert(at) {
            at = t.parent[at as usize];
        }
    }
    for n in 0..t.len() as u32 {
        let new = (facts(t, n), t.parent[n as usize], t.name(n).to_vec());
        let Some(old) = before.get(n as usize) else {
            assert!(told.contains(&n));
            continue;
        };
        // Whoever remembers a node must be able to rely on it being the same file.
        let same = (old.0.0, old.0.1) == (new.0.0, new.0.1);
        assert!(same || a.removed.contains(&n) || a.added.contains(&n), "another file: {n}");
        if *old == new || told.contains(&n) {
            continue;
        }
        assert!(t.is_dir(n) || old.1 != new.1, "unreported: {n}");
        // Only the sums are different, or a folder above has gone.
        if old.1 == new.1 {
            assert!(old.2 == new.2 && different.contains(&n), "unreported: {n}");
        } else {
            assert!(a.moved.contains(&n) && (new.1 == NONE || a.folders.contains(&new.1)), "unreported: {n}");
        }
    }
}

fn path(t: &Tree, node: u32) -> String {
    let mut names: Vec<_> = above(t, node).map(|n| String::from_utf8_lossy(t.name(n))).collect();
    names.reverse();
    names.join("/")
}

fn all_gone(t: &Tree) -> BTreeMap<String, Gone> {
    t.gone.iter().map(|(&n, was)| (path(t, n), *was)).collect()
}

fn paths(t: &Tree, nodes: &HashSet<u32>) -> BTreeSet<String> {
    nodes.iter().filter(|&&n| t.record[n as usize] < GONE).map(|&n| path(t, n)).collect()
}

fn run(seed: u64, steps: usize, keep: bool) {
    let mut model = Model::new(seed);
    if keep {
        let bin = model.create(ROOT_RECORD, "$Recycle.Bin", true, 0);
        model.create(bin, "S-1-5-21", true, 0);
    }
    for _ in 0..200 {
        model.step();
    }
    let mut tree = model.tree();
    let mut live = Live::new(&tree);
    if keep {
        live.keep_gone();
    }
    // Changes from before the scan come again, as on a real drive.
    let mut position = model.end().saturating_sub(20);
    for step in 0..steps {
        // Now and then a lot happens at once.
        for _ in 0..if step % 50 == 0 { 300 } else { model.below(12) } {
            model.step();
        }
        // The news ends anywhere, but records are read as they are now.
        let left = model.end() - position;
        let end = if model.below(4) == 0 { left } else { model.below(left + 1) };
        let (records, now) = model.changes(position..position + end);
        position += end;
        let before: Vec<_> = (0..tree.len() as u32)
            .map(|n| (facts(&tree, n), tree.parent[n as usize], tree.name(n).to_vec()))
            .collect();
        let applied = live.apply(&mut tree, &records, &now);
        check(&tree);
        for (&record, names) in &live.several {
            assert_eq!(live.best(&tree, record), live.nodes[record as usize], "carries the size");
            assert!(names.iter().all(|&n| tree.record[n as usize] == record));
        }
        check_report(&before, &tree, &applied);
        check_gone(&tree, &live);
        if position < model.end() {
            continue;
        }
        if keep {
            // Nothing is lost if another scan takes over.
            let mut fresh = model.tree();
            let mut other = Live::new(&fresh);
            other.carry_over(&mut fresh, &tree, &live);
            check(&fresh);
            check_gone(&fresh, &other);
            assert_eq!(all_gone(&fresh), all_gone(&tree), "seed {seed}, step {step}");
            let (kept, before) = (other.kept.as_ref().unwrap(), live.kept.as_ref().unwrap());
            assert_eq!(paths(&fresh, &kept.new), paths(&tree, &before.new));
            let used = |k: &gone::Kept| k.rest.values().filter(|r| **r != (0, 0, 0)).count();
            assert_eq!(used(kept), used(before));
            if step % 3 == 0 {
                (tree, live) = (fresh, other);
            }
        }
        let gone: usize = tree.gone.keys().map(|&n| tree.name(n).len()).sum();
        let count = tree.gone.len();
        let tree = tree.without_gone();
        check(&tree);
        let fresh = model.tree();
        assert_eq!(contents(&tree), contents(&fresh), "seed {seed}, step {step}");
        assert_eq!(
            (&tree.totals, &tree.lost),
            (&Totals { stats: tree.totals.stats, ..fresh.totals }, &fresh.lost)
        );
        assert_eq!(live.wasted + gone, tree.names.len() - fresh.names.len());
        assert_eq!(tree.len() - tree.dead as usize, fresh.len());
        // It must also be possible to go on from the tree alone.
        let again = Live::new(&tree);
        let used = |l: &Live| l.nodes.iter().rposition(|&n| n != NONE).map(|last| l.nodes[..=last].to_vec());
        assert!(used(&again) == used(&live), "seed {seed}, step {step}");
        assert_eq!((again.wasted, again.misplaced), (live.wasted + gone, 0));
        assert_eq!(again.free.len(), live.free.len() + count);
        let sorted = |all: &HashMap<u32, Vec<u32>>| -> BTreeMap<u32, BTreeSet<u32>> {
            all.iter().map(|(&r, n)| (r, n.iter().copied().collect())).collect()
        };
        assert_eq!(sorted(&again.several), sorted(&live.several));
    }
}

#[test]
fn random_changes_give_the_same_as_a_new_scan() {
    // For a longer run: FX_SEEDS=1000 cargo test --release -p fx-index random
    let seeds = std::env::var("FX_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(8);
    let next = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= seeds {
                        break;
                    }
                    run(seed, 300, seed % 2 == 1);
                }
            });
        }
    });
}

/// A drive with a few folders, and the tree that follows it.
struct Drive {
    model: Model,
    tree: Tree,
    live: Live,
    position: usize,
    folder: u32,
    bin: u32,
}

const BIG: u64 = 50_000_000;

impl Drive {
    /// Has `Anna\\` with `film.mp4`, and `Anna\\trip` with ten large files.
    fn new() -> Self {
        let mut model = Model::new(1);
        let bin = model.create(ROOT_RECORD, "$Recycle.Bin", true, 0);
        let bin = model.create(bin, "S-1-5-21", true, 0);
        let folder = model.create(ROOT_RECORD, "Anna", true, 0);
        model.create(folder, "film.mp4", false, BIG);
        let trip = model.create(folder, "trip", true, 0);
        for i in 0..10 {
            model.create(trip, &format!("{i}.jpg"), false, BIG);
        }
        let tree = model.tree();
        let mut live = Live::new(&tree);
        live.keep_gone();
        Self { position: model.end(), model, tree, live, folder, bin }
    }

    /// Applies what has happened, so many records at a time.
    fn follow(&mut self, at_once: usize) -> Applied {
        let mut last = Applied::default();
        while self.position < self.model.end() {
            let end = (self.position + at_once).min(self.model.end());
            let (records, now) = self.model.changes(self.position..end);
            self.position = end;
            last = self.live.apply(&mut self.tree, &records, &now);
            check(&self.tree);
            check_gone(&self.tree, &self.live);
        }
        last
    }

    /// Has another scan take over, without the news of what has happened.
    fn read_again(&mut self) {
        let mut tree = self.model.tree();
        let mut live = Live::new(&tree);
        live.carry_over(&mut tree, &self.tree, &self.live);
        check(&tree);
        check_gone(&tree, &live);
        (self.tree, self.live, self.position) = (tree, live, self.model.end());
    }

    fn at(&self, path: &str) -> Option<u32> {
        path.split('/').try_fold(self.tree.root, |at, name| {
            self.tree.children(at).find(|&n| self.tree.name(n) == name.as_bytes())
        })
    }

    /// What is gone from this path, if something is.
    fn gone(&self, path: &str) -> Option<Gone> {
        self.tree.gone.get(&self.at(path)?).copied()
    }

    fn find(&self, folder: u32, name: &str) -> u32 {
        self.model.find(folder, name).unwrap()
    }

    /// Of the files. The folders' own size changes all the time.
    fn total(&self) -> u64 {
        self.tree.size[self.tree.root as usize]
    }
}

#[test]
fn a_deleted_file_keeps_its_place() {
    let mut d = Drive::new();
    let (before, node) = (d.total(), d.at("Anna/film.mp4").unwrap());
    d.model.delete(d.find(d.folder, "film.mp4"));
    let applied = d.follow(1000);
    let was = d.gone("Anna/film.mp4").unwrap();
    assert_eq!((was.size, was.files, was.folder, was.recycled), (BIG, 1, false, false));
    assert_eq!(d.total(), before - was.size);
    assert_eq!(applied.replaced, [(node, d.at("Anna/film.mp4").unwrap())]);
    // Another one with that name, as after saving, takes the place.
    d.model.create(d.folder, "FILM.mp4", false, 5);
    d.follow(1000);
    assert!(d.tree.gone.is_empty() && d.at("Anna/film.mp4").is_none());
    assert!(!d.tree.is_gone(d.at("Anna/FILM.mp4").unwrap()));
    // And if both happens at once, nobody notices.
    d.model.delete(d.find(d.folder, "FILM.mp4"));
    d.model.create(d.folder, "FILM.mp4", false, 7);
    d.follow(1000);
    assert!(d.tree.gone.is_empty());
}

#[test]
fn a_deleted_folder_takes_everything_along() {
    // The news can come in any number of parts.
    for at_once in [1, 2, 3, 7, 1000] {
        for backwards in [false, true] {
            let mut d = Drive::new();
            let trip = d.find(d.folder, "trip");
            let (size, files) = {
                let n = d.at("Anna/trip").unwrap() as usize;
                (d.tree.allocated[n], d.tree.files[n])
            };
            let mut all: Vec<u32> = (0..10).map(|i| d.find(trip, &format!("{i}.jpg"))).collect();
            all.push(trip);
            // Records are read as they are now, so a folder can be found gone before what was in it.
            all.iter().for_each(|&r| d.model.delete(r));
            if backwards {
                d.position = d.model.end();
                let gone = |r: u32| d.model.changes(0..d.model.end()).1.files.iter().all(|f| f.record != r);
                assert!(all.iter().all(|&r| gone(r)));
                all.reverse();
                for part in all.chunks(at_once) {
                    d.live.apply(&mut d.tree, part, &Batch::default());
                    check(&d.tree);
                    check_gone(&d.tree, &d.live);
                }
                // The folders above have other dates as well.
                d.position = 0;
            }
            d.follow(at_once);
            let was = d.gone("Anna/trip").unwrap();
            assert_eq!((was.allocated, was.files, was.folder), (size, files, true), "{at_once} {backwards}");
            assert_eq!(d.tree.gone.len(), 1);
            assert_eq!(contents(&d.tree.without_gone()), contents(&d.model.tree()));
        }
    }
}

#[test]
fn the_recycle_bin_is_told_apart() {
    let mut d = Drive::new();
    let trip = d.find(d.folder, "trip");
    let (before, size) = (d.total(), 10 * BIG);
    d.model.rename(trip, d.bin, "$RABCDE");
    d.follow(1000);
    let was = d.gone("Anna/trip").unwrap();
    assert_eq!((was.size, was.files, was.folder, was.recycled), (size, 10, true, true));
    assert_eq!(d.total(), before, "it still takes up space");
    // Restored.
    d.model.rename(trip, d.folder, "trip");
    d.follow(1000);
    assert!(d.tree.gone.is_empty() && d.at("Anna/trip/3.jpg").is_some());
    // Or taken out to somewhere else.
    d.model.rename(trip, d.bin, "$RABCDF");
    d.follow(1000);
    d.model.rename(trip, ROOT_RECORD, "elsewhere");
    d.follow(1000);
    assert!(d.tree.gone.is_empty() && d.at("elsewhere/3.jpg").is_some());
    // The Recycle Bin is emptied. What is in there leaves nothing behind.
    d.model.rename(trip, d.bin, "$RABCDG");
    d.follow(1000);
    for i in 0..10 {
        d.model.delete(d.find(trip, &format!("{i}.jpg")));
    }
    d.model.delete(trip);
    d.follow(3);
    assert!(!d.gone("elsewhere").unwrap().recycled);
    assert_eq!((d.tree.gone.len(), d.total()), (1, before - size));
}

#[test]
fn small_files_that_come_and_go_leave_nothing() {
    let mut d = Drive::new();
    d.model.create(d.folder, "a.tmp", false, 5000);
    d.model.create(d.folder, "download.iso", false, BIG);
    d.follow(1000);
    d.model.delete(d.find(d.folder, "a.tmp"));
    d.model.delete(d.find(d.folder, "download.iso"));
    d.follow(1000);
    assert!(d.at("Anna/a.tmp").is_none() && d.gone("Anna/download.iso").is_some());
    // Neither does what only moves.
    d.model.rename(d.find(d.folder, "film.mp4"), ROOT_RECORD, "film.mp4");
    d.follow(1000);
    assert_eq!(d.tree.gone.len(), 1);
}

#[test]
fn another_scan_knows_what_is_gone() {
    let mut d = Drive::new();
    let trip = d.find(d.folder, "trip");
    d.model.create(trip, "new.tmp", false, 5000);
    d.model.delete(d.find(trip, "0.jpg"));
    d.follow(1000);
    // Of this only the other scan knows.
    let kept = d.model.create(ROOT_RECORD, "kept", true, 0);
    d.model.rename(d.find(trip, "1.jpg"), kept, "1.jpg");
    d.model.rename(d.find(trip, "2.jpg"), d.bin, "$R222222.jpg");
    d.model.delete(d.find(trip, "3.jpg"));
    d.model.delete(d.find(trip, "new.tmp"));
    d.model.delete(d.find(d.folder, "film.mp4"));
    d.model.create(d.folder, "film.mp4", false, 7);
    d.read_again();
    let gone: Vec<_> = all_gone(&d.tree).into_iter().map(|(p, was)| (p, was.recycled)).collect();
    let at = |name: &str| path(&d.tree, d.at("Anna/trip").unwrap()) + "/" + name;
    assert_eq!(gone, [(at("0.jpg"), false), (at("2.jpg"), true), (at("3.jpg"), false)]);
    // It goes on like the first one.
    d.model.delete(d.find(trip, "4.jpg"));
    d.follow(1000);
    assert_eq!(d.tree.gone.len(), 4);
    d.model.rename(d.find(d.bin, "$R222222.jpg"), trip, "2.jpg");
    d.follow(1000);
    assert!(d.gone("Anna/trip/2.jpg").is_none() && d.at("Anna/trip/2.jpg").is_some());
    // The folder goes with all that was in it, apart from what is somewhere else.
    for i in [2, 5, 6, 7, 8, 9] {
        d.model.delete(d.find(trip, &format!("{i}.jpg")));
    }
    d.model.delete(trip);
    d.read_again();
    let was = d.gone("Anna/trip").unwrap();
    assert_eq!((was.files, was.size, was.folder, d.tree.gone.len()), (9, 9 * BIG, true, 1));
}

#[test]
fn what_was_forgotten_still_counts_for_the_folder() {
    for again in [false, true] {
        let mut d = Drive::new();
        let game = d.model.create(d.folder, "game", true, 0);
        for i in 0..200 {
            d.model.create(game, &format!("{i}.pak"), false, BIG + i);
        }
        d.follow(1000);
        for i in 0..200 {
            d.model.delete(d.find(game, &format!("{i}.pak")));
            if i % 10 == 0 {
                d.follow(3);
            }
        }
        d.follow(1000);
        assert!((gone::MOST / 2..=gone::MOST).contains(&d.tree.gone.len()));
        d.model.delete(game);
        if again {
            d.read_again()
        } else {
            drop(d.follow(1000))
        }
        let was = d.gone("Anna/game").unwrap();
        assert_eq!((was.files, was.size, d.tree.gone.len()), (200, (0..200).map(|i| BIG + i).sum(), 1));
    }
}

#[test]
fn recycling_works_without_news() {
    let mut d = Drive::new();
    let film = d.find(d.folder, "film.mp4");
    d.model.link(film, ROOT_RECORD, "same film.mp4");
    d.follow(1000);
    let before = d.total();
    let nodes = [d.at("Anna/film.mp4").unwrap(), d.at("Anna/trip").unwrap()];
    let size = 10 * BIG;
    let bytes = |n: u32| d.tree.allocated[n as usize];
    assert_eq!(d.live.freed(&d.tree, &nodes), (bytes(nodes[1]), 1));
    let both = [nodes[0], d.at("same film.mp4").unwrap()];
    assert_eq!(d.live.freed(&d.tree, &both), (both.map(bytes).iter().sum(), 0));
    assert!(d.live.freed(&d.tree, &both).0 >= BIG);
    let trip = bytes(nodes[1]);
    let applied = d.live.recycle(&mut d.tree, &nodes);
    check(&d.tree);
    check_gone(&d.tree, &d.live);
    assert_eq!(applied.replaced.len(), 2);
    assert!(d.gone("Anna/trip").is_some_and(|g| g.recycled && g.size == size));
    // The other name has what the file holds, so nothing would be freed.
    assert_eq!(d.gone("Anna/film.mp4").unwrap().allocated, 0);
    let other = d.at("same film.mp4").unwrap() as usize;
    assert_eq!((d.tree.size[other], d.tree.files[other]), (BIG, 1));
    assert_eq!(d.total(), before - size);
    // They are in the Recycle Bin, until somebody finds out that they are not.
    assert_eq!(d.live.only_marked(&d.tree), trip);
    let places: Vec<u32> = d.live.marks_alone().filter(|n| d.tree.gone[n].folder).collect();
    let applied = d.live.emptied(&mut d.tree, &places);
    check_gone(&d.tree, &d.live);
    assert_eq!(applied.changed, places);
    assert!(d.gone("Anna/trip").is_some_and(|g| !g.recycled && g.size == size));
    assert_eq!((d.live.only_marked(&d.tree), d.total()), (0, before - size));
}
