//! What the window shows: a folder tree, plus sizes per file type.

use crate::kinds::{self, Kind};
use crate::query::Query;
use fx_index::{NONE, Tree};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::SystemTime;

/// Age groups by last change, newest first.
pub const AGES: usize = 6;
pub const AGE_LABELS: [&str; AGES] =
    ["Past month", "Past 6 months", "Past year", "1 to 2 years ago", "2 to 5 years ago", "Over 5 years ago"];
const AGE_DAYS: [u64; AGES - 1] = [30, 182, 365, 730, 1826];
const DAY: u64 = 864_000_000_000;

/// Numbers about one folder with everything inside it: bytes on disk by type,
/// then by age, then what the constants say. They are plain integers because
/// memory for those comes cleared from the system, so that folders where
/// nothing matches cost no time.
type Sums = [u64; WIDTH];
/// The largest single file. All others are sums.
const LARGEST: usize = kinds::COUNT + AGES;
/// Length of all files.
const LENGTH: usize = LARGEST + 1;
/// How many files, plus [`FOLDER`] for each folder.
const COUNTS: usize = LENGTH + 1;
const WIDTH: usize = COUNTS + 1;
const FOLDER: u64 = 1 << 32;

fn add(sums: &mut Sums, bytes: u64, class: u8) {
    sums[usize::from(class & 15)] += bytes;
    sums[kinds::COUNT + usize::from(class >> 4)] += bytes;
}

/// The filter lets it through by itself.
const MATCHES: u8 = 1;
/// Something in this folder matches.
const LEADS: u8 = 2;

/// Marks files in `Fixed::slot`. The rest is large enough to be out of range if there is no folder.
const FILE: u32 = 1 << 31;

/// What stays the same whatever the filter.
struct Fixed {
    /// Type in the low four bits, age group in the high four.
    class: Vec<u8>,
    /// For a folder its place in `folders`. For a file that of the folder it
    /// is in, plus [`FILE`]: looking it up each time would be slow.
    slot: Vec<u32>,
    /// Every folder after the one it is in.
    folders: Vec<u32>,
    /// For each folder, the place of the one it is in. [`NONE`] for the root.
    above: Vec<u32>,
    /// What each folder takes up itself, without what is inside.
    own: Vec<u64>,
}

/// A drive or folder, or the part of it that a filter lets through. Both share
/// the same tree, so a file has the same number in both.
pub struct Disk {
    /// No other disk has the same. Tells the panes when to start over.
    pub id: u64,
    pub label: String,
    pub tree: Arc<Tree>,
    /// Capacity and bytes in use, when known.
    pub capacity: Option<(u64, u64)>,
    fixed: Arc<Fixed>,
    /// What the filter lets through: [`MATCHES`] and [`LEADS`].
    shown: Option<Vec<u8>>,
    /// For each folder, by its place.
    sums: Vec<Sums>,
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Relaxed)
}

pub fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, usize::from).min(16)
}

impl Disk {
    /// `now` is a Windows FILETIME.
    pub fn new(label: String, tree: Tree, now: u64) -> Self {
        let mut class = vec![0u8; tree.len()];
        let chunk = tree.len().div_ceil(threads()).max(1);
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
        for n in 0..tree.len() {
            if slot[n] & FILE != 0 {
                slot[n] = slot.get(tree.parent[n] as usize).map_or(NONE, |&s| s | FILE);
            }
        }
        go_by_place(&tree, &label, &folders, &slot, &mut class);

        let mut own: Vec<u64> = folders.iter().map(|&f| tree.allocated[f as usize]).collect();
        let chunk = folders.len().div_ceil(threads()).max(1);
        std::thread::scope(|s| {
            for (i, own) in own.chunks_mut(chunk).enumerate() {
                let (tree, slot) = (&tree, &slot);
                s.spawn(move || {
                    for (n, &s) in slot.iter().enumerate() {
                        let folder = if s & FILE != 0 {
                            s & !FILE
                        } else {
                            slot.get(tree.parent[n] as usize).copied().unwrap_or(NONE)
                        };
                        if let Some(own) = own.get_mut((folder as usize).wrapping_sub(i * chunk)) {
                            *own = own.saturating_sub(tree.allocated[n]);
                        }
                    }
                });
            }
        });
        let place = |&f: &u32| slot.get(tree.parent[f as usize] as usize).copied().unwrap_or(NONE);
        let above = folders.iter().map(place).collect();
        let fixed = Fixed { class, slot, folders, above, own };
        let (sums, _) = add_up(&tree, &fixed, None);
        Self {
            id: next_id(),
            label,
            tree: Arc::new(tree),
            capacity: None,
            fixed: Arc::new(fixed),
            shown: None,
            sums,
        }
    }

