//! What can be typed into the search box, such as `holiday type:video size:>1GB`.

use crate::disk::{Disk, threads};
use crate::kinds::{self, Kind};
use crate::settings;
use fx_index::{NONE, Tree};
use memchr::memmem::Finder;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Words are remembered as one bit each.
const MOST_WORDS: usize = 8;
const DAY: u64 = 864_000_000_000;

/// Everything has to match.
#[derive(Default)]
pub struct Query {
    /// Looked for in the names of files and of the folders they are in.
    words: Vec<Word>,
    /// Looked for in the whole path.
    paths: Vec<PathPart>,
    /// Can be answered without looking at names, except for `ext:`.
    facts: Vec<Fact>,
}

struct Word {
    not: bool,
    pattern: Pattern,
}

enum Pattern {
    Contains(Box<Finder<'static>>),
    /// With `*` and `?`, for the whole name.
    Like(Vec<u8>),
    /// The most common wildcard, `*.mp4`.
    EndsWith(Vec<u8>),
}

struct PathPart {
    not: bool,
    text: Vec<u8>,
}

struct Fact {
    not: bool,
    test: Test,
}

/// Limits are included.
enum Test {
    Kinds(u8),
    Extensions(Vec<Vec<u8>>),
    Size(u64, u64),
    Modified(u64, u64),
}

impl Query {
    /// Fails with what to tell the user.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut query = Self::default();
        for term in terms(text)? {
            let (not, term) = match term.strip_prefix('-') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, term.as_str()),
            };
            let Some((key, value)) = term.split_once(':') else {
                let word = term.to_lowercase();
                let pattern = match word.strip_prefix('*') {
                    Some(end) if !end.contains(['*', '?']) => Pattern::EndsWith(end.into()),
                    _ if word.contains(['*', '?']) => Pattern::Like(word.into()),
                    _ => Pattern::Contains(Box::new(Finder::new(word.as_bytes()).into_owned())),
                };
                query.words.push(Word { not, pattern });
                continue;
            };
            let test = match key.to_lowercase().as_str() {
                "path" if value.is_empty() => return Err("path: needs a part of a path".into()),
                "path" => {
                    let text = value.replace('/', "\\").to_lowercase().into_bytes();
                    query.paths.push(PathPart { not, text });
                    continue;
                }
                "ext" => Test::Extensions(extensions(value)?),
                "type" => Test::Kinds(types(value)?),
                "size" => {
                    let step = settings::step() as f64;
                    let (from, to) = range(value, |v| size(v, step).map(|s| (s, s)))
                        .ok_or("size: needs a size, for example size:>1GB or size:10MB..50MB")?;
                    // A single size means at least that much, as hardly any file has it exactly.
                    let alone = !value.contains("..") && !value.starts_with(['<', '>', '=']);
                    Test::Size(from, if alone { u64::MAX } else { to })
                }
                "modified" => {
                    let (from, to) = range(value, date)
                        .ok_or("modified: needs a date, for example modified:<2024-06-30 or modified:2023")?;
                    // 0 stands for an unknown date.
                    Test::Modified(from.max(1), to)
                }
                // Drives have a colon, but it is not a filter.
                _ if key.chars().count() == 1 => {
                    let text = term.replace('/', "\\").to_lowercase().into_bytes();
                    query.paths.push(PathPart { not, text });
                    continue;
                }
                _ => {
                    return Err(format!(
                        "There is no filter called {key}: (try ext:, type:, size:, modified: or path:)"
                    ));
                }
            };
            query.facts.push(Fact { not, test });
        }
        if query.words.len() > MOST_WORDS || query.paths.len() > MOST_WORDS {
            return Err(format!("No more than {MOST_WORDS} words at once"));
        }
        Ok(query)
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.paths.is_empty() && self.facts.is_empty()
    }

    /// For every file and folder, whether it matches by itself. Nothing if
    /// `stop` is set before it is done.
    pub fn matches(&self, disk: &Disk, stop: &AtomicBool) -> Option<Vec<bool>> {
        let tree = &disk.tree;
        let mut found = vec![false; tree.len()];
        // Which words are in the name. Folders pass theirs on to what is inside.
        let mut words = vec![0u8; tree.len()];
        // Small enough to stop soon when the next letter is typed.
        let chunk = tree.len().div_ceil(threads() * 16).max(1);
        let work = found.chunks_mut(chunk).zip(words.chunks_mut(chunk)).enumerate();
        in_parallel(work, |(i, (found, words))| {
            if stop.load(Relaxed) {
                return;
            }
            for (n, found) in (i * chunk..).zip(found) {
                *found = self.facts.iter().all(|f| f.test.holds(disk, n as u32) != f.not);
            }
            if !self.words.is_empty() {
                self.look_for_words(tree, i * chunk, words);
            }
        });
        if stop.load(Relaxed) {
            return None;
        }
        for (_, f) in disk.folders() {
            if let Some(&above) = words.get(tree.parent[f as usize] as usize) {
                words[f as usize] |= above;
            }
        }
        let paths: Vec<Trail> = self.paths.iter().map(|p| Trail::new(disk, &p.text)).collect();

        let not = self.words.iter().enumerate().fold(0u8, |m, (bit, w)| m | u8::from(w.not) << bit);
        let all = ((1u16 << self.words.len()) - 1) as u8;
        in_parallel(found.chunks_mut(chunk).enumerate(), |(i, found)| {
            if stop.load(Relaxed) {
                return;
            }
            let mut buffer = Vec::new();
            for (n, found) in (i * chunk..).zip(found) {
                if !*found {
                    continue;
                }
                let above = words.get(tree.parent[n] as usize).copied().unwrap_or(0);
                *found = (words[n] | above) ^ not == all
                    && self
                        .paths
                        .iter()
                        .zip(&paths)
                        .all(|(p, trail)| trail.is_in(disk, n as u32, &mut buffer) != p.not);
            }
        });
        (!stop.load(Relaxed)).then_some(found)
    }
}

