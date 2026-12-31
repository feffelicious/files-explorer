//! What has changed between two looks at the same drive.
//!
//! The earlier one is kept without small files, so that it takes little space.
//! The folders still know how large they were with everything in them.

use crate::{NONE, Tree};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

/// Of what has changed in a folder, what is less than one part in so many of
/// it is not listed by itself.
const SMALL: u64 = 200;
/// So many files can stand for the folder that they are in.
const FEW: usize = 6;

/// Something that takes up more or less space than before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// Its number in the earlier tree. Nothing if it was not there, or small.
    pub then: Option<u32>,
    /// Its number in the later one. Nothing if it is gone.
    pub now: Option<u32>,
    pub before: u64,
    pub after: u64,
    /// If it was only moved or renamed: where it was, as a number in the
    /// earlier tree, or where it is now, in the later one.
    pub moved: Option<u32>,
}

impl Change {
    /// How much more it takes up now.
    pub fn more(&self) -> i64 {
        self.after as i64 - self.before as i64
    }
}

/// What has changed in a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// How large it was. Nothing if it was not there, or small.
    pub before: Option<u64>,
    pub after: u64,
    /// What explains the difference, the largest changes first.
    pub list: Vec<Change>,
    /// What everything else adds up to.
    pub rest: i64,
}

/// A folder in both trees.
struct Pair {
    then: u32,
    now: u32,
    /// Where it is in the list of everything.
    item: usize,
    /// What is in it, as a part of that list.
    from: usize,
    to: usize,
}

struct Item {
    change: Change,
    /// Which pair it is, if it is one.
    pair: Option<usize>,
    /// How much has changed in it, whether it is more now or less.
    moves: u64,
}

impl Tree {
    /// The same without anything that takes up less than `least`.
    pub fn without_small(&self, least: u64) -> Self {
        let large = |&n: &u32| {
            let i = n as usize;
            let has_place = n == self.root || self.parent[i] != NONE;
            self.allocated[i] >= least && has_place && !self.is_gone(n)
        };
        let mut old: Vec<u32> = (0..self.len() as u32).filter(large).collect();
        // Only what can be reached. The folders of what is large are large as well.
        let mut reached = HashMap::from([(self.root, true)]);
        old.retain(|&n| {
            let (mut way, mut at) = (Vec::new(), n);
            let answer = loop {
                match reached.get(&at) {
                    Some(&answer) => break answer,
                    None if at == NONE || way.len() > self.len() => break false,
                    None => way.push(at),
                }
                at = self.parent[at as usize];
            };
            reached.extend(way.into_iter().map(|n| (n, answer)));
            answer
        });
        let new = |n: u32| old.binary_search(&n).map_or(NONE, |i| i as u32);
        let mut tree = Self { root: new(self.root), ..Self::default() };
        for &n in &old {
            let i = n as usize;
            tree.parent.push(new(self.parent[i]));
            tree.name_offset.push(tree.names.len() as u32);
            tree.name_len.push(self.name_len[i]);
            tree.names.extend_from_slice(self.name(n));
            tree.record.push(self.record[i]);
            tree.sequence.push(self.sequence[i]);
            tree.attributes.push(self.attributes[i]);
            tree.modified.push(self.modified[i]);
            tree.size.push(self.size[i]);
            tree.allocated.push(self.allocated[i]);
            tree.files.push(self.files[i]);
        }
        tree.first_child = vec![NONE; old.len()];
        tree.next_sibling = vec![NONE; old.len()];
        for n in (0..old.len()).rev() {
            if let Some(first) = tree.first_child.get_mut(tree.parent[n] as usize) {
                tree.next_sibling[n] = std::mem::replace(first, n as u32);
            }
        }
        tree.totals = self.totals;
        tree
    }

