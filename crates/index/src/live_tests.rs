//! Thousands of random file operations, after which the tree must be the same
//! as a new one.

use super::*;
use crate::Totals;
use crate::model::Model;
use std::collections::{BTreeMap, BTreeSet};

type Facts = (u32, u16, u32, u64, u64, u64, u32);

fn facts(t: &Tree, node: u32) -> Facts {
    let n = node as usize;
    (t.record[n], t.sequence[n], t.attributes[n], t.modified[n], t.size[n], t.allocated[n], t.files[n])
}

/// Everything that can be reached from the root, by path.
fn contents(t: &Tree) -> BTreeMap<String, Facts> {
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
fn check(t: &Tree) {
    let mut listed = vec![false; t.len()];
    for n in 0..t.len() as u32 {
        if t.record[n as usize] == DEAD {
            assert!(
                t.name(n).is_empty() && t.parent[n as usize] == NONE && t.first_child[n as usize] == NONE
            );
            continue;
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
}

/// Whatever looks different must have been reported.
fn check_report(before: &[(Facts, u32, Vec<u8>)], t: &Tree, a: &Applied) {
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

fn run(seed: u64, steps: usize) {
    let mut model = Model::new(seed);
    for _ in 0..200 {
        model.step();
    }
    let mut tree = model.tree();
    let mut live = Live::new(&tree);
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
        if position < model.end() {
            continue;
        }
        let fresh = model.tree();
        assert_eq!(contents(&tree), contents(&fresh), "seed {seed}, step {step}");
        assert_eq!(
            (&tree.totals, &tree.lost),
            (&Totals { stats: tree.totals.stats, ..fresh.totals }, &fresh.lost)
        );
        assert_eq!(live.wasted, tree.names.len() - fresh.names.len());
        assert_eq!(tree.len() - tree.dead as usize, fresh.len());
        // It must also be possible to go on from the tree alone.
        let again = Live::new(&tree);
        let used = |l: &Live| l.nodes.iter().rposition(|&n| n != NONE).map(|last| l.nodes[..=last].to_vec());
        assert!(used(&again) == used(&live), "seed {seed}, step {step}");
        assert_eq!((again.wasted, again.misplaced), (live.wasted, 0));
        assert_eq!(again.free.len(), live.free.len());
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
                    run(seed, 300);
                }
            });
        }
    });
}
