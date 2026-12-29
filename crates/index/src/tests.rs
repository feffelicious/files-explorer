use super::*;
use fx_ntfs::{FileEntry, Part, ROOT_RECORD};
use std::collections::{BTreeMap, HashMap, HashSet};

fn link(b: &mut Batch, record: u32, parent: u32, sequence: u16, name: &str) {
    let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert!(b.push_link(record, parent, sequence, &utf16));
}

fn add(b: &mut Batch, record: u32, dir: bool, allocated: u64, links: &[(u32, u16, &str)]) {
    b.files.push(FileEntry {
        record,
        sequence: 1,
        is_dir: dir,
        attributes: 0x20,
        size: allocated / 2,
        allocated,
        ..Default::default()
    });
    for &(parent, sequence, name) in links {
        link(b, record, parent, sequence, name);
    }
}

fn node(t: &Tree, name: &str) -> usize {
    (0..t.len() as u32).find(|&n| t.name(n) == name.as_bytes()).unwrap() as usize
}

#[test]
fn sums_links_parts_and_orphans() {
    let mut a = Batch::default();
    let mut b = Batch::default();
    // Children come before parents, and in another batch, as happens on real disks.
    add(&mut a, 30, false, 100, &[(41, 1, "deep.bin")]);
    add(&mut a, 31, false, 40, &[(41, 1, "linked-b"), (40, 1, "linked-a")]);
    add(&mut a, 32, false, 7, &[(99, 1, "orphan")]);
    add(&mut a, 33, false, 9, &[(40, 2, "stale parent sequence")]);
    add(&mut a, 34, true, 5, &[(35, 1, "loop1")]);
    add(&mut a, 35, true, 5, &[(34, 1, "loop2")]);
    // A name for a file in the other batch, and one for a file that does not exist.
    link(&mut a, 42, 40, 1, "from an extension record");
    link(&mut a, 77, 40, 1, "nobody's");
    add(&mut b, 5, true, 1, &[(5, 1, ".")]);
    add(&mut b, 15, false, 11, &[]);
    add(&mut b, 40, true, 2, &[(5, 1, "dir")]);
    add(&mut b, 41, true, 3, &[(40, 1, "sub")]);
    add(&mut b, 42, false, 1000, &[]);
    b.parts.push(Part { base: 30, base_sequence: 1, size: Some(5000), allocated: 1000 });
    b.parts.push(Part { base: 30, base_sequence: 9, size: Some(1), allocated: 1 });
    b.parts.push(Part { base: 15, base_sequence: 1, size: None, allocated: 4 });
    b.unreadable.push(41);

    let t = Tree::build(vec![a, b]);
    assert_eq!(t.allocated[node(&t, "deep.bin")], 1100);
    assert_eq!(t.size[node(&t, "deep.bin")], 5000);
    assert_eq!(t.allocated[node(&t, "linked-a")], 40, "charged to the lowest folder record");
    assert_eq!(t.allocated[node(&t, "linked-b")], 0);
    assert!(t.is_extra_link(node(&t, "linked-b") as u32));
    assert_eq!(t.allocated[node(&t, "sub")], 1103);
    assert_eq!(t.allocated[node(&t, "dir")], 2145);
    assert_eq!(t.allocated[t.root as usize], 2146);
    assert_eq!(t.files[t.root as usize], 3);
    assert_eq!(t.unreadable, [node(&t, "sub") as u32]);

    assert_eq!((t.totals.files, t.totals.folders, t.totals.extra_links), (6, 5, 1));
    assert_eq!(t.totals.allocated, 2146 + 7 + 9 + 5 + 5 + 15);
    assert_eq!((t.totals.unplaced, t.totals.unplaced_allocated), (5, 41));
}

#[test]
fn empty_input() {
    let t = Tree::build(vec![]);
    assert!(t.is_empty());
    assert_eq!(t.root, NONE);
    let t = Tree::build_timed(vec![Batch::default(); 3], 8).0;
    assert!(t.is_empty());
}

