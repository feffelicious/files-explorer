//! What the window shows: a folder tree, plus sizes per file type.

use crate::kinds::{self, Kind};
use fx_index::{NONE, Tree};

/// Age groups by last change, newest first.
pub const AGES: usize = 6;
pub const AGE_LABELS: [&str; AGES] =
    ["Past month", "Past 6 months", "Past year", "1 to 2 years ago", "2 to 5 years ago", "Over 5 years ago"];
const AGE_DAYS: [u64; AGES - 1] = [30, 182, 365, 730, 1826];
const DAY: u64 = 864_000_000_000;

#[derive(Clone, Copy, Default)]
struct Totals {
    kind: [u64; kinds::COUNT],
    age: [u64; AGES],
    /// The largest single file inside.
    file: u64,
}

pub struct Disk {
    pub label: String,
    pub tree: Tree,
    /// Capacity and bytes in use, when known.
    pub capacity: Option<(u64, u64)>,
    /// Type in the low four bits, age group in the high four.
    class: Vec<u8>,
    /// Index into `totals` for folders.
    slot: Vec<u32>,
    /// Bytes on disk by type and age, for each folder with everything inside it.
    totals: Vec<Totals>,
}

impl Disk {
    /// `now` is a Windows FILETIME.
    pub fn new(label: String, tree: Tree, now: u64) -> Self {
        let threads = std::thread::available_parallelism().map_or(4, usize::from).min(16);
        let mut class = vec![0u8; tree.len()];
        let chunk = tree.len().div_ceil(threads).max(1);
        let folders = std::thread::scope(|s| {
            for (i, class) in class.chunks_mut(chunk).enumerate() {
                let tree = &tree;
                s.spawn(move || {
                    for (n, class) in (i * chunk..).zip(class) {
                        let age = now.saturating_sub(tree.modified[n]) / DAY;
                        let group = AGE_DAYS.iter().take_while(|&&d| age > d).count() as u8;
                        *class = Kind::of(tree.name(n as u32)) as u8 | group << 4;
                    }
                });
            }
            tree.folders_from_root()
        });
        let mut slot = vec![NONE; tree.len()];
        for (i, &f) in folders.iter().enumerate() {
            slot[f as usize] = i as u32;
        }

        // First only what is directly inside each folder. Every thread goes
        // through all files, but only deals with its own range of folders.
        let mut totals = vec![Totals::default(); folders.len()];
        // Of everything directly inside, so that what is left is the folder's own.
        let mut inside = vec![0u64; folders.len()];
        let chunk = folders.len().div_ceil(threads).max(1);
        std::thread::scope(|s| {
            for (i, (totals, inside)) in totals.chunks_mut(chunk).zip(inside.chunks_mut(chunk)).enumerate() {
                let (tree, slot, class) = (&tree, &slot, &class);
                s.spawn(move || {
                    for (n, &parent) in tree.parent.iter().enumerate() {
                        let Some(&folder) = slot.get(parent as usize) else { continue };
                        let at = (folder as usize).wrapping_sub(i * chunk);
                        let Some(t) = totals.get_mut(at) else { continue };
                        let bytes = tree.allocated[n];
                        inside[at] += bytes;
                        if slot[n] == NONE {
                            t.kind[usize::from(class[n] & 15)] += bytes;
                            t.age[usize::from(class[n] >> 4)] += bytes;
                            t.file = t.file.max(bytes);
                        }
                    }
                });
            }
        });
        // Then upwards, from the last folder to the root.
        for (i, &f) in folders.iter().enumerate().rev() {
            let own = tree.allocated[f as usize].saturating_sub(inside[i]);
            totals[i].kind[Kind::Other as usize] += own;
            totals[i].age[usize::from(class[f as usize] >> 4)] += own;
            let t = totals[i];
            if let Some(&up) = slot.get(tree.parent[f as usize] as usize) {
                let up = &mut totals[up as usize];
                up.kind.iter_mut().zip(t.kind).for_each(|(a, b)| *a += b);
                up.age.iter_mut().zip(t.age).for_each(|(a, b)| *a += b);
                up.file = up.file.max(t.file);
            }
        }
        Self { label, tree, capacity: None, class, slot, totals }
    }

    pub fn is_folder(&self, node: u32) -> bool {
        self.slot[node as usize] != NONE
    }

    pub fn bytes(&self, node: u32) -> u64 {
        self.tree.allocated[node as usize]
    }

    pub fn by_kind(&self, node: u32) -> [u64; kinds::COUNT] {
        self.totals(node).kind
    }

    pub fn by_age(&self, node: u32) -> [u64; AGES] {
        self.totals(node).age
    }

    /// Bytes by type and age of what is inside a folder, without the folder's own.
    /// `total` is how much its contents occupy.
    pub fn inside(&self, folder: u32, total: u64) -> ([u64; kinds::COUNT], [u64; AGES]) {
        let own = self.bytes(folder).saturating_sub(total);
        let mut t = self.totals(folder);
        t.kind[Kind::Other as usize] -= own;
        t.age[usize::from(self.class[folder as usize] >> 4)] -= own;
        (t.kind, t.age)
    }