    /// The same folder in another tree, by the names on the way there.
    pub fn same_in(&self, other: &Self, folder: u32) -> Option<u32> {
        let mut way = Vec::new();
        let mut at = folder;
        while at != self.root {
            way.push(at);
            at = self.parent.get(at as usize).copied().filter(|&p| p != NONE)?;
        }
        way.into_iter().rev().try_fold(other.root, |at, n| {
            other.children(at).find(|&c| other.name(c) == self.name(n) && !other.is_gone(c))
        })
    }
}

/// What has changed in a folder of `now` since `then`. Nothing below `least`
/// is looked at by itself, as `then` may not know of it.
///
/// The list goes down to what really makes the difference: a folder is only in
/// it if what is in there has changed all over, and not just in a few places.
pub fn compare(then: &Tree, now: &Tree, folder: u32, least: u64) -> Changes {
    let least = least.max(1);
    let after = now.allocated[folder as usize];
    let there = now.same_in(then, folder);
    let before = there.map(|n| then.allocated[n as usize]);
    let top = Change { then: there, now: Some(folder), before: before.unwrap_or(0), after, moved: None };
    let mut items = vec![Item { change: top, pair: Some(0), moves: 0 }];
    // If it was not there, everything in it is new.
    let mut pairs = vec![Pair { then: there.unwrap_or(NONE), now: folder, item: 0, from: 0, to: 0 }];
    let mut next = 0;
    while next < pairs.len() {
        look_into(then, now, least, next, &mut pairs, &mut items);
        next += 1;
    }
    // From the inside out.
    for pair in pairs.iter().rev() {
        let (moves, more) = items[pair.from..pair.to]
            .iter()
            .fold((0u64, 0i64), |(moves, more), i| (moves + i.moves, more + i.change.more()));
        let item = &mut items[pair.item];
        item.moves = moves + (item.change.more() - more).unsigned_abs();
    }
    let mut list = explain(&pairs, &items, (then, now), least);
    let rest = top.more() - list.iter().map(Change::more).sum::<i64>();
    list.sort_by_key(|c| (Reverse(c.more().unsigned_abs()), c.now, c.then));
    find_moved(then, now, least, &mut list);
    Changes { before, after, list, rest }
}

/// Finds out what of a folder was there before, by name.
fn look_into(then: &Tree, now: &Tree, least: u64, at: usize, pairs: &mut Vec<Pair>, items: &mut Vec<Item>) {
    let Pair { then: old, now: new, .. } = pairs[at];
    let from = items.len();
    let mut names: HashMap<&[u8], u32> = HashMap::new();
    if old != NONE {
        let large = |&c: &u32| then.allocated[c as usize] >= least && !then.is_gone(c);
        names.extend(then.children(old).filter(large).map(|c| (then.name(c), c)));
    }
    let mut add = |then_: Option<u32>, now_: Option<u32>, pairs: &mut Vec<Pair>| {
        let change = Change {
            then: then_,
            now: now_,
            before: then_.map_or(0, |n| then.allocated[n as usize]),
            after: now_.map_or(0, |n| now.allocated[n as usize]),
            moved: None,
        };
        let mut pair = None;
        if let (Some(t), Some(n)) = (then_, now_)
            && now.is_dir(n)
        {
            pair = Some(pairs.len());
            pairs.push(Pair { then: t, now: n, item: items.len(), from: 0, to: 0 });
        }
        items.push(Item { change, pair, moves: change.more().unsigned_abs() });
    };
    // What is small now can have been large. But that is rare, so it only
    // matters as long as something is still missing.
    for small in [false, true] {
        if small && names.is_empty() {
            break;
        }
        for c in now.children(new) {
            if (now.allocated[c as usize] < least) != small || now.is_gone(c) {
                continue;
            }
            let name = now.name(c);
            match names.get(name).copied().filter(|&t| then.is_dir(t) == now.is_dir(c)) {
                Some(t) => {
                    names.remove(name);
                    add(Some(t), Some(c), pairs);
                }
                None if !small => add(None, Some(c), pairs),
                None => {}
            }
        }
    }
    let mut gone: Vec<u32> = names.into_values().collect();
    gone.sort_unstable();
    gone.into_iter().for_each(|t| add(Some(t), None, pairs));
    (pairs[at].from, pairs[at].to) = (from, items.len());
}

