//! Saves what is shown as a table, for a spreadsheet or a script. It has the
//! columns that WizTree uses, so that whatever reads its files reads these too.

use crate::date;
use crate::disk::Disk;
use crate::query::Query;
use crate::scan::{self, Access, Job, Target};
use crate::search::Search;
use std::collections::HashMap;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

const COLUMNS: [&str; 7] = ["File Name", "Size", "Allocated", "Modified", "Attributes", "Files", "Folders"];
/// Excel shows no more rows than this.
pub const EXCEL: u64 = 1 << 20;
/// Tells spreadsheets that this is UTF-8.
const MARK: &[u8] = "\u{feff}".as_bytes();

/// Writes a folder and everything in it that is shown, the largest first.
/// Counts the rows in `done`, and gives how many there are.
pub fn write(
    disk: &Disk,
    folder: u32,
    separator: char,
    out: impl Write,
    done: &AtomicU64,
) -> io::Result<u64> {
    let mut out = BufWriter::with_capacity(1 << 20, out);
    out.write_all(MARK)?;
    let mut separated = [0; 4];
    let separator = separator.encode_utf8(&mut separated).as_bytes();
    for (i, name) in COLUMNS.iter().enumerate() {
        if i > 0 {
            out.write_all(separator)?;
        }
        out.write_all(name.as_bytes())?;
    }
    out.write_all(b"\r\n")?;
    let tree = &disk.tree;
    let between = disk.separator();
    let mut clock = Clock::default();
    // Each folder with where its name begins in `path`.
    let mut todo = vec![(folder, 0)];
    let mut path = String::new();
    let mut rows = 0;
    while let Some((n, start)) = todo.pop() {
        let (i, is_folder) = (n as usize, disk.is_folder(n));
        path.truncate(start);
        if n == folder {
            path.push_str(&disk.path(n));
        } else if !tree.is_group(n) {
            path.push_str(&disk.name(n));
        }
        if is_folder && !tree.is_group(n) && !path.ends_with(between) {
            path.push(between);
        }
        if !tree.is_group(n) {
            out.write_all(b"\"")?;
            for (i, part) in path.split('"').enumerate() {
                out.write_all(if i > 0 { b"\"\"" } else { b"" })?;
                out.write_all(part.as_bytes())?;
            }
            out.write_all(b"\"")?;
            let modified = clock.text(tree.modified[i]);
            let (files, folders) = if is_folder { (disk.files(n), disk.folders_in(n)) } else { (0, 0) };
            let fields: [&dyn std::fmt::Display; 6] =
                [&disk.size(n), &disk.bytes(n), &modified, &tree.attributes[i], &files, &folders];
            for field in fields {
                out.write_all(separator)?;
                write!(out, "{field}")?;
            }
            out.write_all(b"\r\n")?;
            rows += 1;
            done.store(rows, Relaxed);
        }
        if is_folder {
            let first = todo.len();
            // What is gone only keeps its place on the screen.
            todo.extend(disk.children(n).filter(|&c| !tree.is_gone(c)).map(|c| (c, path.len())));
            todo[first..].sort_by_cached_key(|&(c, _)| disk.bytes(c));
        }
    }
    out.flush()?;
    Ok(rows)
}

/// Dates with the time of day here. Windows takes long to say what the clocks
/// showed, but within an hour the difference stays the same.
#[derive(Default)]
struct Clock(HashMap<u64, u64>);

impl Clock {
    fn text(&mut self, filetime: u64) -> String {
        const HOUR: u64 = 36_000_000_000;
        let hour = filetime / HOUR;
        let local = *self.0.entry(hour).or_insert_with(|| fx_volume::to_local(hour * HOUR));
        date::with_time(filetime, local + filetime % HOUR).unwrap_or_default()
    }
}

/// Writes to a file. An older one stays until the new one is complete.
pub fn save(disk: &Disk, folder: u32, separator: char, path: &Path, done: &AtomicU64) -> io::Result<u64> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".part");
    let part = path.with_file_name(name);
    let result = std::fs::File::create(&part)
        .and_then(|file| write(disk, folder, separator, file, done))
        .and_then(|rows| std::fs::rename(&part, path).map(|()| rows));
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// A file that is being chosen or written.
pub enum Export {
    Choosing(Receiver<Option<PathBuf>>),
    Writing { path: PathBuf, done: Arc<AtomicU64>, of: u64, end: Receiver<io::Result<u64>> },
}