#[test]
fn hard_links_are_charged_outside_the_component_store() {
    let mut b = Batch::default();
    add(&mut b, 5, true, 0, &[(5, 1, ".")]);
    add(&mut b, 30, true, 0, &[(5, 1, "windows")]);
    add(&mut b, 31, true, 0, &[(30, 1, "WinSxS")]);
    add(&mut b, 32, true, 0, &[(31, 1, "amd64_component")]);
    add(&mut b, 90, true, 0, &[(30, 1, "System32")]);
    // Elsewhere the name means nothing.
    add(&mut b, 33, true, 0, &[(90, 1, "WinSxS")]);
    add(&mut b, 100, false, 8, &[(32, 1, "store name"), (90, 1, "real name")]);
    add(&mut b, 101, false, 16, &[(90, 1, "higher folder"), (33, 1, "lower folder")]);
    add(&mut b, 102, false, 32, &[(32, 1, "only in store"), (31, 1, "also only in store")]);
    let t = Tree::build(vec![b]);
    let at = |name| t.allocated[node(&t, name)];
    assert_eq!((at("store name"), at("real name")), (0, 8));
    assert_eq!((at("higher folder"), at("lower folder")), (0, 16));
    assert_eq!((at("only in store"), at("also only in store")), (0, 32));
    assert_eq!(at("windows"), 56);
}

#[test]
fn system_files_get_a_folder_of_their_own() {
    let mut b = Batch::default();
    add(&mut b, 0, false, 100, &[(5, 1, "$MFT")]);
    add(&mut b, 5, true, 1, &[(5, 1, ".")]);
    add(&mut b, 11, true, 0, &[(5, 1, "$Extend")]);
    add(&mut b, 24, false, 10, &[(11, 1, "$Quota")]);
    add(&mut b, 40, false, 1000, &[(5, 1, "$Recycle.Bin")]);
    let t = Tree::build(vec![b]);
    let group = node(&t, SYSTEM_GROUP);
    assert!(t.is_group(group as u32) && t.is_dir(group as u32));
    assert_eq!(t.parent[group], t.root);
    assert_eq!((t.allocated[group], t.files[group]), (110, 2));
    assert_eq!(t.parent[node(&t, "$MFT")], group as u32);
    assert_eq!(t.parent[node(&t, "$Recycle.Bin")], t.root);
    assert_eq!(t.allocated[t.root as usize], 1111);
    assert_eq!((t.totals.folders, t.totals.unplaced, t.totals.unplaced_allocated), (2, 0, 0));
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % u64::from(n)) as u32
    }
}

/// Records in many batches with everything that can go wrong: links and sizes
/// from extension records, orphans, loops, stale folders, missing names.
fn messy(count: u32, seed: u64) -> Vec<Batch> {
    let mut rng = Random(seed);
    let mut batches = vec![Batch::default(); 40];
    let is_dir = |r: u32| r == ROOT_RECORD || (r >= 30 && r.is_multiple_of(7));
    for record in (0..12).chain(24..count) {
        let b = (record * 40 / count) as usize;
        let names = match rng.below(20) {
            0 if !is_dir(record) => 0,
            1 if !is_dir(record) => 2 + rng.below(4),
            _ => 1,
        };
        let links: Vec<(u32, u16, String)> = (0..names)
            .map(|i| {
                let parent = match rng.below(60) {
                    _ if record < 12 => ROOT_RECORD,
                    0 => rng.below(count + 50),
                    // Folders further down make loops possible.
                    1 => rng.below(count) / 7 * 7,
                    _ => match rng.below(record) / 7 * 7 {
                        ..35 => ROOT_RECORD,
                        folder => folder,
                    },
                };
                let name = ["Windows", "WinSxS", "a", "ö", "日本"][rng.below(5) as usize];
                (parent, 1 + u16::from(rng.below(100) == 0), format!("{name}{}", ["", "x"][(i % 2) as usize]))
            })
            .collect();
        let links: Vec<_> = links.iter().map(|(p, s, n)| (*p, *s, n.as_str())).collect();
        let far = rng.below(40) as usize;
        let own = if rng.below(10) == 0 { rng.below(links.len() as u32 + 1) as usize } else { links.len() };
        add(&mut batches[b], record, is_dir(record), u64::from(rng.below(1000)), &links[..own]);
        for &(parent, sequence, name) in &links[own..] {
            link(&mut batches[far], record, parent, sequence, name);
        }
        if rng.below(15) == 0 {
            let size = (rng.below(2) == 0).then_some(7);
            let part =
                Part { base: record, base_sequence: 1 + (rng.below(9) / 8) as u16, size, allocated: 5 };
            batches[far].parts.push(part);
        }
    }
    batches
}