    /// Size of the largest file inside a folder, or of the file itself.
    pub fn largest_file(&self, node: u32) -> u64 {
        self.totals.get(self.slot[node as usize] as usize).map_or(self.bytes(node), |t| t.file)
    }

    fn totals(&self, node: u32) -> Totals {
        if let Some(t) = self.totals.get(self.slot[node as usize] as usize) {
            return *t;
        }
        let mut t = Totals::default();
        let class = self.class[node as usize];
        t.kind[usize::from(class & 15)] = self.bytes(node);
        t.age[usize::from(class >> 4)] = self.bytes(node);
        t
    }

    pub fn name(&self, node: u32) -> String {
        if node == self.tree.root {
            return self.label.clone();
        }
        String::from_utf8_lossy(self.tree.name(node)).into_owned()
    }

    /// From the root to `node`, both included.
    pub fn ancestors(&self, node: u32) -> Vec<u32> {
        let mut path = vec![node];
        let mut at = self.tree.parent[node as usize];
        while at != NONE {
            path.push(at);
            at = self.tree.parent[at as usize];
        }
        path.reverse();
        path
    }

    pub fn path(&self, node: u32) -> String {
        let shown = self.ancestors(node).into_iter().filter(|&n| n == node || !self.tree.is_group(n));
        shown.map(|n| self.name(n)).collect::<Vec<_>>().join("\\")
    }
}

/// Position of the largest total.
pub fn largest(totals: &[u64]) -> usize {
    totals.iter().enumerate().max_by_key(|(_, b)| **b).map_or(0, |(i, _)| i)
}

/// Units as Explorer uses them (1 KB = 1024 bytes), three significant digits.
pub fn size_text(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 999.5 && unit < 4 {
        value /= 1024.0;
        unit += 1;
    }
    let digits = if value < 9.995 { 2 } else { usize::from(value < 99.95) };
    format!("{value:.digits$} {}", ["KB", "MB", "GB", "TB", "PB"][unit])
}

pub fn count_text(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// A Windows FILETIME as year, month and day (UTC).
pub fn date_text(filetime: u64) -> Option<String> {
    let days = (filetime / 864_000_000_000) as i64 - 134_774;
    if filetime == 0 || days > 200_000 {
        return None;
    }
    // Days since 1970 to a civil date, by Howard Hinnant's algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(format!("{year}-{month:02}-{day:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_formats() {
        let gb = 1u64 << 30;
        assert_eq!(size_text(0), "0 bytes");
        assert_eq!(size_text(1024), "1.00 KB");
        assert_eq!(size_text(312 * gb), "312 GB");
        assert_eq!(size_text(1023 * gb), "1.00 TB");
        assert_eq!(size_text(98 * gb + gb / 2), "98.5 GB");
        assert_eq!(count_text(1_204_332), "1,204,332");
        assert_eq!(count_text(12), "12");
        assert_eq!(date_text(116_444_736_000_000_000).unwrap(), "1970-01-01");
        assert_eq!(date_text(133_536_384_000_000_000).unwrap(), "2024-02-29");
        assert_eq!(date_text(0), None);
        assert_eq!(date_text(u64::MAX), None);
    }

    #[test]
    fn totals_match_adding_up_every_file() {
        let disk = crate::synthetic::disk(20_000);
        for folder in disk.tree.folders_from_root() {
            let mut expected = Totals::default();
            let mut todo = vec![folder];
            while let Some(n) = todo.pop() {
                let class = disk.class[n as usize];
                let (mut kind, mut own) = (usize::from(class & 15), disk.bytes(n));
                if disk.is_folder(n) {
                    own -= disk.tree.children(n).map(|c| disk.bytes(c)).sum::<u64>();
                    kind = Kind::Other as usize;
                    todo.extend(disk.tree.children(n));
                } else {
                    expected.file = expected.file.max(own);
                }
                expected.kind[kind] += own;
                expected.age[usize::from(class >> 4)] += own;
            }
            let found = disk.totals(folder);
            assert!(found.kind == expected.kind && found.age == expected.age && found.file == expected.file);
        }
    }

    #[test]
    fn type_totals_add_up() {
        let disk = crate::synthetic::disk(50_000);
        let root = disk.tree.root;
        assert_eq!(disk.by_kind(root).iter().sum::<u64>(), disk.bytes(root));
        assert_eq!(disk.by_age(root).iter().sum::<u64>(), disk.bytes(root));
        assert!(disk.by_age(root).iter().all(|&b| b > 0));
        assert_eq!(disk.tree.totals.unplaced, 0);
        assert!((45_000..=55_000).contains(&disk.tree.len()), "{}", disk.tree.len());
    }
}