/// Goes down from the first pair to what makes the difference.
fn explain(pairs: &[Pair], items: &[Item], (then, now): (&Tree, &Tree), least: u64) -> Vec<Change> {
    let floor = least.max(items[0].moves / SMALL);
    let inside = |at: usize| items[at].pair.map_or(0..0, |p| pairs[p].from..pairs[p].to);
    let is_folder = |i: usize| {
        let c = items[i].change;
        c.now.is_some_and(|n| now.is_dir(n)) || c.then.is_some_and(|n| then.is_dir(n))
    };
    let mut list = Vec::new();
    let mut todo = BinaryHeap::from([(items[0].moves, 0)]);
    while let Some((_, at)) = todo.pop() {
        let item = &items[at];
        let large = || inside(at).filter(|&i| items[i].moves >= floor);
        // One of many files does not say more than the folder that they are in,
        // but a few of them do.
        let mut files: Vec<u64> = large().filter(|&i| !is_folder(i)).map(|i| items[i].moves).collect();
        files.sort_unstable_by(|a, b| b.cmp(a));
        let told: u64 = large().filter(|&i| is_folder(i)).map(|i| items[i].moves).sum::<u64>()
            + files.iter().take(FEW).sum::<u64>();
        if at == 0 || told > item.moves / 4 * 3 {
            todo.extend(large().map(|i| (items[i].moves, i)));
        } else if item.change.more().unsigned_abs() >= floor {
            list.push(match item.change {
                c @ Change { then: None, now: Some(n), .. } => {
                    let n = only_file(now, n);
                    Change { now: Some(n), after: now.allocated[n as usize], ..c }
                }
                c @ Change { then: Some(t), now: None, .. } => {
                    let t = only_file(then, t);
                    Change { then: Some(t), before: then.allocated[t as usize], ..c }
                }
                c => c,
            });
        }
    }
    list
}

/// The file that is as good as everything in a folder, or the folder if there is none.
fn only_file(tree: &Tree, folder: u32) -> u32 {
    let mut at = folder;
    while tree.is_dir(at) {
        let most = tree.allocated[at as usize] / 10 * 9;
        match tree.children(at).find(|&c| tree.allocated[c as usize] > most && !tree.is_gone(c)) {
            Some(c) => at = c,
            None => return folder,
        }
    }
    at
}