impl Query {
    /// Sets a bit for every word that is in a name. `first` is the first node.
    fn look_for_words(&self, tree: &Tree, first: usize, marks: &mut [u8]) {
        // Many names at once, as starting anew for each takes longer than looking.
        const AT_ONCE: usize = 256;
        let mut buffer = Vec::new();
        let mut names = Vec::new();
        for (i, marks) in marks.chunks_mut(AT_ONCE).enumerate() {
            let first = first + i * AT_ONCE;
            buffer.clear();
            names.clear();
            for n in first..first + marks.len() {
                let start = buffer.len();
                // The root is shown by another name than its own.
                if n as u32 != tree.root {
                    lower(tree.name(n as u32), &mut buffer);
                }
                names.push(start..buffer.len());
            }
            for (bit, word) in self.words.iter().enumerate() {
                word.pattern.mark(&buffer, &names, marks, 1 << bit);
            }
        }
    }
}

/// Spreads the work over all cores, each taking the next piece when it is done with one.
fn in_parallel<T: Send>(work: impl Iterator<Item = T> + Send, each: impl Fn(T) + Sync) {
    let work = std::sync::Mutex::new(work);
    std::thread::scope(|s| {
        for _ in 0..threads() {
            s.spawn(|| {
                loop {
                    let Some(piece) = work.lock().expect("no panic while locked").next() else { return };
                    each(piece);
                }
            });
        }
    });
}

impl Pattern {
    /// `names` tells where in the text each name is, one after the other.
    fn mark(&self, text: &[u8], names: &[Range<usize>], marks: &mut [u8], mark: u8) {
        let mut each = |fits: &dyn Fn(&[u8]) -> bool| {
            for (name, marks) in names.iter().zip(&mut *marks) {
                *marks |= if fits(&text[name.clone()]) { mark } else { 0 };
            }
        };
        match self {
            Self::Like(pattern) => each(&|name| like(pattern, name)),
            Self::EndsWith(end) => each(&|name| name.ends_with(end)),
            Self::Contains(finder) => {
                let (mut from, mut n) = (0, 0);
                while let Some(at) = finder.find(&text[from..]) {
                    let at = from + at;
                    while names[n].end <= at {
                        n += 1;
                    }
                    if at + finder.needle().len() <= names[n].end {
                        marks[n] |= mark;
                        from = names[n].end;
                    } else {
                        // Half in this name and half in the next.
                        from = at + 1;
                    }
                }
            }
        }
    }
}

