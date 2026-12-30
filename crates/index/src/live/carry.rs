//! Goes on with another tree of the same drive, after it had to be read again
//! while someone looks at it.

use super::gone::{Kept, LARGE, MOST, lower, plus};
use super::{Applied, Live, NONE, Numbers, above, own};
use crate::{GONE, Gone, Tree};
use std::collections::{HashMap, HashSet};

/// The nodes of `tree` whose files and folders are not in another one of the same drive.
fn only_in(tree: &Tree, other: &Tree, others: &Live) -> Vec<u32> {
    let threads = std::thread::available_parallelism().map_or(4, usize::from).min(16);
    let chunk = tree.len().div_ceil(threads).max(1);
    let look = |from: usize| {
        let all = from..(from + chunk).min(tree.len());
        let is_missing = |&n: &usize| {
            let same = |o: u32| other.sequence[o as usize] == tree.sequence[n];
            tree.record[n] < GONE && !others.node(tree.record[n]).is_some_and(same)
        };
        all.filter(is_missing).map(|n| n as u32).collect::<Vec<_>>()
    };
    std::thread::scope(|s| {
        let parts: Vec<_> = (0..tree.len()).step_by(chunk).map(|from| s.spawn(move || look(from))).collect();
        parts.into_iter().flat_map(|p| p.join().expect("only looks at them")).collect()
    })
}

fn recycle_bin(tree: &Tree) -> Option<u32> {
    tree.children(tree.root).find(|&n| tree.name(n).eq_ignore_ascii_case(b"$Recycle.Bin"))
}

/// Something of the earlier tree that is to keep its place.
struct Mark {
    /// Its node there.
    before: u32,
    was: Gone,
}

impl Live {
    /// Takes over from another look at the same drive, that has seen it until
    /// just now. What had gone there is still gone, and what is not here any
    /// more has gone since. Does nothing if that look did not keep such things.
    pub fn carry_over(&mut self, tree: &mut Tree, before: &Tree, then: &Live) -> Applied {
        let mut applied = Applied::default();
        let Some(old) = &then.kept else { return applied };
        let missing: HashSet<u32> = only_in(before, tree, self).into_iter().collect();
        let new = only_in(tree, before, then);
        let still_new = old.new.iter().filter(|n| !missing.contains(n));
        let still_new = still_new.filter_map(|&n| {
            let record = before.record[n as usize];
            let Some(names) = self.several.get(&record) else { return self.node(record) };
            let place = (then.folder_of(before, n), before.name(n));
            names.iter().copied().find(|&m| (self.folder_of(tree, m), tree.name(m)) == place)
        });
        let new = new.into_iter().chain(still_new).collect();

        let bin = recycle_bin(tree);
        let in_bin = |n: u32| bin.is_some() && above(tree, n).any(|a| Some(a) == bin);
        let mut marks: Vec<Mark> = Vec::new();
        // Everything goes with the outermost folder that is gone as well.
        let mut together: HashMap<u32, Numbers> = HashMap::new();
        let outermost = |n: u32| above(before, n).take_while(|a| missing.contains(a)).last();
        for &n in &missing {
            let numbers = own(before, n);
            plus(together.entry(outermost(n).unwrap_or(n)).or_default(), numbers);
        }
        for (&n, was) in &before.gone {
            match outermost(before.parent[n as usize]) {
                Some(folder) => {
                    plus(together.entry(folder).or_default(), (was.size, was.allocated, was.files))
                }
                None => {
                    let recycled = was.recycled && self.node(was.record).is_some_and(in_bin);
                    marks.push(Mark { before: n, was: Gone { recycled, ..*was } });
                }
            }
        }
        let mut rest = HashMap::new();
        for (&folder, &numbers) in &old.rest {
            if let Some(folder) = outermost(folder) {
                plus(together.entry(folder).or_default(), numbers);
            } else if let Some(here) = self.node(before.record[folder as usize]) {
                rest.insert(here, numbers);
            }
        }
        let gone = |n: u32, (size, allocated, files): Numbers, recycled| Gone {
            record: before.record[n as usize],
            size,
            allocated,
            files,
            folder: before.is_dir(n),
            recycled,
        };
        marks.extend(together.into_iter().map(|(n, all)| Mark { before: n, was: gone(n, all, false) }));

        // What has gone to the Recycle Bin since is there under another name.
        let then_bin = recycle_bin(before);
        let was_in_bin = |n: u32| then_bin.is_some() && above(before, n).any(|a| Some(a) == then_bin);
        let mut todo: Vec<u32> = bin.into_iter().collect();
        while let Some(at) = todo.pop() {
            for n in tree.children(at) {
                let same = |&o: &u32| before.sequence[o as usize] == tree.sequence[n as usize];
                match then.node(tree.record[n as usize]).filter(same) {
                    Some(o) if !was_in_bin(o) => {
                        let o_ = o as usize;
                        let numbers = (before.size[o_], before.allocated[o_], before.files[o_]);
                        marks.push(Mark { before: o, was: gone(o, numbers, true) });
                    }
                    _ => todo.push(n),
                }
            }
        }

        // The folder here that each one was in, if it can be seen.
        let place = |m: &Mark| {
            let folder = before.parent[m.before as usize];
            let record = *before.record.get(folder as usize)?;
            let here = self.node(record).filter(|&f| tree.is_dir(f))?;
            let same = before.sequence[folder as usize] == tree.sequence[here as usize];
            (same && above(tree, here).last() == Some(tree.root) && !in_bin(here)).then_some(here)
        };
        let seen = |m: &Mark| m.was.allocated >= LARGE || !old.new.contains(&m.before);
        let mut places: HashMap<u32, HashMap<Vec<u8>, Mark>> = HashMap::new();
        for mark in marks.into_iter().filter(seen) {
            if let Some(folder) = place(&mark) {
                places.entry(folder).or_default().insert(lower(before.name(mark.before)), mark);
            }
        }
        // Another file with the same name takes the place.
        for (&folder, names) in &mut places {
            for n in tree.children(folder) {
                names.remove(&lower(tree.name(n)));
            }
        }
        let all = places.into_iter().flat_map(|(f, names)| names.into_values().map(move |m| (f, m)));
        let mut all: Vec<(u32, Mark)> = all.collect();
        all.sort_unstable_by_key(|(_, m)| (std::cmp::Reverse(m.was.allocated), m.before));
        self.kept = Some(Kept { new, rest, ..Kept::default() });
        for (i, (folder, mark)) in all.into_iter().enumerate() {
            let n = mark.before as usize;
            if i < MOST {
                let about = (before.attributes[n], before.modified[n]);
                self.leave(tree, folder, before.name(mark.before), about, mark.was, &mut applied);
            } else if let Some(kept) = &mut self.kept {
                kept.leave_out(folder, &mark.was);
            }
        }
        applied.added.sort_unstable();
        applied.folders.sort_unstable();
        applied.folders.dedup();
        debug_assert!(!applied.folders.contains(&NONE));
        applied
    }
}
