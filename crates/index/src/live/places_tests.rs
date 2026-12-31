//! Random file operations again, but only the folders are known in which
//! something has changed. The tree must be the same as a new one.

use super::super::tests::{check, check_gone, check_report, contents, facts};
use super::*;
use crate::model::Model;
use fx_ntfs::{FIRST_USER_RECORD, SeenFolder};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

/// Folders to look at, and if everything in them is new.
type Todo = BTreeMap<u32, bool>;

/// Looks at some folders, and at those in them if they are new.
fn look(model: &Model, folders: &[(u32, bool)], numbers: bool, next: &Arc<AtomicU32>) -> Seen {
    let mut seen = Seen { next: next.clone(), ..Seen::default() };
    let mut todo = folders.to_vec();
    while let Some((folder, deep)) = todo.pop() {
        let Some(path) = model.path(folder) else { continue };
        let start = seen.entries.len();
        let inside = model.look(folder, numbers, &mut seen);
        if deep {
            todo.extend(inside.into_iter().map(|f| (f, true)));
        }
        let entries = start..seen.entries.len();
        let path = path.into_bytes();
        seen.folders.push(SeenFolder { path, entries, readable: true, deep, again: false });
    }
    // The way everyone goes through them.
    let mut order: Vec<usize> = (0..seen.folders.len()).collect();
    order.sort_by_key(|&i| (&seen.folders[i].path, i));
    seen.folders = order.into_iter().map(|i| seen.folders[i].clone()).collect();
    seen
}

fn add(todo: &mut Todo, model: &Model, asks: &[Ask]) {
    for ask in asks {
        // What has moved in the meantime will be in another folder that has changed.
        let path = std::str::from_utf8(&ask.path).unwrap();
        if let Some(folder) = model.at(path) {
            *todo.entry(folder).or_default() |= ask.deep;
        }
    }
}

fn run(seed: u64, steps: usize, keep: bool, numbers: bool) {
    let mut model = Model::new(seed);
    if keep {
        let bin = model.create(ROOT_RECORD, "$Recycle.Bin", true, 0);
        model.create(bin, "S-1-5-21", true, 0);
    }
    for _ in 0..200 {
        model.step();
    }
    let next = Arc::new(AtomicU32::new(FIRST_USER_RECORD));
    let mut tree = model.walk(numbers, &next);
    let mut live = Live::new(&tree);
    if keep {
        live.keep_gone();
    }
    let mut position = model.end();
    let mut todo = Todo::new();
    let mut compared = 0;
    for step in 0..steps {
        for _ in 0..if step % 50 == 0 { 300 } else { model.below(12) } {
            model.step();
        }
        for folder in model.changed_folders(position..model.end()) {
            todo.entry(folder).or_default();
        }
        position = model.end();
        // Any part of them, in any order.
        let all = model.below(3) == 0;
        let now: Vec<(u32, bool)> =
            todo.iter().map(|(&f, &deep)| (f, deep)).filter(|_| all || model.below(2) == 0).collect();
        todo.retain(|f, _| now.iter().all(|(n, _)| n != f));
        let mut seen = look(&model, &now, numbers, &next);
        seen.names_agree = seed % 8 >= 4;
        let before: Vec<_> = (0..tree.len() as u32)
            .map(|n| (facts(&tree, n), tree.parent[n as usize], tree.name(n).to_vec()))
            .collect();
        let (applied, asks) = live.look(&mut tree, &seen);
        check(&tree);
        check_report(&before, &tree, &applied);
        check_gone(&tree, &live);
        // Nobody knew where these belong, so they still have to be looked at.
        add(&mut todo, &model, &asks);
        for _ in 0..3 {
            if !all || todo.is_empty() {
                break;
            }
            let now: Vec<(u32, bool)> = std::mem::take(&mut todo).into_iter().collect();
            let (_, asks) = live.look(&mut tree, &look(&model, &now, numbers, &next));
            add(&mut todo, &model, &asks);
        }
        if !todo.is_empty() {
            continue;
        }
        compared += 1;
        let there = tree.without_gone();
        let other = Arc::new(AtomicU32::new(FIRST_USER_RECORD));
        let fresh = model.walk(numbers, &other);
        let [a, b] = [&there, &fresh].map(|t| {
            let mut all = contents(t);
            if !numbers {
                all.values_mut().for_each(|facts| facts.0 = 0);
            }
            all
        });
        if let Some((path, _)) = b.iter().chain(&a).find(|(p, _)| a.get(*p) != b.get(*p)) {
            panic!("seed {seed}, step {step}: {path}: {:?}, not {:?}", a.get(path), b.get(path));
        }
        assert_eq!((&there.totals, &there.lost), (&fresh.totals, &fresh.lost));
        assert_eq!(there.len() - there.dead as usize, fresh.len());
    }
    assert!(compared > steps / 10, "{compared} times");
}