/// Finds out what is not new or gone, but only somewhere else.
fn find_moved(then: &Tree, now: &Tree, least: u64, list: &mut [Change]) {
    let key = |tree: &Tree, n: u32| (tree.record[n as usize], tree.sequence[n as usize]);
    let find = |tree: &Tree, wanted: Vec<(u32, u16)>| {
        // Those of the file system itself have no number of their own.
        let mut found: HashMap<(u32, u16), Option<u32>> = wanted
            .into_iter()
            .filter(|&(record, sequence)| record < NONE - 2 && sequence != 0)
            .map(|k| (k, None))
            .collect();
        if found.is_empty() {
            return found;
        }
        let mut bits = [0u64; 1024];
        let place = |record: u32| ((record / 64 % 1024) as usize, 1u64 << (record % 64));
        for (record, _) in found.keys() {
            let (word, bit) = place(*record);
            bits[word] |= bit;
        }
        for (n, &record) in tree.record.iter().enumerate() {
            let (word, bit) = place(record);
            if bits[word] & bit != 0
                && let Some(at) = found.get_mut(&key(tree, n as u32))
                && tree.parent[n] != NONE
                && (at.is_none() || !tree.is_extra_link(n as u32))
            {
                *at = Some(n as u32);
            }
        }
        found
    };
    let new = list.iter().filter(|c| c.then.is_none()).filter_map(|c| Some(key(now, c.now?)));
    let was = find(then, new.collect());
    let gone = list.iter().filter(|c| c.now.is_none()).filter_map(|c| Some(key(then, c.then?)));
    let is = find(now, gone.collect());
    let same = |t: u32, n: u32| then.is_dir(t) == now.is_dir(n) && then.allocated[t as usize] >= least;
    for change in list {
        change.moved = match (change.then, change.now) {
            (None, Some(n)) => was.get(&key(now, n)).copied().flatten().filter(|&t| same(t, n)),
            (Some(t), None) => is.get(&key(then, t)).copied().flatten().filter(|&n| same(t, n)),
            _ => None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;

    const MB: u64 = 1 << 20;

    fn path(tree: &Tree, node: u32) -> String {
        let above = |&n: &u32| Some(tree.parent[n as usize]).filter(|&p| p != tree.root);
        let mut way: Vec<_> = std::iter::successors(Some(node), above)
            .map(|n| String::from_utf8_lossy(tree.name(n)).into_owned())
            .collect();
        way.reverse();
        way.join("/")
    }

    /// Each change as text: where, how much more, and where it was moved from or to.
    fn told(then: &Tree, now: &Tree, c: &Changes) -> Vec<String> {
        let line = |c: &Change| {
            let (at, moved) = match (c.then, c.now) {
                (Some(t), None) => (path(then, t), c.moved.map(|n| format!(" to {}", path(now, n)))),
                (t, Some(n)) => {
                    let was = c.moved.map(|n| format!(" from {}", path(then, n)));
                    (path(now, n), was.or(t.is_none().then(|| " new".to_owned())))
                }
                _ => unreachable!(),
            };
            format!("{at} {:+}{}", c.more() / MB as i64, moved.unwrap_or_default())
        };
        c.list.iter().map(line).collect()
    }

    /// `files` of a size each.
    fn fill(m: &mut Model, folder: u32, name: &str, files: u32, size: u64) -> Vec<u32> {
        (0..files).map(|i| m.create(folder, &format!("{name} {i}"), false, size)).collect()
    }

    #[test]
    fn it_goes_down_to_what_makes_the_difference() {
        let mut m = Model::new(1);
        let root = fx_ntfs::ROOT_RECORD;
        let users = m.create(root, "Users", true, 0);
        let anna = m.create(users, "Anna", true, 0);
        let [videos, downloads, temp] =
            ["Videos", "Downloads", "Temp"].map(|name| m.create(anna, name, true, 0));
        fill(&mut m, videos, "film", 3, 100 * MB);
        let film = m.create(downloads, "new film", false, 300 * MB);
        let games = m.create(root, "Games", true, 0);
        let old = m.create(games, "Old game", true, 0);
        fill(&mut m, old, "level", 8, 100 * MB);
        let small = fill(&mut m, temp, "piece", 200, 90_000);
        let log = m.create(temp, "log", false, 50 * MB);
        let then = m.tree();

        // Many files, a folder that is gone, one that is new, and a file that is elsewhere.
        fill(&mut m, videos, "clip", 9, 50 * MB);
        m.delete(old);
        let new = m.create(games, "New game", true, 0);
        fill(&mut m, new, "level", 9, 100 * MB);
        m.rename(film, anna, "film for later");
        small.into_iter().for_each(|f| m.resize(f, 500_000));
        m.resize(log, 0);
        let now = m.tree();
        let pruned = then.without_small(MB);
        assert!(
            pruned.len() < 40 && pruned.allocated[pruned.root as usize] == then.allocated[then.root as usize]
        );
        for then in [&then, &pruned] {
            let all = compare(then, &now, now.root, MB);
            assert_eq!(
                told(then, &now, &all),
                [
                    "Games/New game +900 new",
                    "Games/Old game -800",
                    "Users/Anna/Videos +450",
                    "Users/Anna/Downloads/new film -300 to Users/Anna/film for later",
                    "Users/Anna/film for later +300 from Users/Anna/Downloads/new film",
                    // The log is gone, but the small files have become larger.
                    "Users/Anna/Temp +28",
                ]
            );
            assert!(all.rest.unsigned_abs() < MB, "{}", all.rest);
        }
        // From nearby there is more to see.
        let find = |way: &[&str]| {
            let step = |at, name: &&str| now.children(at).find(|&c| now.name(c) == name.as_bytes());
            way.iter().try_fold(now.root, step).unwrap()
        };
        let near = compare(&pruned, &now, find(&["Users", "Anna", "Videos"]), MB);
        assert_eq!((near.list.len(), near.before.map(|b| b / MB)), (9, Some(300)));
        assert!(near.rest.unsigned_abs() < MB);
        // Nothing is known of what was there before if the folder is new.
        let inside = compare(&pruned, &now, find(&["Games", "New game"]), MB);
        assert_eq!((inside.before, inside.list.len()), (None, 9));
        assert!(inside.list.iter().all(|c| c.moved.is_none() && c.before == 0));
        assert_eq!(compare(&now, &now, now.root, MB).list, []);
    }

    #[test]
    fn a_few_files_say_more_than_their_folder() {
        let mut m = Model::new(1);
        let place = m.create(fx_ntfs::ROOT_RECORD, "Work", true, 0);
        let [old, moving, growing] = [("old film", 1500), ("moving", 900), ("growing", 400)]
            .map(|(n, mb)| m.create(place, n, false, mb * MB));
        let then = m.tree();
        m.delete(old);
        m.create(place, "new game", false, 4000 * MB);
        let deep = m.create(place, "deep", true, 0);
        let deeper = m.create(deep, "deeper", true, 0);
        m.rename(moving, deeper, "moved");
        m.resize(growing, 1000 * MB);
        let now = m.tree();
        assert_eq!(
            told(&then, &now, &compare(&then, &now, now.root, MB)),
            [
                "Work/new game +4000 new",
                "Work/old film -1500",
                "Work/moving -900 to Work/deep/deeper/moved",
                // The new folders are only there for this one.
                "Work/deep/deeper/moved +900 from Work/moving",
                "Work/growing +600",
            ]
        );
    }

    #[test]
    fn it_always_adds_up() {
        for seed in 0..60 {
            let mut m = Model::new(seed);
            (0..400).for_each(|_| m.step());
            let then = m.tree();
            (0..seed * 5).for_each(|_| m.step());
            let now = m.tree();
            for least in [0, 1, 30_000] {
                let pruned = then.without_small(least);
                for &n in now.folders_from_root().iter().step_by(3) {
                    let c = compare(&pruned, &now, n, least);
                    // Knowing more does not change what is said.
                    assert_eq!(told(&pruned, &now, &c), told(&then, &now, &compare(&then, &now, n, least)));
                    let sum: i64 = c.list.iter().map(Change::more).sum();
                    assert_eq!(c.after as i64 - c.before.unwrap_or(0) as i64, sum + c.rest);
                    for x in &c.list {
                        assert!(x.before == x.then.map_or(0, |t| pruned.allocated[t as usize]));
                        assert!(x.after == x.now.map_or(0, |n| now.allocated[n as usize]));
                        assert!(x.more() != 0 && (x.then.is_some() || x.now.is_some()));
                    }
                }
            }
        }
    }

    #[test]
    fn only_what_is_large_is_kept() {
        let mut m = Model::new(3);
        (0..2000).for_each(|_| m.step());
        let tree = m.tree();
        for least in [0, 1, 50_000, 1 << 40] {
            let part = tree.without_small(least);
            let mut todo: Vec<u32> = (part.root != NONE).then_some(tree.root).into_iter().collect();
            let mut large = 0;
            while let Some(n) = todo.pop() {
                large += 1;
                let same = tree.same_in(&part, n).expect("is there");
                assert_eq!(part.name(same), tree.name(n));
                assert_eq!(part.allocated[same as usize], tree.allocated[n as usize]);
                assert_eq!(part.record[same as usize], tree.record[n as usize]);
                todo.extend(tree.children(n).filter(|&c| tree.allocated[c as usize] >= least));
            }
            assert_eq!(large, part.len());
        }
    }
}