/// `*` stands for anything, `?` for one character. Both are UTF-8.
fn like(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    // Where to go on if the last `*` has to take one more.
    let mut again = None;
    while n < name.len() {
        match pattern.get(p) {
            Some(b'*') => {
                again = Some((p + 1, n + 1));
                p += 1;
            }
            Some(b'?') => {
                p += 1;
                n += 1;
                // The rest of the same character.
                while name.get(n).is_some_and(|b| b & 0xC0 == 0x80) {
                    n += 1;
                }
            }
            Some(&c) if c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match again {
                Some((after, from)) => {
                    again = Some((after, from + 1));
                    (p, n) = (after, from);
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Adds the name in lower case. Most are plain ASCII, which is much faster.
fn lower(name: &[u8], text: &mut Vec<u8>) {
    let start = text.len();
    text.extend_from_slice(name);
    if name.is_ascii() {
        text[start..].make_ascii_lowercase();
    } else {
        text.truncate(start);
        text.extend_from_slice(String::from_utf8_lossy(name).to_lowercase().as_bytes());
    }
}

/// Looks for text in whole paths without putting them all together: for each
/// folder, whether its path has it, and otherwise the end of the path, which
/// may be the start of a match.
struct Trail {
    finder: Finder<'static>,
    found: Vec<bool>,
    ends: Vec<u8>,
    lengths: Vec<u8>,
    width: usize,
}

impl Trail {
    fn new(disk: &Disk, text: &[u8]) -> Self {
        let count = disk.slots();
        // Longer ones cannot be told apart by a number of this size, but no path part is that long.
        let width = text.len().min(255);
        let finder = Finder::new(text).into_owned();
        let (found, ends, lengths) = (vec![false; count], vec![0; count * width], vec![0; count]);
        let mut trail = Self { finder, found, ends, lengths, width };
        let mut path = Vec::new();
        for (i, f) in disk.folders() {
            path.clear();
            if f == disk.tree.root {
                let start = disk.place.as_ref().unwrap_or(&disk.label).trim_end_matches('/');
                path.extend_from_slice(start.to_lowercase().replace('/', "\\").as_bytes());
            } else {
                let above = disk.slot(disk.tree.parent[f as usize]).unwrap_or(0);
                if trail.found[above] {
                    trail.found[i] = true;
                    continue;
                }
                path.extend_from_slice(trail.end(above));
                path.push(b'\\');
                lower(disk.tree.name(f), &mut path);
            }
            trail.found[i] = trail.finder.find(&path).is_some();
            let end = &path[path.len().saturating_sub(width)..];
            trail.ends[i * width..][..end.len()].copy_from_slice(end);
            trail.lengths[i] = end.len() as u8;
        }
        trail
    }

    fn end(&self, folder: usize) -> &[u8] {
        &self.ends[folder * self.width..][..usize::from(self.lengths[folder])]
    }

    fn is_in(&self, disk: &Disk, node: u32, path: &mut Vec<u8>) -> bool {
        if let Some(slot) = disk.slot(node) {
            return self.found[slot];
        }
        let parent = disk.tree.parent[node as usize];
        let Some(above) = (parent != NONE).then(|| disk.slot(parent)).flatten() else { return false };
        if self.found[above] {
            return true;
        }
        path.clear();
        path.extend_from_slice(self.end(above));
        path.push(b'\\');
        lower(disk.tree.name(node), path);
        self.finder.find(path).is_some()
    }
}

impl Test {
    fn holds(&self, disk: &Disk, node: u32) -> bool {
        let n = node as usize;
        match self {
            // Dates of folders say little.
            _ if disk.is_folder(node) || disk.was(node).is_some_and(|was| was.folder) => false,
            Self::Modified(from, to) => (*from..=*to).contains(&disk.tree.modified[n]),
            Self::Kinds(kinds) => kinds >> disk.kind(node) as u8 & 1 == 1,
            Self::Size(from, to) => (*from..=*to).contains(&disk.bytes_then(node)),
            Self::Extensions(all) => {
                let name = disk.tree.name(node);
                let dot = name.iter().rposition(|&b| b == b'.');
                dot.is_some_and(|d| all.iter().any(|e| e.eq_ignore_ascii_case(&name[d + 1..])))
            }
        }
    }
}

/// Splits at spaces, except between quotation marks, which are kept.
fn raw_terms(text: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let parts = text.split(move |c: char| {
        quoted ^= c == '"';
        c.is_whitespace() && !quoted
    });
    parts.filter(|t| !t.is_empty())
}

fn terms(text: &str) -> Result<Vec<String>, String> {
    if text.matches('"').count() % 2 == 1 {
        return Err("A quotation mark is missing at the end".into());
    }
    Ok(raw_terms(text).map(|t| t.replace('"', "")).filter(|t| !t.is_empty()).collect())
}

/// What the text says after `key:`.
pub fn value_of<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    raw_terms(text)
        .find_map(|t| t.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v))
}

/// The text with another value for `key:`, or without any.
pub fn with(text: &str, key: &str, value: Option<&str>) -> String {
    let other = |t: &&str| !t.split_once(':').is_some_and(|(k, _)| k.eq_ignore_ascii_case(key));
    let term = value.map(|v| format!("{key}:{v}"));
    let all: Vec<&str> = raw_terms(text).filter(other).chain(term.as_deref()).collect();
    all.join(" ")
}

fn extensions(value: &str) -> Result<Vec<Vec<u8>>, String> {
    let clean = |e: &str| e.trim_start_matches(['*', '.']).as_bytes().to_vec();
    let all: Vec<_> = value.split([',', ';']).map(clean).filter(|e| !e.is_empty()).collect();
    if all.is_empty() { Err("ext: needs a file extension, for example ext:mp4,mkv".into()) } else { Ok(all) }
}

/// One word for each type, for the box.
pub fn word_for(kind: Kind) -> &'static str {
    match kind {
        Kind::Program => "program",
        Kind::Video => "video",
        Kind::Media => "picture",
        Kind::Document => "document",
        Kind::Archive => "archive",
        Kind::Game => "game",
        Kind::Other => "other",
    }
}

fn types(value: &str) -> Result<u8, String> {
    let mut all = 0;
    for word in value.split([',', ';']).filter(|w| !w.is_empty()) {
        let word = word.to_lowercase();
        let kind = match word.strip_suffix('s').unwrap_or(&word) {
            "program" | "app" => Kind::Program,
            "video" | "film" | "movie" => Kind::Video,
            "picture" | "image" | "photo" | "audio" | "music" | "media" => Kind::Media,
            "document" | "doc" | "code" | "text" => Kind::Document,
            "archive" | "zip" | "disk" => Kind::Archive,
            "game" => Kind::Game,
            "other" => Kind::Other,
            _ => {
                let known: Vec<_> = kinds::ALL.iter().map(|&k| word_for(k)).collect();
                return Err(format!("There is no type {word}, only {}", known.join(", ")));
            }
        };
        all |= 1 << kind as u8;
    }
    if all == 0 { Err("type: needs a type, for example type:video".into()) } else { Ok(all) }
}

/// Reads `>x`, `>=x`, `<x`, `<=x`, `x..y` and `x`. `one` gives the first and
/// the last value that a word stands for: a year has many days.
fn range(value: &str, one: impl Fn(&str) -> Option<(u64, u64)>) -> Option<(u64, u64)> {
    if let Some(v) = value.strip_prefix(">=") {
        Some((one(v)?.0, u64::MAX))
    } else if let Some(v) = value.strip_prefix("<=") {
        Some((0, one(v)?.1))
    } else if let Some(v) = value.strip_prefix('>') {
        Some((one(v)?.1.saturating_add(1), u64::MAX))
    } else if let Some(v) = value.strip_prefix('<') {
        Some((0, one(v)?.0.saturating_sub(1)))
    } else if let Some((from, to)) = value.split_once("..") {
        let from = if from.is_empty() { 0 } else { one(from)?.0 };
        Some((from, if to.is_empty() { u64::MAX } else { one(to)?.1 }))
    } else {
        one(value.strip_prefix('=').unwrap_or(value))
    }
}

/// `1.5GB`, `1,5 gb`, `300k`, `1000`.
fn size(text: &str, step: f64) -> Option<u64> {
    let text = text.trim().to_lowercase().replace(',', ".");
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == ' ');
    let unit = match text[digits.len()..].trim() {
        "" | "b" | "bytes" => 0,
        "k" | "kb" => 1,
        "m" | "mb" => 2,
        "g" | "gb" => 3,
        "t" | "tb" => 4,
        _ => return None,
    };
    let number: f64 = digits.parse().ok()?;
    (number >= 0.0).then_some((number * step.powi(unit)) as u64)
}

/// The first and last moment of a year, month or day, here, as a FILETIME.
fn date(text: &str) -> Option<(u64, u64)> {
    let parts: Vec<i64> = text.split('-').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let (from, to) = match parts[..] {
        [year] => (days(year, 1, 1)?, days(year + 1, 1, 1)?),
        [year, month] => {
            let next = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
            (days(year, month, 1)?, days(next.0, next.1, 1)?)
        }
        [year, month, day] => (days(year, month, day)?, days(year, month, day)? + 1),
        _ => return None,
    };
    // Days are meant as they are here.
    let start = |day: u64| fx_volume::from_local(day * DAY);
    Some((start(from), start(to) - 1))
}

/// Days since 1601 of a civil date, by Howard Hinnant's algorithm.
fn days(year: i64, month: i64, day: i64) -> Option<u64> {
    let length = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(1601..10_000).contains(&year) || !(1..=length).contains(&day) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let (era, yoe) = (y / 400, y % 400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    u64::try_from(era * 146_097 + doe - 719_468 + 134_774).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::date::date_text;

    const GB: u64 = 1 << 30;

    #[test]
    fn sizes_and_dates() {
        assert_eq!(super::size("1.5 GB", 1000.0), Some(1_500_000_000));
        let size = |text| super::size(text, 1024.0);
        assert_eq!(size("1gb"), Some(GB));
        assert_eq!(size("1.5 GB"), Some(GB * 3 / 2));
        assert_eq!(size("1,5GB"), Some(GB * 3 / 2));
        assert_eq!(size("300k"), Some(300 << 10));
        assert_eq!((size("big"), size(""), size("-1GB"), size("1xb")), (None, None, None, None));
        for text in ["1601-01-01", "1970-01-01", "2000-02-29", "2024-12-31", "2026-03-01"] {
            let (from, to) = date(text).unwrap();
            assert_eq!(date_text(from.max(1)).unwrap(), text);
            assert_eq!((date_text(to).unwrap().as_str(), to + 1 - from), (text, DAY));
        }
        assert_eq!(date("2024").unwrap(), (date("2024-01-01").unwrap().0, date("2024-12-31").unwrap().1));
        assert_eq!(date("2024-02").unwrap().1, date("2024-02-29").unwrap().1);
        assert_eq!(date("2024-12").unwrap().1, date("2024-12-31").unwrap().1);
        for wrong in ["2023-02-29", "2024-13", "2024-1-1-1", "", "soon", "1500", "2024-00-01"] {
            assert_eq!(date(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn ranges() {
        let one = |v: &str| v.parse().ok().map(|v: u64| (v * 10, v * 10 + 9));
        for (text, expected) in [
            (">5", (60, u64::MAX)),
            (">=5", (50, u64::MAX)),
            ("<5", (0, 49)),
            ("<=5", (0, 59)),
            ("5..7", (50, 79)),
            ("..7", (0, 79)),
            ("5..", (50, u64::MAX)),
            ("5", (50, 59)),
            ("=5", (50, 59)),
        ] {
            assert_eq!(range(text, one), Some(expected), "{text}");
        }
        assert_eq!(range(">x", one), None);
        assert_eq!(range("", one), None);
    }

    #[test]
    fn words_do_not_reach_into_the_next_name() {
        let all = ["aba", "b", "", "bab", "aab", "b", "xaby"];
        let text = all.concat();
        let mut names = Vec::new();
        for name in all {
            let start = names.last().map_or(0, |r: &Range<usize>| r.end);
            names.push(start..start + name.len());
        }
        for word in ["ab", "b", "a", "ba", "abb", "bb", "xaby", "babab"] {
            let mut marks = vec![0; all.len()];
            let pattern = Pattern::Contains(Box::new(Finder::new(word).into_owned()));
            pattern.mark(text.as_bytes(), &names, &mut marks, 4);
            let expected: Vec<u8> = all.iter().map(|n| if n.contains(word) { 4 } else { 0 }).collect();
            assert_eq!(marks, expected, "{word}");
        }
    }

    #[test]
    fn terms_can_be_exchanged() {
        let text = "\"my holiday\" size:>1GB -ext:tmp";
        assert_eq!(terms(text).unwrap(), ["my holiday", "size:>1GB", "-ext:tmp"]);
        assert_eq!(value_of(text, "size"), Some(">1GB"));
        assert_eq!(value_of(text, "type"), None);
        assert_eq!(with(text, "size", Some(">10GB")), "\"my holiday\" -ext:tmp size:>10GB");
        assert_eq!(with(text, "size", None), "\"my holiday\" -ext:tmp");
        assert_eq!(with("", "type", Some("video")), "type:video");
        assert_eq!(terms("path:\"program files\"").unwrap(), ["path:program files"]);
    }

    #[test]
    fn wildcards() {
        let like = |p: &str, n: &str| super::like(p.as_bytes(), n.as_bytes());
        assert!(like("*.mp4", "a.b.mp4") && like("img_??.jpg", "img_07.jpg") && like("*", ""));
        assert!(like("a*b*c", "axxbybc") && like("*å?", "blå1") && like("bl?1", "blå1"));
        assert!(!like("*.mp4", "a.mp4x") && !like("img_??.jpg", "img_007.jpg") && !like("a*b", "acd"));
        assert!(!like("?", ""));
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, part) in [
            ("size:big", "size: needs"),
            ("size:", "size: needs"),
            ("modified:yesterday", "modified: needs"),
            ("type:cat", "no type cat"),
            ("type:", "type: needs"),
            ("ext:", "ext: needs"),
            ("path:", "path: needs"),
            ("colour:red", "no filter called colour:"),
            ("\"open", "quotation mark"),
            ("a b c d e f g h i", "8 words"),
        ] {
            match Query::parse(text) {
                Err(e) => assert!(e.contains(part), "{text}: {e}"),
                Ok(_) => panic!("{text}"),
            }
        }
        assert!(Query::parse("  ").unwrap().is_empty());
        assert!(!Query::parse("-").unwrap().is_empty());
    }

    /// Compares with the obvious but slow way.
    #[test]
    fn finds_the_right_files() {
        let disk = crate::synthetic::disk(20_000);
        let find = |text: &str| {
            let found = Query::parse(text).unwrap().matches(&disk, &AtomicBool::new(false)).unwrap();
            (0..disk.tree.len() as u32).filter(|&n| found[n as usize]).collect::<Vec<_>>()
        };
        type Check<'a> = &'a dyn Fn(&Disk, u32, &str) -> bool;
        let same = |text: &str, check: Check<'_>| {
            let all = 0..disk.tree.len() as u32;
            let expected: Vec<u32> = all.filter(|&n| check(&disk, n, &disk.path(n).to_lowercase())).collect();
            assert!(!expected.is_empty(), "{text} finds nothing");
            assert!(find(text) == expected, "{text}: {} and {}", find(text).len(), expected.len());
        };
        let file = |d: &Disk, n| !d.is_folder(n);
        // Everything but the drive itself.
        let below = |p: &str| p.strip_prefix("c:").unwrap_or(p).to_owned();
        same("Holiday", &|_, _, p| below(p).contains("holiday"));
        same("anna holiday", &|_, _, p| below(p).contains("holiday") && below(p).contains("anna"));
        same("anna -holiday", &|_, _, p| !below(p).contains("holiday") && below(p).contains("anna"));
        same("*.vhdx", &|_, _, p| p.ends_with(".vhdx"));
        same("chunk?0.pak", &|_, _, p| p.contains(r"\chunk") && p.ends_with("0.pak"));
        same(r"path:users\anna", &|_, _, p| p.contains(r"users\anna"));
        same(r"c:\users\an", &|_, _, p| p.contains(r"c:\users\an"));
        same("path:a/d", &|_, _, p| p.contains(r"a\d"));
        same("-path:users", &|_, _, p| !p.contains("users"));
        same("ext:mp4,.pak", &|d, n, p| file(d, n) && (p.ends_with(".mp4") || p.ends_with(".pak")));
        same("size:>1GB", &|d, n, _| file(d, n) && d.bytes(n) > GB);
        same("size:1GB..2GB", &|d, n, _| file(d, n) && (GB..=2 * GB).contains(&d.bytes(n)));
        same("type:video,games", &|d, n, _| file(d, n) && matches!(d.kind(n), Kind::Video | Kind::Game));
        let old = date("2024").unwrap().0;
        same("modified:<2024 size:1MB", &|d, n, _| {
            file(d, n) && d.tree.modified[n as usize] < old && d.bytes(n) >= 1 << 20
        });
        assert!(Query::parse("a").unwrap().matches(&disk, &AtomicBool::new(true)).is_none());
    }

    /// `cargo test --release -p files-explorer -- --ignored --nocapture typing`
    #[test]
    #[ignore = "a measurement"]
    fn typing_is_fast() {
        let disk = crate::synthetic::disk(3_000_000);
        for text in ["a", "holiday", "node_modules", "type:video size:>1GB", r"path:users\anna", "*.js", "ö"]
        {
            let query = Query::parse(text).unwrap();
            let mut times: Vec<_> = (0..5)
                .map(|_| {
                    let start = std::time::Instant::now();
                    let part = disk.filter(&query, &AtomicBool::new(false)).unwrap();
                    (start.elapsed(), part.files(disk.tree.root))
                })
                .collect();
            times.sort();
            println!("{text:>22}: {:.1?}, {} files", times[2].0, times[2].1);
        }
    }
}