    /// The part that the query lets through. Nothing if `stop` is set before it is done.
    pub fn filter(&self, query: &Query, stop: &AtomicBool) -> Option<Self> {
        let matches = query.matches(self, stop)?;
        let mut shown: Vec<u8> = matches.into_iter().map(|m| if m { MATCHES } else { 0 }).collect();
        if stop.load(Relaxed) {
            return None;
        }
        let (sums, leads) = add_up(&self.tree, &self.fixed, Some(&shown));
        for (&f, leads) in self.fixed.folders.iter().zip(leads) {
            shown[f as usize] |= if leads { LEADS } else { 0 };
        }
        Some(Self {
            id: next_id(),
            label: self.label.clone(),
            tree: self.tree.clone(),
            capacity: self.capacity,
            fixed: self.fixed.clone(),
            shown: Some(shown),
            sums,
        })
    }

    pub fn is_filtered(&self) -> bool {
        self.shown.is_some()
    }

    /// Whether the filter lets it through, or something inside it.
    pub fn is_shown(&self, node: u32) -> bool {
        self.shown.as_ref().is_none_or(|s| s[node as usize] != 0)
    }

    /// Every folder after the one it is in.
    pub fn folders(&self) -> &[u32] {
        &self.fixed.folders
    }

    /// The folder's place in `folders`.
    pub fn slot(&self, folder: u32) -> Option<usize> {
        self.fixed.slot.get(folder as usize).filter(|&&s| s & FILE == 0).map(|&s| s as usize)
    }

    pub fn is_folder(&self, node: u32) -> bool {
        self.fixed.slot[node as usize] & FILE == 0
    }

    /// What is directly inside a folder.
    pub fn children(&self, folder: u32) -> impl Iterator<Item = u32> {
        self.tree.children(folder).filter(|&c| self.is_shown(c))
    }

    /// Size on disk.
    pub fn bytes(&self, node: u32) -> u64 {
        if self.shown.is_none() {
            return self.tree.allocated[node as usize];
        }
        match self.slot(node) {
            Some(slot) => self.sums[slot][..kinds::COUNT].iter().sum(),
            None if self.is_shown(node) => self.tree.allocated[node as usize],
            None => 0,
        }
    }

    /// Length of the file, or of all files in a folder.
    pub fn size(&self, node: u32) -> u64 {
        self.slot(node).map_or(self.tree.size[node as usize], |s| self.sums[s][LENGTH])
    }

    /// How many files there are in a folder.
    pub fn files(&self, node: u32) -> u32 {
        self.slot(node).map_or(1, |s| (self.sums[s][COUNTS] % FOLDER) as u32)
    }

    /// How many folders there are in a folder.
    pub fn folders_in(&self, node: u32) -> u32 {
        self.slot(node).map_or(0, |s| (self.sums[s][COUNTS] / FOLDER) as u32)
    }

    pub fn kind(&self, node: u32) -> Kind {
        Kind::from_index(self.fixed.class[node as usize] & 15)
    }

    pub fn by_kind(&self, node: u32) -> [u64; kinds::COUNT] {
        self.kinds_and_ages(node).0
    }

    pub fn by_age(&self, node: u32) -> [u64; AGES] {
        self.kinds_and_ages(node).1
    }