pub enum Event {
    Chosen(PathBuf),
    Saved(PathBuf, u64),
    Failed(PathBuf, io::Error),
    /// The user has changed their mind.
    Nothing,
}

impl Export {
    /// Starts to write in the background.
    pub fn write(disk: Arc<Disk>, folder: u32, path: PathBuf, wake: impl FnOnce() + Send + 'static) -> Self {
        let done = Arc::<AtomicU64>::default();
        let of = u64::from(disk.files(folder)) + u64::from(disk.folders_in(folder)) + 1;
        let (send, end) = channel();
        let (counter, to) = (done.clone(), path.clone());
        std::thread::spawn(move || {
            let result = save(&disk, folder, fx_shell::list_separator(), &to, &counter);
            // From here on the window can change it again.
            drop(disk);
            let _ = send.send(result);
            wake();
        });
        Self::Writing { path, done, of, end }
    }

    /// What has happened since the last time.
    pub fn event(&self) -> Option<Event> {
        match self {
            Self::Choosing(chosen) => match chosen.try_recv() {
                Ok(Some(path)) => Some(Event::Chosen(path)),
                Ok(None) | Err(TryRecvError::Disconnected) => Some(Event::Nothing),
                Err(TryRecvError::Empty) => None,
            },
            Self::Writing { path, end, .. } => match end.try_recv() {
                Ok(Ok(rows)) => Some(Event::Saved(path.clone(), rows)),
                Ok(Err(e)) => Some(Event::Failed(path.clone(), e)),
                Err(TryRecvError::Disconnected) => {
                    Some(Event::Failed(path.clone(), io::Error::other("this is a mistake in Files Explorer")))
                }
                Err(TryRecvError::Empty) => None,
            },
        }
    }

    /// How far it is, from 0 to 1, if it is being written.
    pub fn progress(&self) -> Option<f32> {
        match self {
            Self::Choosing(_) => None,
            Self::Writing { done, of, .. } => Some((done.load(Relaxed) as f32 / *of as f32).min(1.0)),
        }
    }
}