#[test]
fn folders_that_changed_give_the_same_as_a_new_scan() {
    let seeds = std::env::var("FX_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(8);
    let next = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Relaxed);
                    if seed >= seeds {
                        break;
                    }
                    run(seed, 300, seed % 2 == 1, seed % 4 < 2);
                }
            });
        }
    });
}

/// A small model, and what follows it. Gives the paths that are asked for.
struct Small {
    model: Model,
    tree: Tree,
    live: Live,
    next: Arc<AtomicU32>,
}

impl Small {
    fn new(make: impl FnOnce(&mut Model)) -> Self {
        let mut model = Model::new(1);
        make(&mut model);
        let next = Arc::new(AtomicU32::new(FIRST_USER_RECORD));
        let tree = model.walk(true, &next);
        Self { live: Live::new(&tree), model, tree, next }
    }

    fn look(&mut self, folders: &[(u32, bool)]) -> Vec<(String, bool)> {
        let seen = look(&self.model, folders, true, &self.next);
        self.apply(&seen)
    }

    fn apply(&mut self, seen: &Seen) -> Vec<(String, bool)> {
        let (_, asks) = self.live.look(&mut self.tree, seen);
        check(&self.tree);
        asks.into_iter().map(|a| (String::from_utf8(a.path).unwrap(), a.deep)).collect()
    }

    /// Without the folders that every model has.
    fn paths(&self) -> Vec<String> {
        let own = |p: &String| !p.is_empty() && !p.starts_with("/Windows");
        contents(&self.tree).into_keys().filter(own).collect()
    }
}

#[test]
fn someone_has_to_look_into_new_folders() {
    let mut s = Small::new(|_| {});
    let a = s.model.create(ROOT_RECORD, "a", true, 0);
    let b = s.model.create(a, "b", true, 0);
    s.model.create(b, "file", false, 5000);
    assert_eq!(s.look(&[(ROOT_RECORD, false)]), [("a".to_owned(), true)]);
    assert_eq!(s.paths(), ["/a"]);
    // Whoever looks deeply comes to all of it by themselves.
    assert_eq!(s.look(&[(a, true)]), []);
    assert_eq!(s.paths(), ["/a", "/a/b", "/a/b/file"]);
}

#[test]
fn a_folder_that_cannot_be_read_any_more_keeps_what_was_known() {
    let mut folders = (0, 0);
    let mut s = Small::new(|m| {
        folders = (m.create(ROOT_RECORD, "a", true, 0), m.create(ROOT_RECORD, "b", true, 0));
        m.create(folders.0, "file", false, 5000);
    });
    let refused = SeenFolder { path: b"a".to_vec(), ..SeenFolder::default() };
    let seen = Seen { folders: vec![refused], next: s.next.clone(), ..Seen::default() };
    for _ in 0..2 {
        assert_eq!(s.apply(&seen), []);
        assert_eq!(s.paths(), ["/a", "/a/file", "/b"]);
        let names: Vec<_> = s.tree.unreadable.iter().map(|&n| s.tree.name(n)).collect();
        assert_eq!(names, [b"a"]);
    }
    // It can be read again.
    s.look(&[(folders.0, false)]);
    assert!(s.tree.unreadable.is_empty());
    s.apply(&seen);
    s.model.delete(folders.0);
    s.look(&[(ROOT_RECORD, false)]);
    assert_eq!(s.paths(), ["/b"]);
    assert!(s.tree.unreadable.is_empty(), "it is gone");
}

#[test]
fn if_all_names_agree_a_date_can_be_set_back() {
    let mut made = (0, 0, 0);
    let mut s = Small::new(|m| {
        let [a, b] = ["a", "b"].map(|name| m.create(ROOT_RECORD, name, true, 0));
        made = (a, b, m.create(a, "file", false, 5000));
        m.link(made.2, b, "other");
    });
    let (a, b, file) = made;
    let dates = |s: &Small| ["/a/file", "/b/other"].map(|path| contents(&s.tree)[path]);
    let was = dates(&s);
    for (names_agree, changes) in [(false, false), (true, true)] {
        let mut seen = look(&s.model, &[(a, false)], true, &s.next);
        seen.names_agree = names_agree;
        seen.entries.iter_mut().for_each(|e| e.file.modified = 1);
        assert_eq!(s.apply(&seen), []);
        let now = dates(&s);
        assert_eq!([now[0] != was[0], now[1] != was[1]], [changes; 2]);
    }

    // The name that was used is gone before someone looks.
    s.model.resize(file, 70_000);
    s.model.unlink(file, a);
    let mut seen = look(&s.model, &[(a, false)], true, &s.next);
    seen.names_agree = true;
    assert_eq!(s.apply(&seen), [("b".to_owned(), false)]);
    s.look(&[(b, false)]);
    assert_eq!(s.paths(), ["/a", "/b", "/b/other"]);
    let new = s.model.walk(true, &s.next);
    assert_eq!(contents(&s.tree)["/b/other"], contents(&new)["/b/other"]);
}