/// The same result, worked out in the most direct way: size, size on disk and files of each path.
fn reference(batches: &[Batch]) -> (BTreeMap<String, (u64, u64, u32)>, u64, u64) {
    let mut files: HashMap<u32, FileEntry> =
        batches.iter().flat_map(|b| &b.files).map(|f| (f.record, *f)).collect();
    for p in batches.iter().flat_map(|b| &b.parts) {
        if let Some(f) = files.get_mut(&p.base).filter(|f| f.sequence == p.base_sequence) {
            f.allocated += p.allocated;
            f.size = p.size.unwrap_or(f.size);
        }
    }
    // Every name in node order: record, folder, folder's sequence, name.
    let mut names = Vec::new();
    for b in batches {
        for l in &b.links {
            let name = &b.names[l.name_offset as usize..][..usize::from(l.name_len)];
            names.push((l.record, l.parent, l.parent_sequence, String::from_utf8_lossy(name).into_owned()));
        }
    }
    let folder: HashMap<u32, usize> =
        names.iter().enumerate().filter(|(_, n)| files[&n.0].is_dir).map(|(i, n)| (n.0, i)).collect();
    // From a name to the root, ignoring sequence numbers if asked to.
    let path = |i: usize, strict: bool| -> Option<Vec<usize>> {
        let (mut at, mut path, mut seen) = (i, vec![i], HashSet::new());
        while names[at].0 != ROOT_RECORD {
            let up = *folder.get(&names[at].1)?;
            if !seen.insert(up) || (strict && files[&names[up].0].sequence != names[at].2) {
                return None;
            }
            at = up;
            path.push(at);
        }
        path.reverse();
        Some(path)
    };
    let store = names.iter().position(|n| {
        n.1 == ROOT_RECORD && n.0 != ROOT_RECORD && files[&n.0].is_dir && n.3.eq_ignore_ascii_case("windows")
    });
    let store = store.and_then(|w| {
        names
            .iter()
            .position(|n| n.1 == names[w].0 && files[&n.0].is_dir && n.3.eq_ignore_ascii_case("winsxs"))
    });
    let mut best: HashMap<u32, (bool, u32, &str, usize)> = HashMap::new();
    for (i, n) in names.iter().enumerate() {
        let folder_path = folder.get(&n.1).and_then(|&f| path(f, false));
        let in_store = store.is_some_and(|s| folder_path.is_some_and(|p| p.contains(&s)));
        let rank = (in_store, n.1, n.3.as_str(), i);
        best.entry(n.0).and_modify(|b| *b = (*b).min(rank)).or_insert(rank);
    }
    let mut out = BTreeMap::new();
    let mut placed = 0;
    for (i, n) in names.iter().enumerate() {
        let Some(path) = path(i, true) else { continue };
        let f = files[&n.0];
        if best[&n.0].3 != i {
            continue;
        }
        placed += 1;
        let mut key = String::new();
        for &step in &path {
            key += &format!("/{}:{}", names[step].0, names[step].3);
            let e = out.entry(key.clone()).or_insert((0, 0, 0));
            *e = (e.0 + f.size, e.1 + f.allocated, e.2 + u32::from(!f.is_dir));
        }
    }
    (out, placed, files.values().map(|f| f.allocated).sum())
}

#[test]
fn agrees_with_the_direct_way_for_any_number_of_threads() {
    for (count, seed) in [(300, 1), (2000, 2), (2000, 3), (30_000, 4)] {
        let batches = messy(count, seed);
        let t = Tree::build_timed(batches.clone(), 1).0;
        for threads in [2, 7, 64] {
            assert!(t == Tree::build_timed(batches.clone(), threads).0, "{count} {seed} {threads}");
        }
        let (expected, placed, allocated) = reference(&batches);
        assert!(expected.len() > count as usize / 4, "{} of {count} have a place", expected.len());
        assert_eq!(t.totals.allocated, allocated);
        assert_eq!(t.totals.files + t.totals.folders - t.totals.unplaced, placed);

        let mut found = BTreeMap::new();
        let mut todo = vec![(t.root, String::new())];
        while let Some((n, above)) = todo.pop() {
            let i = n as usize;
            let key = if t.is_group(n) {
                above
            } else {
                let key = format!("{above}/{}:{}", t.record[i], String::from_utf8_lossy(t.name(n)));
                if !t.is_extra_link(n) {
                    found.insert(key.clone(), (t.size[i], t.allocated[i], t.files[i]));
                }
                key
            };
            todo.extend(t.children(n).map(|c| (c, key.clone())));
        }
        assert!(found == expected, "{count} {seed}");

        let order = t.folders_from_root();
        let place: HashMap<u32, usize> = order.iter().enumerate().map(|(i, &n)| (n, i)).collect();
        let mut reached = vec![t.root];
        for i in 0.. {
            let Some(&n) = reached.get(i) else { break };
            assert!(n == t.root || place[&n] > place[&t.parent[n as usize]]);
            reached.extend(t.children(n).filter(|&c| t.is_dir(c)));
        }
        assert_eq!((reached.len(), place.len()), (order.len(), order.len()));
    }
}