/// A name for the file, such as `C 2026-12-31.csv`.
pub fn suggested_name(disk: &Disk, folder: u32, today: &str) -> String {
    let name = disk.name(folder);
    // The name of a scanned folder is its whole path.
    let last = name.trim_end_matches(disk.separator()).rsplit(disk.separator()).next().unwrap_or_default();
    let plain: String = last.chars().filter(|c| !r#"<>:"/\|?*"#.contains(*c) && !c.is_control()).collect();
    let plain = if plain.trim().is_empty() { "Files" } else { plain.trim() };
    format!("{plain} {today}.csv")
}

/// Scans without a window and saves it. This always has commas between the
/// columns, as a script should not depend on where Windows is set to be.
pub fn without_window(target: Target, find: Option<&str>, path: &Path, may_ask: bool) -> Result<u64, String> {
    if let Some(text) = find {
        Query::parse(text)?;
    }
    let access = Access::new(0);
    access.may_ask(may_ask);
    let job = Job::start(target, true, access, || {});
    let found = loop {
        match job.event() {
            Some(scan::Event::Done(found)) if found.complete => break found,
            Some(scan::Event::Failed(why)) => return Err(why),
            Some(scan::Event::Done(_) | scan::Event::Stopped) => return Err("It was stopped.".into()),
            Some(scan::Event::SoFar(_)) => {}
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let part = find.and_then(|text| Search::default().take_over(text, &found.disk));
    let disk = part.as_ref().unwrap_or(&found.disk);
    save(disk, disk.tree.root, ',', path, &AtomicU64::new(0)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic;

    fn rows(disk: &Disk, folder: u32) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        let done = AtomicU64::new(0);
        let count = write(disk, folder, ';', &mut out, &done).unwrap();
        let text = String::from_utf8(out).unwrap();
        let mut lines = text.strip_prefix('\u{feff}').unwrap().split_terminator("\r\n");
        assert_eq!(lines.next(), Some("File Name;Size;Allocated;Modified;Attributes;Files;Folders"));
        let rows: Vec<Vec<String>> = lines
            .map(|line| {
                let (name, rest) = line[1..].rsplit_once("\";").unwrap();
                std::iter::once(name).chain(rest.split(';')).map(str::to_owned).collect()
            })
            .collect();
        assert_eq!((rows.len() as u64, count), (count, done.into_inner()));
        rows
    }

    #[test]
    fn paths_and_names_are_those_of_the_system() {
        let mut disk = crate::synthetic::disk(1000);
        (disk.label, disk.place) = ("/Users/anna/My films".into(), None);
        let root = disk.tree.root;
        assert_eq!(suggested_name(&disk, root, "2026-12-31"), "My films 2026-12-31.csv");
        let mut out = Vec::new();
        write(&disk, root, ',', &mut out, &AtomicU64::new(0)).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\r\n\"/Users/anna/My films/\",") && !text.contains('\\'));
    }

    #[test]
    fn everything_is_there_once_and_adds_up() {
        let disk = synthetic::disk(20_000);
        let root = disk.tree.root;
        let all = rows(&disk, root);
        let date = all.iter().map(|r| &r[3]).find(|d| !d.is_empty()).unwrap();
        assert!(date.len() == 19 && date.starts_with("20") && &date[13..14] == ":", "{date}");
        assert_eq!(all.len() as u64, u64::from(disk.files(root)) + u64::from(disk.folders_in(root)) + 1);
        assert_eq!((all[0][0].as_str(), all[0][2].clone()), ("C:\\", disk.bytes(root).to_string()));
        let number = |row: &[String], i: usize| row[i].parse::<u64>().unwrap();
        // Every folder has the sum of the files below it and of what the folders themselves take up.
        let files = all.iter().filter(|r| !r[0].ends_with('\\'));
        assert_eq!(files.clone().map(|r| number(r, 1)).sum::<u64>(), number(&all[0], 1));
        assert_eq!(files.count() as u64, number(&all[0], 5));
        // The largest comes first, right after the folder it is in.
        let largest = disk.children(root).max_by_key(|&n| disk.bytes(n)).unwrap();
        assert_eq!(all[1][0], format!("{}\\", disk.path(largest)));
        assert!(all.iter().all(|r| r[0].starts_with("C:\\")));
    }

    #[test]
    fn only_one_folder_or_what_the_search_finds() {
        let disk = synthetic::disk(20_000);
        let users = disk.children(disk.tree.root).find(|&n| disk.name(n) == "Users").unwrap();
        let some = rows(&disk, users);
        assert_eq!(some[0][0], "C:\\Users\\");
        assert!(some.len() > 10 && some.iter().all(|r| r[0].starts_with("C:\\Users\\")));
        let found = Search::default().take_over("type:video", &disk).unwrap();
        let videos = rows(&found, found.tree.root);
        assert!(videos.len() > 1 && videos.len() < 20_000);
        assert_eq!(videos[0][2], found.bytes(found.tree.root).to_string());
    }

    #[test]
    fn without_a_window_it_does_the_same() {
        let base = std::env::temp_dir().join(format!("fx-app-table-{}", std::process::id()));
        std::fs::create_dir_all(base.join("in/a")).unwrap();
        for (name, size) in [("in/a/one.txt", 5000), ("in/two, too.bin", 70_000)] {
            std::fs::write(base.join(name), vec![1; size]).unwrap();
        }
        let table = base.join("table.csv");
        let save = |find| without_window(Target::Folder(base.join("in")), find, &table, false);
        assert_eq!(save(None), Ok(4));
        let text = std::fs::read_to_string(&table).unwrap();
        assert!(text.contains("two, too.bin\",70000,"), "{text}");
        assert!(!base.join("table.csv.part").exists());
        assert_eq!(save(Some("ext:txt")), Ok(3));
        assert!(save(Some("size:>much")).is_err());
        // What was there before stays if something goes wrong.
        assert!(without_window(Target::Folder(base.join("missing")), None, &table, false).is_err());
        assert!(std::fs::read_to_string(&table).unwrap().contains("one.txt"));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn names_for_the_file_are_possible_ones() {
        let disk = synthetic::disk(1000);
        assert_eq!(suggested_name(&disk, disk.tree.root, "2026-12-31"), "C 2026-12-31.csv");
        let users = disk.children(disk.tree.root).find(|&n| disk.name(n) == "Users").unwrap();
        assert_eq!(suggested_name(&disk, users, "2026-12-31"), "Users 2026-12-31.csv");
    }
}