    /// Bytes by type and age of what is inside a folder, without the folder's own.
    /// `total` is how much its contents occupy.
    pub fn inside(&self, folder: u32, total: u64) -> ([u64; kinds::COUNT], [u64; AGES]) {
        let own = self.bytes(folder).saturating_sub(total);
        let (mut kinds, mut ages) = self.kinds_and_ages(folder);
        kinds[Kind::Other as usize] -= own;
        ages[usize::from(self.fixed.class[folder as usize] >> 4)] -= own;
        (kinds, ages)
    }

    /// Size of the largest file inside a folder, or of the file itself.
    pub fn largest_file(&self, node: u32) -> u64 {
        self.slot(node).map_or_else(|| self.bytes(node), |s| self.sums[s][LARGEST])
    }

    fn kinds_and_ages(&self, node: u32) -> ([u64; kinds::COUNT], [u64; AGES]) {
        let sums = self.slot(node).map_or_else(
            || {
                let mut sums = Sums::default();
                add(&mut sums, self.bytes(node), self.fixed.class[node as usize]);
                sums
            },
            |s| self.sums[s],
        );
        (std::array::from_fn(|i| sums[i]), std::array::from_fn(|i| sums[kinds::COUNT + i]))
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

/// Sums for every folder of what matches, and whether there is anything of it inside.
fn add_up(tree: &Tree, fixed: &Fixed, shown: Option<&[u8]>) -> (Vec<Sums>, Vec<bool>) {
    let Fixed { class, slot, folders, above, own } = fixed;
    let matches = |n: usize| shown.is_none_or(|s| s[n] & MATCHES != 0);
    let mut sums = vec![[0; WIDTH]; folders.len()];
    let mut leads = vec![false; folders.len()];
    // First only what is directly inside each folder. Every thread goes
    // through all files, but only deals with its own range of folders.
    let chunk = folders.len().div_ceil(threads()).max(1);
    std::thread::scope(|s| {
        for (i, (sums, leads)) in sums.chunks_mut(chunk).zip(leads.chunks_mut(chunk)).enumerate() {
            s.spawn(move || {
                for (n, &folder) in slot.iter().enumerate() {
                    if folder & FILE == 0 {
                        continue;
                    }
                    let at = ((folder & !FILE) as usize).wrapping_sub(i * chunk);
                    let Some(sums) = sums.get_mut(at) else { continue };
                    if !matches(n) {
                        continue;
                    }
                    leads[at] = true;
                    let bytes = tree.allocated[n];
                    add(sums, bytes, class[n]);
                    sums[LARGEST] = sums[LARGEST].max(bytes);
                    sums[LENGTH] += tree.size[n];
                    sums[COUNTS] += u64::from(tree.files[n]);
                }
            });
        }
    });
    // Then upwards, from the last folder to the root.
    for (i, &f) in folders.iter().enumerate().rev() {
        let itself = matches(f as usize);
        if !itself && !leads[i] {
            continue;
        }
        if itself && own[i] > 0 {
            add(&mut sums[i], own[i], class[f as usize] & 0xF0 | Kind::Other as u8);
        }
        let done = sums[i];
        if let Some(up) = sums.get_mut(above[i] as usize) {
            leads[above[i] as usize] = true;
            let largest = up[LARGEST].max(done[LARGEST]);
            up.iter_mut().zip(done).for_each(|(a, b)| *a += b);
            up[LARGEST] = largest;
            up[COUNTS] += FOLDER;
        }
    }
    (sums, leads)
}

/// Games and programs have their own file types, which no list can cover. So
/// what has no known type goes by the folder it is in.
fn go_by_place(tree: &Tree, label: &str, folders: &[u32], slot: &[u32], class: &mut [u8]) {
    let mut place = vec![Kind::Other; folders.len()];
    for (i, &f) in folders.iter().enumerate() {
        let parent = tree.parent[f as usize];
        place[i] = if f == tree.root {
            let parts = label.split(['\\', '/']).enumerate();
            parts.fold(Kind::Other, |kind, (i, name)| Kind::of_place(name.as_bytes(), i == 1).unwrap_or(kind))
        } else {
            let top = parent == tree.root && label.ends_with(':');
            let above = slot.get(parent as usize).map_or(Kind::Other, |&s| place[s as usize]);
            Kind::of_place(tree.name(f), top).unwrap_or(above)
        };
    }
    let chunk = class.len().div_ceil(threads()).max(1);
    std::thread::scope(|s| {
        for (i, class) in class.chunks_mut(chunk).enumerate() {
            let place = &place;
            s.spawn(move || {
                for (n, class) in (i * chunk..).zip(class) {
                    if *class & 15 == Kind::Other as u8
                        && slot[n] & FILE != 0
                        && let Some(&place) = place.get((slot[n] & !FILE) as usize)
                    {
                        *class = *class & 0xF0 | place as u8;
                    }
                }
            });
        }
    });
}

/// The time as a Windows FILETIME: 100 ns steps since 1601.
pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    (since.as_nanos() / 100) as u64 + 116_444_736_000_000_000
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
            let mut expected = Sums::default();
            let (mut todo, mut folders) = (vec![folder], 0);
            while let Some(n) = todo.pop() {
                let class = disk.fixed.class[n as usize];
                let (mut kind, mut own) = (usize::from(class & 15), disk.bytes(n));
                if disk.is_folder(n) {
                    own -= disk.children(n).map(|c| disk.bytes(c)).sum::<u64>();
                    kind = Kind::Other as usize;
                    todo.extend(disk.children(n));
                } else {
                    expected[LARGEST] = expected[LARGEST].max(own);
                }
                expected[kind] += own;
                expected[kinds::COUNT + usize::from(class >> 4)] += own;
                if n != folder && disk.is_folder(n) {
                    folders += 1;
                }
            }
            let found = disk.sums[disk.slot(folder).unwrap()];
            assert_eq!(found[..=LARGEST], expected[..=LARGEST]);
            assert_eq!(disk.folders_in(folder), folders);
            assert_eq!(disk.files(folder), disk.tree.files[folder as usize]);
            assert_eq!(disk.size(folder), disk.tree.size[folder as usize]);
        }
    }

    #[test]
    fn a_filter_counts_what_matches_and_nothing_else() {
        let disk = crate::synthetic::disk(20_000);
        for text in
            ["archive", "type:video", "ext:pak size:>1GB", "node_modules", "-type:other", "nothing like it"]
        {
            let query = Query::parse(text).unwrap();
            let matches = query.matches(&disk, &AtomicBool::new(false)).unwrap();
            let part = disk.filter(&query, &AtomicBool::new(false)).unwrap();
            assert!(part.id != disk.id && part.is_filtered());
            for &folder in disk.folders() {
                let (mut bytes, mut files, mut any) = (0, 0, false);
                let mut todo = vec![folder];
                while let Some(n) = todo.pop() {
                    any |= matches[n as usize];
                    if disk.is_folder(n) {
                        todo.extend(disk.children(n));
                        if matches[n as usize] {
                            bytes += disk.bytes(n) - disk.children(n).map(|c| disk.bytes(c)).sum::<u64>();
                        }
                    } else if matches[n as usize] {
                        bytes += disk.bytes(n);
                        files += disk.tree.files[n as usize];
                    }
                }
                assert_eq!((part.bytes(folder), part.files(folder)), (bytes, files), "{text}");
                assert_eq!(part.is_shown(folder), any, "{text}: {}", disk.path(folder));
                assert_eq!(part.by_age(folder).iter().sum::<u64>(), bytes);
            }
        }
    }

    #[test]
    fn unknown_types_go_by_place() {
        let disk = crate::synthetic::disk(20_000);
        let find = |path: &str| {
            let is = |&n: &u32| disk.path(n).eq_ignore_ascii_case(path);
            (0..disk.tree.len() as u32).find(is).unwrap_or_else(|| panic!("{path}"))
        };
        assert_eq!(disk.kind(find(r"C:\pagefile.sys")), Kind::Other);
        let windows = find(r"C:\Windows");
        let all = (0..disk.tree.len() as u32).filter(|&n| !disk.is_folder(n));
        let inside: Vec<u32> = all.filter(|&n| disk.ancestors(n).contains(&windows)).collect();
        assert!(!inside.is_empty() && inside.iter().all(|&n| disk.kind(n) != Kind::Other));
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
